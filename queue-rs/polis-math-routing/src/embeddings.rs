//! Optional Granite input for the comment scores job. Sample the served
//! pointer in the admission snapshot. The step reads only the pinned batch,
//! then releases the session before decoding and ranking. Losing that batch
//! is a failed input. Missing coverage is a score with no nearby help.

use anyhow::{Result, anyhow, ensure};
use polis_queue_adapter::{jobs::embedding, shadow};
use polis_routing_plan::{
    CommentId, MAX_NEIGHBOUR_K, NeighbourBuild, build_neighbours, neighbour_build_bytes,
};
use postgres::Transaction;
use serde::{Deserialize, Serialize};
use std::{io::Read, time::Instant};
use uuid::Uuid;

pub const GRANITE: &str = "ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384";
const DIMS: u16 = 384;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Served {
    schema: String,
    artifact_id: String,
    generation: i64,
    batch_id: String,
    zid: i32,
    model: String,
    dims: u16,
    seq_mark: i64,
    row_count: u32,
    max_tid: Option<i32>,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    env: String,
    scope: String,
    served: Served,
}

/// Store with the visible ids in the digested capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingInput {
    Absent(Absence),
    Pinned(Box<Receipt>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Absence {
    NotNeeded,
    NoScope,
    NoSet,
    Incomplete,
    OverBudget,
    Unavailable,
    InvalidReceipt,
    PreviousFailure,
}

/// Remaining worker budgets, including hidden rows in the transfer.
#[derive(Clone, Copy)]
pub struct Limits {
    pub rows: u32,
    pub copy_bytes: u64,
    pub working_bytes: u64,
    pub pair_coordinates: u64,
}

pub struct Request<'a> {
    pub zid: i32,
    /// Approved shadow environment and graph scope for this conversation.
    pub approved: Option<(&'a str, &'a str)>,
    pub visible: &'a [CommentId],
    pub k: u16,
    pub limits: Limits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cost {
    pub copy_bytes: usize,
    pub working_bytes: u64,
    pub pair_coordinates: u64,
}

/// Keep this small result until the capture's visible ids have been
/// reduced. The snapshot transaction need not stay open during reduction.
pub struct Sample<'a> {
    source: Option<(&'a str, &'a str)>,
    value: Option<serde_json::Value>,
}

fn approved_source<'a>(
    zid: i32,
    approved: Option<(&'a str, &'a str)>,
) -> Option<(&'a str, &'a str)> {
    approved.filter(|(env, scope)| {
        shadow::config::valid_env(env) && *scope == shadow::graph::scope(zid)
    })
}

/// Sample once on the job's read-only repeatable-read capture transaction.
pub fn sample<'a>(
    tx: &mut Transaction<'_>,
    deadline: Instant,
    zid: i32,
    approved: Option<(&'a str, &'a str)>,
) -> Result<Sample<'a>> {
    let source = approved_source(zid, approved);
    let value = match source {
        None => None,
        Some((env, scope)) => executor(tx, deadline, |tx| {
            Ok(tx
                .query_one(
                    "SELECT CASE WHEN receipt IS NULL OR octet_length(receipt::text) <= 4096 THEN receipt
                     ELSE '{}'::jsonb END FROM
                     (SELECT public.pd_embedding_served($1,$2,$3,$4) AS receipt OFFSET 0) s",
                    &[&env, &zid, &scope, &GRANITE],
                )?
                .try_get(0)?)
        })?,
    };
    Ok(Sample { source, value })
}

impl Request<'_> {
    /// Checked before COPY and before allocating the lists.
    pub fn cost(&self, rows: u32) -> Option<Cost> {
        let n = u64::from(rows);
        let visible = u32::try_from(self.visible.len()).ok()?;
        if rows > self.limits.rows || visible > rows || !(1..=MAX_NEIGHBOUR_K).contains(&self.k) {
            return None;
        }
        let d = u64::from(DIMS);
        // Binary COPY header and trailer. Per row: field count, three
        // lengths, tid, text hash, array header, then length and float.
        let stride = 2 + 3 * 4 + 4 + 32 + 20 + d * 8;
        let copy = n.checked_mul(stride)?.checked_add(19 + 2)?;
        if copy > self.limits.copy_bytes || copy > embedding::MAX_SPOOL_BYTES as u64 {
            return None;
        }
        let v = u64::from(visible);
        let pair_coordinates = v.checked_mul(v)?.checked_mul(d)?;
        let build = neighbour_build_bytes(visible, DIMS, self.k)?;
        // Charge the decoder's growable tables, digest lines and join,
        // both copies of the floats and the ids retained for cache lookup.
        let tables = 4 * (size_of::<embedding::Row>() + size_of::<String>()) as u64;
        let decoded = n.checked_mul(d * 4 + tables + 3 * 140)?;
        let flat = v.checked_mul(d * 4 + size_of::<CommentId>() as u64)?;
        let working_bytes = copy
            .checked_add(decoded)?
            .checked_add(flat)?
            .checked_add(build)?;
        if working_bytes > self.limits.working_bytes
            || pair_coordinates > self.limits.pair_coordinates
        {
            return None;
        }
        Some(Cost {
            copy_bytes: usize::try_from(copy).ok()?,
            working_bytes,
            pair_coordinates,
        })
    }

    fn source(&self) -> Result<Option<(&str, &str)>> {
        ensure!(
            self.visible.windows(2).all(|w| w[0] < w[1])
                && self
                    .visible
                    .last()
                    .is_none_or(|t| i32::try_from(t.get()).is_ok())
                && (1..=MAX_NEIGHBOUR_K).contains(&self.k),
            "embedding_request"
        );
        Ok(approved_source(self.zid, self.approved))
    }

    /// Pin after reducing visibility. With fewer than two groups or no
    /// marks, store Absent(NotNeeded) directly instead.
    pub fn admit(&self, sample: Sample<'_>) -> Result<EmbeddingInput> {
        use EmbeddingInput::Absent;
        let Some((env, scope)) = self.source()? else {
            return Ok(Absent(Absence::NoScope));
        };
        if self.visible.len() < 2 {
            return Ok(Absent(Absence::NotNeeded));
        }
        ensure!(
            sample.source == Some((env, scope)),
            "embedding_sample_scope"
        );
        let Some(value) = sample.value else {
            return Ok(Absent(Absence::NoSet));
        };
        let set: Served = serde_json::from_value(value)?;
        if set.row_count == 0 || set.model != GRANITE || set.dims != DIMS {
            return Ok(Absent(Absence::NoSet));
        }
        set.validate(self.zid)?;
        if !set.covers_range(self.visible) {
            return Ok(Absent(Absence::Incomplete));
        }
        if self.cost(set.row_count).is_none() {
            return Ok(Absent(Absence::OverBudget));
        }
        Ok(EmbeddingInput::Pinned(Box::new(Receipt {
            env: env.into(),
            scope: scope.into(),
            served: set,
        })))
    }

    /// Step read phase. A miss drops the previous allocation before COPY.
    pub fn read(
        &self,
        tx: &mut Transaction<'_>,
        deadline: Instant,
        input: &EmbeddingInput,
        previous: Option<Neighbours>,
    ) -> Result<Pending> {
        self.load(input, previous, |env, batch, bytes| {
            // COPY has no bind arguments. The environment has passed the
            // shadow identifier grammar, batch is a UUID and model is fixed.
            let sql = format!(
                "COPY (SELECT tid,text_sha,embedding FROM public.pd_embedding_rows(\
                 '{env}','{batch}'::uuid,'{GRANITE}')) TO STDOUT (FORMAT binary)"
            );
            executor(tx, deadline, |tx| copy_exact(tx.copy_out(&sql)?, bytes))
        })
    }

    fn load(
        &self,
        input: &EmbeddingInput,
        previous: Option<Neighbours>,
        copy: impl FnOnce(&str, Uuid, &mut [u8]) -> Result<()>,
    ) -> Result<Pending> {
        let EmbeddingInput::Pinned(pin) = input else {
            return Ok(Pending(ReadPhase::Ready(None)));
        };
        ensure!(
            self.source()? == Some((&pin.env, &pin.scope)),
            "embedding_scope"
        );
        let set = &pin.served;
        let batch = set.validate(self.zid)?;
        ensure!(set.covers_range(self.visible), "embedding_capture_mismatch");
        let cost = self
            .cost(set.row_count)
            .ok_or_else(|| anyhow!("embedding_budget"))?;
        if let Some(old) = previous
            && old.key.pin == *pin
            && old.key.k == self.k
            && old.key.visible == self.visible
        {
            return Ok(Pending(ReadPhase::Ready(Some(old))));
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(cost.copy_bytes)?;
        bytes.resize(cost.copy_bytes, 0);
        copy(&pin.env, batch, &mut bytes)?;
        let mut visible = Vec::new();
        visible.try_reserve_exact(self.visible.len())?;
        visible.extend_from_slice(self.visible);
        let key = Key {
            pin: pin.clone(),
            k: self.k,
            visible,
        };
        Ok(Pending(ReadPhase::Cold(key, bytes)))
    }
}

fn copy_exact(mut stream: impl Read, bytes: &mut [u8]) -> Result<()> {
    stream.read_exact(bytes)?;
    ensure!(stream.read(&mut [0])? == 0, "embedding_copy_excess");
    Ok(())
}

impl Served {
    fn validate(&self, zid: i32) -> Result<Uuid> {
        let artifact = Uuid::parse_str(&self.artifact_id)?;
        let batch = Uuid::parse_str(&self.batch_id)?;
        ensure!(
            self.schema == "delphi-embedding-set/1"
                && self.zid == zid
                && self.model == GRANITE
                && self.dims == DIMS
                && self.generation > 0
                && !artifact.is_nil()
                && artifact.to_string() == self.artifact_id
                && !batch.is_nil()
                && batch.to_string() == self.batch_id
                && self.row_count > 0
                && self.seq_mark >= i64::from(self.row_count)
                && self
                    .max_tid
                    .is_some_and(|t| i64::from(t) + 1 >= i64::from(self.row_count))
                && self.sha256.len() == 64
                && self
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "embedding_receipt"
        );
        Ok(batch)
    }

    // A newer visible id proves staleness. Gaps inside this range need
    // the actual ids after verification of the whole closed set.
    fn covers_range(&self, visible: &[CommentId]) -> bool {
        self.row_count as usize >= visible.len()
            && visible
                .last()
                .is_some_and(|t| self.max_tid.is_some_and(|max| t.get() <= max as u32))
    }
}

// Roll back the savepoint to restore the scores reader's role, even on a
// statement error. Bound COPY with the same absolute deadline as the
// other capture reads. The caller bounds the remaining reads and commit.
fn executor<T>(
    tx: &mut Transaction<'_>,
    deadline: Instant,
    read: impl FnOnce(&mut Transaction<'_>) -> Result<T>,
) -> Result<T> {
    ensure!(Instant::now() < deadline, "embedding_deadline");
    tx.set_deadline(Some(deadline));
    let result = (|| {
        let mut local = tx.transaction()?;
        local.batch_execute("SET LOCAL ROLE polis_queue_executor")?;
        let result = read(&mut local);
        local.rollback()?;
        result
    })();
    tx.set_deadline(None);
    result
}

// Only this process's exact cosine builder can make a cache entry. No
// serialized graphs or other algorithms can enter the cache.
struct Key {
    pin: Box<Receipt>,
    k: u16,
    visible: Vec<CommentId>,
}

pub struct Neighbours {
    key: Key,
    lists: NeighbourBuild,
}

impl Neighbours {
    pub fn lists(&self) -> &NeighbourBuild {
        &self.lists
    }
}

pub struct Pending(ReadPhase);

enum ReadPhase {
    Ready(Option<Neighbours>),
    Cold(Key, Vec<u8>),
}

impl Pending {
    /// After releasing the session. None means to score every visible
    /// comment with its own marks and no nearby term.
    pub fn build(self) -> Result<Option<Neighbours>> {
        let (key, bytes) = match self.0 {
            ReadPhase::Ready(result) => return Ok(result),
            ReadPhase::Cold(key, bytes) => (key, bytes),
        };
        let set = &key.pin.served;
        let decoded = embedding::set_from_copy_binary(&bytes, GRANITE, DIMS)?;
        drop(bytes);
        ensure!(
            decoded.content_sha == set.sha256
                && decoded.rows.len() == set.row_count as usize
                && decoded.rows.last().map(|r| r.tid) == set.max_tid
                && decoded.rows.windows(2).all(|w| w[0].tid < w[1].tid),
            "embedding_content"
        );
        let mut vectors = Vec::new();
        vectors.try_reserve_exact(
            key.visible
                .len()
                .checked_mul(usize::from(DIMS))
                .ok_or_else(|| anyhow!("embedding_size"))?,
        )?;
        let mut rows = decoded.rows.into_iter().peekable();
        for id in &key.visible {
            while rows.next_if(|r| (r.tid as u32) < id.get()).is_some() {}
            let Some(row) = rows.next_if(|r| r.tid as u32 == id.get()) else {
                return Ok(None);
            };
            vectors.extend(row.vector);
        }
        drop(rows);
        let lists = build_neighbours(&key.visible, &vectors, DIMS, key.k, set.row_count)
            .map_err(|_| anyhow!("embedding_neighbours"))?;
        if lists.targets.is_empty() {
            return Ok(None);
        }
        Ok(Some(Neighbours { key, lists }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_queue_adapter::jobs::sha256_hex;
    use serde_json::{Value, json};

    const ENV: &str = "shadow-test";
    const SCOPE: &str = "shadow-graph:7";
    const IDS: [CommentId; 3] = [CommentId::new(2), CommentId::new(7), CommentId::new(9)];

    pub(super) fn request() -> Request<'static> {
        Request {
            zid: 7,
            approved: Some((ENV, SCOPE)),
            visible: &IDS,
            k: 1,
            limits: Limits {
                rows: 16,
                copy_bytes: 100_000,
                working_bytes: 200_000,
                pair_coordinates: 100_000,
            },
        }
    }

    // Construct the binary fields and the independent digest the database
    // puts in the receipt. Each row has two named coordinates and 382 zeros.
    fn fixture(rows: &[(i32, f32, f32)]) -> (Value, Vec<u8>) {
        let mut bytes = b"PGCOPY\n\xff\r\n\0".to_vec();
        bytes.extend([0; 8]);
        let mut lines = Vec::new();
        for &(tid, x, y) in rows {
            bytes.extend(3i16.to_be_bytes());
            bytes.extend(4i32.to_be_bytes());
            bytes.extend(tid.to_be_bytes());
            bytes.extend(32i32.to_be_bytes());
            bytes.extend([0xab; 32]);
            let mut array = Vec::new();
            for h in [1, 0, 700, i32::from(DIMS), 1] {
                array.extend(h.to_be_bytes());
            }
            for v in [x, y].into_iter().chain([0.0; 382]) {
                array.extend(4i32.to_be_bytes());
                array.extend(v.to_be_bytes());
            }
            lines.push(format!("{tid}:{}:{}", "ab".repeat(32), sha256_hex(&array)));
            bytes.extend((array.len() as i32).to_be_bytes());
            bytes.extend(array);
        }
        bytes.extend((-1i16).to_be_bytes());
        let value = json!({
            "schema": "delphi-embedding-set/1",
            "artifact_id": Uuid::from_u128(11).to_string(),
            "generation": 3, "batch_id": Uuid::from_u128(12).to_string(),
            "zid": 7, "model": GRANITE, "dims": 384, "seq_mark": 19,
            "row_count": rows.len(), "max_tid": rows.last().map(|r| r.0),
            "sha256": sha256_hex(lines.join("\n").as_bytes()),
        });
        (value, bytes)
    }

    fn full() -> (Value, Vec<u8>) {
        fixture(&[(2, 1., 0.), (4, 1., 0.), (7, 0., 1.), (9, 0., 2.)])
    }

    fn pin(value: Value) -> Result<EmbeddingInput> {
        request().admit(Sample {
            source: Some((ENV, SCOPE)),
            value: Some(value),
        })
    }

    fn cold(input: &EmbeddingInput, bytes: &[u8]) -> Result<Option<Neighbours>> {
        request()
            .load(input, None, |env, batch, target| {
                assert_eq!((env, batch), (ENV, Uuid::from_u128(12)));
                copy_exact(bytes, target)
            })?
            .build()
    }

    #[test]
    fn absent_stale_and_partial_sets_leave_all_comments_for_scoring_without_nearby() -> Result<()> {
        let missing = request().admit(Sample {
            source: Some((ENV, SCOPE)),
            value: None,
        })?;
        let (empty, _) = fixture(&[]);
        let (stale, _) = fixture(&[(2, 1., 0.), (4, 0., 1.), (7, 1., 0.)]);
        let (partial, _) = fixture(&[(2, 1., 0.), (9, 0., 1.)]);
        for input in [missing, pin(empty)?, pin(stale)?, pin(partial)?] {
            assert!(matches!(input, EmbeddingInput::Absent(_)));
            assert!(cold(&input, &[])?.is_none());
        }
        // Enough rows and a current maximum, but hidden 4 masks missing 7.
        let (gap, bytes) = fixture(&[(2, 1., 0.), (4, 1., 0.), (9, 0., 1.)]);
        let input = pin(gap)?;
        assert!(matches!(input, EmbeddingInput::Pinned(_)));
        assert!(cold(&input, &bytes)?.is_none());
        Ok(())
    }

    #[test]
    fn only_the_approved_shadow_scope_and_granite_revision_can_supply_rows() -> Result<()> {
        assert_eq!(shadow::graph::default_model()?, GRANITE);
        for approved in [
            None,
            Some((ENV, "shadow-graph:8")),
            Some(("other", SCOPE)),
            Some(("shadow-bad'", SCOPE)),
            Some((ENV, "delphi:all_comments")),
        ] {
            let req = Request {
                approved,
                ..request()
            };
            assert_eq!(
                req.admit(Sample {
                    source: approved_source(7, approved),
                    value: None
                })?,
                EmbeddingInput::Absent(Absence::NoScope)
            );
        }
        let (value, _) = full();
        assert!(
            request()
                .admit(Sample {
                    source: Some(("shadow-other", SCOPE)),
                    value: Some(value.clone())
                })
                .is_err()
        );
        for (field, other) in [
            ("model", json!(embedding::MODEL_MINILM)),
            ("dims", json!(385)),
        ] {
            let mut wrong = value.clone();
            wrong[field] = other;
            assert_eq!(pin(wrong)?, EmbeddingInput::Absent(Absence::NoSet));
        }
        for (field, other) in [
            ("zid", json!(8)),
            ("generation", json!(0)),
            ("seq_mark", json!(0)),
            ("schema", json!("unknown")),
            ("batch_id", json!("invalid")),
            ("artifact_id", json!("invalid")),
            ("sha256", json!("A".repeat(64))),
        ] {
            let mut wrong = value.clone();
            wrong[field] = other;
            assert!(pin(wrong).is_err(), "{field}");
        }
        let input = pin(value)?;
        for (path, other) in [
            ("/pinned/env", json!("shadow-other")),
            ("/pinned/scope", json!("shadow-graph:8")),
            ("/pinned/served/model", json!(embedding::MODEL_MINILM)),
            ("/pinned/served/dims", json!(383)),
            ("/pinned/served/zid", json!(8)),
        ] {
            let mut changed = serde_json::to_value(&input)?;
            *changed
                .pointer_mut(path)
                .ok_or_else(|| anyhow!("pin field"))? = other;
            let wrong = serde_json::from_value(changed)?;
            assert!(
                request().load(&wrong, None, |_, _, _| Ok(())).is_err(),
                "{path}"
            );
        }
        Ok(())
    }

    #[test]
    fn cold_warm_and_restarted_lists_match_after_filtering_before_rank() -> Result<()> {
        let (value, bytes) = full();
        let input = pin(value)?;
        let restored = serde_json::from_slice(&serde_json::to_vec(&input)?)?;
        let first = cold(&input, &bytes)?.ok_or_else(|| anyhow!("missing lists"))?;
        let expected = first.lists().clone();
        assert_eq!(expected.ids, IDS);
        assert_eq!(expected.offsets, [0, 1, 2, 3]);
        assert_eq!(expected.targets, [1, 2, 1]);
        assert!(expected.weights.iter().all(|w| w.to_bits() == 0x3f67a36d));
        let warm = request()
            .load(&restored, Some(first), |_, _, _| {
                anyhow::bail!("unexpected COPY")
            })?
            .build()?
            .ok_or_else(|| anyhow!("missing warm lists"))?;
        assert_eq!(warm.lists(), &expected);
        let restarted = cold(&restored, &bytes)?.ok_or_else(|| anyhow!("missing cold lists"))?;
        assert_eq!(restarted.lists(), &expected);
        Ok(())
    }

    #[test]
    fn a_warm_hit_requires_the_whole_receipt_visible_ids_and_k() -> Result<()> {
        let (value, bytes) = full();
        let input = pin(value.clone())?;
        let miss = |req: Request<'_>, input2: &EmbeddingInput| -> Result<()> {
            let prior = cold(&input, &bytes)?;
            let mut read = false;
            req.load(input2, prior, |_, _, out| {
                read = true;
                out.copy_from_slice(&bytes);
                Ok(())
            })?;
            assert!(read);
            Ok(())
        };
        miss(Request { k: 2, ..request() }, &input)?;
        miss(
            Request {
                visible: &[CommentId::new(2), CommentId::new(4), CommentId::new(9)],
                ..request()
            },
            &input,
        )?;
        for (field, other) in [
            ("generation", json!(4)),
            ("sha256", json!("0".repeat(64))),
            ("seq_mark", json!(24)),
            ("batch_id", json!(Uuid::from_u128(13).to_string())),
            ("artifact_id", json!(Uuid::from_u128(15).to_string())),
        ] {
            let mut changed = value.clone();
            changed[field] = other;
            miss(request(), &pin(changed)?)?;
        }
        Ok(())
    }

    #[test]
    fn zero_directions_are_self_only() -> Result<()> {
        let (value, bytes) = fixture(&[(2, 2., 0.), (7, 0., 0.), (9, 0., 1.)]);
        let built = cold(&pin(value)?, &bytes)?.ok_or_else(|| anyhow!("missing lists"))?;
        assert_eq!(built.lists().refused_zero_norm, 1);
        assert_eq!(built.lists().ids, [CommentId::new(2), CommentId::new(9)]);
        let (value, bytes) = fixture(&[(2, 0., 0.), (7, 0., 0.), (9, 0., 0.)]);
        assert!(cold(&pin(value)?, &bytes)?.is_none());
        Ok(())
    }

    #[test]
    fn copy_must_match_the_pinned_row_count_and_array_width() -> Result<()> {
        let (value, mut bytes) = full();
        let input = pin(value.clone())?;
        for count in [3, 5] {
            let mut changed = value.clone();
            changed["row_count"] = json!(count);
            assert!(cold(&pin(changed)?, &bytes).is_err());
        }
        // The first real[] starts after the header and three field lengths,
        // the field count, the tid and the text hash. Its fourth word is dims.
        let dims = 19 + 2 + 3 * 4 + 4 + 32 + 3 * 4;
        bytes[dims..dims + 4].copy_from_slice(&383i32.to_be_bytes());
        assert_eq!(
            cold(&input, &bytes).err().map(|e| e.to_string()).as_deref(),
            Some("embedding_array_dims")
        );
        Ok(())
    }

    #[test]
    fn pinned_prune_bad_hash_bad_shape_and_disordered_rows_fail_the_input() -> Result<()> {
        let (value, mut bytes) = full();
        let input = pin(value.clone())?;
        let (_, pruned) = fixture(&[]);
        assert!(cold(&input, &pruned).is_err());
        let mut wrong = value.clone();
        wrong["sha256"] = json!("e".repeat(64));
        assert!(cold(&pin(wrong)?, &bytes).is_err());
        let mut wrong = value;
        wrong["max_tid"] = json!(11);
        assert!(cold(&pin(wrong)?, &bytes).is_err());
        // Change only the hidden row's text hash. It must still be verified.
        bytes[19 + 3142 + 14] ^= 1;
        assert!(cold(&input, &bytes).is_err());
        for rows in [
            [(2, 1., 0.), (2, 0., 1.), (9, 0., 1.)],
            [(7, 1., 0.), (2, 0., 1.), (9, 0., 1.)],
            [(2, f32::NAN, 0.), (7, 1., 0.), (9, 0., 1.)],
            [(2, 0., 1.), (7, f32::INFINITY, 0.), (9, 0., 1.)],
        ] {
            let (value, bytes) = fixture(&rows);
            assert!(cold(&pin(value)?, &bytes).is_err());
        }
        Ok(())
    }

    #[test]
    fn each_budget_is_checked_before_allocation_and_again_on_read() -> Result<()> {
        let (value, bytes) = full();
        let input = pin(value.clone())?;
        let cost = request().cost(4).ok_or_else(|| anyhow!("cost"))?;
        assert_eq!(cost.copy_bytes, bytes.len());
        assert_eq!(cost.pair_coordinates, 9 * 384);
        let limits = request().limits;
        for limits in [
            Limits { rows: 3, ..limits },
            Limits {
                copy_bytes: cost.copy_bytes as u64 - 1,
                ..limits
            },
            Limits {
                working_bytes: cost.working_bytes - 1,
                ..limits
            },
            Limits {
                pair_coordinates: cost.pair_coordinates - 1,
                ..limits
            },
        ] {
            let req = Request {
                limits,
                ..request()
            };
            assert_eq!(
                req.admit(Sample {
                    source: req.approved,
                    value: Some(value.clone())
                })?,
                EmbeddingInput::Absent(Absence::OverBudget)
            );
            assert!(req.load(&input, None, |_, _, _| Ok(())).is_err());
        }
        assert!(request().cost(u32::MAX).is_none());
        Ok(())
    }
}

// The fixture owns its database and login on the throwaway cluster.
#[cfg(all(test, feature = "jobs-integration"))]
mod database {
    use super::*;
    use polis_queue_adapter::{
        job_graph_contract::{Capability, Image, Step},
        jobs::admission,
    };
    use postgres::{Client, IsolationLevel, NoTls};
    use serde_json::{Value, json};
    use std::{path::Path, time::Duration};

    struct Database {
        admin: Client,
        name: String,
    }

    impl Drop for Database {
        fn drop(&mut self) {
            let _ = self
                .admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS {}", self.name));
        }
    }

    // Write through the embedding functions on a claimed graph node. Only
    // the artifact and served pointer are supplied by the test administrator.
    fn publish(db: &mut Client, env: &str, scope: &str) -> Result<()> {
        let data = json!({"texts": ["one", "two", "three"]});
        let hash: String = db
            .query_one("SELECT public.pd_graph_hash($1)", &[&data])?
            .try_get(0)?;
        let adapter_sha256 = "b".repeat(64);
        let image = Image {
            code: "a".repeat(40),
            runtime: "test".into(),
            implementations: vec![Capability {
                step: Step::Embeddings,
                model: GRANITE.into(),
                adapter_sha256: adapter_sha256.clone(),
            }],
        };
        let spec = json!({"schema":"polis-job-graph/1", "nodes":[{
            "key":"embed", "stage":"graph_embed", "class":"delphi", "inputs":[], "max_attempts":1,
            "declared":{"snapshot":{"data":data,"sha256":hash},"code":image.code,
                "model":GRANITE, "runtime":image.runtime,"seed":0,
                "config":{"adapter_sha256":adapter_sha256},"mode":"full",
                "memory_bytes":1048576,"work_units":100}
        }]});
        admission::admit(db, env, 7, scope, "test", spec, &image, None)?;
        let owner = Uuid::new_v4();
        let batch = Uuid::new_v4();
        let claim: Value = db
            .query_one(
                "SELECT public.pd_graph_claim($1,1::smallint,$2,$3,900,'delphi','graph_embed')",
                &[&env, &owner, &batch],
            )?
            .try_get(0)?;
        assert_eq!(claim["outcome"], "owned");
        let job = Uuid::parse_str(claim["job_id"].as_str().ok_or_else(|| anyhow!("job"))?)?;
        let epoch = claim["lease_epoch"]
            .as_str()
            .ok_or_else(|| anyhow!("lease"))?
            .parse::<i64>()?;
        let token: &[&(dyn postgres::types::ToSql + Sync)] = &[&env, &job, &owner, &batch, &epoch];
        db.query_one(
            "SELECT public.pd_embedding_put($1,$2,$3,$4,$5,$6,ARRAY[2,4,7],\
             ARRAY[sha256('a'),sha256('b'),sha256('c')],array_fill(1::real,ARRAY[3,384]))",
            &[&env, &job, &owner, &batch, &epoch, &GRANITE],
        )?;
        db.query_one(
            "SELECT public.pd_embedding_close($1,$2,$3,$4,$5,$6)",
            &[&env, &job, &owner, &batch, &epoch, &GRANITE],
        )?;
        let results: Value = db
            .query_one("SELECT public.pd_result_seal($1,$2,$3,$4,$5)", token)?
            .try_get(0)?;
        let payload = json!({"results":results}).to_string();
        let artifact: Uuid = db
            .query_one(
                "INSERT INTO public.delphi_artifacts(env,job_id,run_id,attempt_id,output_role,\
             schema_version,payload,content_sha,byte_count) SELECT env,job_id,run_id,$3,'result',\
             'graph_embed/1',$4,encode(sha256(convert_to($4,'UTF8')),'hex'),octet_length($4::text) \
             FROM public.delphi_graph_nodes WHERE env=$1 AND job_id=$2 RETURNING artifact_id",
                &[&env, &job, &batch, &payload],
            )?
            .try_get(0)?;
        db.execute(
            "INSERT INTO public.delphi_graph_served VALUES ($1,7,$2,1,$3)",
            &[&env, &scope, &artifact],
        )?;
        // Finish the fixture's lease so the owner can exercise real pruning.
        db.query_one(
            "SELECT public.pq_fail($1,$2,$3,$4,$5,true,'fixture',true)",
            token,
        )?;
        Ok(())
    }

    fn check_role(tx: &mut Transaction<'_>) -> Result<()> {
        let row = tx.query_one(
            "SELECT current_user::text, current_setting('transaction_read_only'), \
             has_table_privilege(current_user,'public.delphi_comment_embeddings','SELECT')",
            &[],
        )?;
        assert_eq!(row.try_get::<_, String>(0)?, "polis_math_worker");
        assert_eq!(row.try_get::<_, String>(1)?, "on");
        assert!(!row.try_get::<_, bool>(2)?);
        Ok(())
    }

    #[test]
    fn served_snapshot_pinned_copy_role_restoration_and_prune() -> Result<()> {
        let mut config: postgres::Config =
            std::env::var("POLIS_JOBS_TEST_DATABASE_URL")?.parse()?;
        let mut db = Database {
            admin: config.connect(NoTls)?,
            name: format!("embedding_{}", Uuid::new_v4().simple()),
        };
        let name = &db.name;
        db.admin.batch_execute(&format!("CREATE DATABASE {name}"))?;
        let mut setup = config.dbname(name).connect(NoTls)?;
        let migrations =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/postgres/migrations");
        polis_migrate::apply(&mut setup, &polis_migrate::load(&migrations)?)?;
        setup.batch_execute(&format!(
            "CREATE ROLE {name} LOGIN NOINHERIT;
             GRANT polis_math_worker, polis_queue_executor TO {name};
             INSERT INTO users DEFAULT VALUES;
             INSERT INTO conversations(zid,owner,topic) SELECT 7,max(uid),'fixture' FROM users;"
        ))?;
        let mut worker = config.user(name).connect(NoTls)?;
        worker.batch_execute(crate::read_pool::SESSION_SQL)?;
        let env = "shadow-test";
        let scope = shadow::graph::scope(7);
        let req = Request {
            approved: Some((env, &scope)),
            visible: &[CommentId::new(2), CommentId::new(7)],
            ..super::tests::request()
        };
        let deadline = || Instant::now() + Duration::from_secs(2);
        let mut tx = worker
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        assert_eq!(
            req.admit(sample(&mut tx, deadline(), req.zid, req.approved)?)?,
            EmbeddingInput::Absent(Absence::NoSet)
        );
        check_role(&mut tx)?;
        tx.commit()?;
        publish(&mut setup, env, &scope)?;
        let mut tx = worker
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        let input = req.admit(sample(&mut tx, deadline(), req.zid, req.approved)?)?;
        assert!(matches!(input, EmbeddingInput::Pinned(_)));
        check_role(&mut tx)?;
        setup.execute(
            "DELETE FROM public.delphi_graph_served WHERE env=$1",
            &[&env],
        )?;
        assert_eq!(
            input,
            req.admit(sample(&mut tx, deadline(), req.zid, req.approved)?)?
        );
        tx.commit()?;
        let mut tx = worker.build_transaction().read_only(true).start()?;
        let pending = req.read(&mut tx, deadline(), &input, None)?;
        check_role(&mut tx)?;
        tx.commit()?;
        let built = pending.build()?.ok_or_else(|| anyhow!("lists"))?;
        assert_eq!(built.lists().ids, req.visible);
        assert_eq!(built.lists().targets, [1, 0]);
        setup.query_one(
            "SELECT public.pd_embedding_prune($1,'conversation',7)",
            &[&env],
        )?;
        let mut tx = worker.build_transaction().read_only(true).start()?;
        assert!(req.read(&mut tx, deadline(), &input, None).is_err());
        check_role(&mut tx)?;
        tx.rollback()?;
        Ok(())
    }
}
