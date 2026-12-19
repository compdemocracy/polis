//! The original capture uses one read-only statement over one `math_main` row,
//! giving the update's tick, T (`last_vote_timestamp`), `modified`, and the
//! seven keys of the Python engine's document that the routing plan reads
//! (`polis-routing-plan`, `Projection::parse`), each taken by name from the
//! document read once as `json`, so the read is the same on a `json` or a
//! `jsonb` column:
//! `group-votes`, `pca` holding only `comment-extremity`, `tids`,
//! `meta-tids`, `comment-priorities`, `group-clusters`, and
//! `base-clusters` holding only `id` and `members`.
//!
//! Each `base-clusters.members` list is replaced, in the statement, by a
//! list of zeros of the same length: the plan crate's membership check reads
//! only how many participants each base cluster holds. No participant id
//! leaves the database, and none is stored. The document's other fields
//! (`in-conv`, `user-vote-counts`, `votes-base`, `repness`, ...) are not
//! read.
//!
//! The size limit is checked in the statement over exactly these keys: past
//! it only the length and the row's tick leave the database. A row whose
//! `math_tick` is negative (the column's default, before any math committed)
//! is refused, and its document is not sent.
//!
//! A routing job's stored input is the capture's canonical byte form
//! (`canonical_bytes`), named by its SHA-256; `from_stored` reads those bytes
//! back, so the admission's decode and the run's decode read the same bytes.
//!
//! The paired capture instead reads a single repeatable snapshot and reduces
//! transient membership and vote history after release. Only aggregates,
//! component rows and an optional set receipt enter its stored envelope.
//! The component rows carry the in-conversation participant count, the sum
//! of the base cluster sizes, which never exceeds the number of rows used
//! to fit the map. The check for at least n + 1 participants can therefore
//! omit extremity too often, but can never include it on too few rows.
use anyhow::{Result, anyhow, ensure};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::sha256_hex;
use postgres::Client;
use serde_json::{Map, Value, json};
use std::fmt;

/// The version of a routing capture's canonical byte form and of its
/// source id.
pub const ROUTING_CAPTURE_SCHEMA: &str = "polis-math.routing-capture/1";

/// The default limit on a routing capture's size, in bytes of its JSON text.
pub const DEFAULT_MAX_CAPTURE_BYTES: i32 = 4 * 1024 * 1024;

/// The keys of the routing capture, as the plan crate reads them.
pub const ROUTING_KEYS: [&str; 7] = [
    "group-votes",
    "pca",
    "tids",
    "meta-tids",
    "comment-priorities",
    "group-clusters",
    "base-clusters",
];

/// The one statement. `$1` the conversation, `$2` the math label, `$3` the
/// size limit in bytes. The projection is built once, in the lateral
/// subquery; the outer select sends it only when the tick is committed and
/// the projection fits. A `base-clusters` that is not an object, a
/// `members` that is not a list, or a member entry that is not a list is
/// passed on as stored, for the plan crate to refuse.
///
/// The document is read once: `json_to_record` takes it as its one argument,
/// so it is fetched, decompressed and parsed one time. (Each
/// `m.data -> 'key'` on a `json` column would fetch and parse the whole
/// document again.) `OFFSET 0` keeps the planner from writing the projection
/// into the outer select, where it would be built once for each of the three
/// places that name it.
pub const ROUTING_CAPTURE_SQL: &str = "\
SELECT m.math_tick, m.last_vote_timestamp, m.modified, \
       octet_length(p.doc)::bigint AS doc_bytes, \
       CASE WHEN m.math_tick >= 0 AND octet_length(p.doc) <= $3::integer \
            THEN p.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT json_build_object( \
    'group-votes', d.\"group-votes\", \
    'pca', json_build_object( \
        'comment-extremity', d.\"pca\" -> 'comment-extremity'), \
    'tids', d.\"tids\", \
    'meta-tids', d.\"meta-tids\", \
    'comment-priorities', d.\"comment-priorities\", \
    'group-clusters', d.\"group-clusters\", \
    'base-clusters', CASE WHEN json_typeof(d.\"base-clusters\") = 'object' THEN json_build_object( \
        'id', d.\"base-clusters\" -> 'id', \
        'members', CASE WHEN json_typeof(d.\"base-clusters\" -> 'members') = 'array' THEN ( \
            SELECT coalesce(json_agg(CASE WHEN json_typeof(e.v) = 'array' \
                THEN array_to_json(array_fill(0, ARRAY[json_array_length(e.v)])) \
                ELSE e.v END ORDER BY e.o), '[]'::json) \
            FROM json_array_elements(d.\"base-clusters\" -> 'members') WITH ORDINALITY AS e(v, o)) \
          ELSE d.\"base-clusters\" -> 'members' END) \
      ELSE d.\"base-clusters\" END \
  )::text AS doc \
  FROM json_to_record(m.data::json) AS d( \
    \"group-votes\" json, \"pca\" json, \"tids\" json, \"meta-tids\" json, \
    \"comment-priorities\" json, \"group-clusters\" json, \"base-clusters\" json) \
  OFFSET 0) p \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

/// Why a routing capture is refused.
#[derive(Debug)]
pub enum CaptureError {
    /// No `math_main` row for this conversation and label.
    Absent,
    /// The row's `math_tick` is negative: no math has committed.
    Uncommitted {
        math_tick: i64,
    },
    /// The projection is larger than the limit; only its length and the
    /// row's tick were read.
    TooLarge {
        bytes: i64,
        limit: i32,
        math_tick: i64,
    },
    /// The projection is not the shape the statement builds (the part's
    /// name), on the row of this tick.
    Shape {
        field: &'static str,
        math_tick: i64,
    },
    Database(postgres::Error),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => write!(f, "routing_capture_absent"),
            Self::Uncommitted { math_tick } => {
                write!(f, "routing_capture_uncommitted: math_tick {math_tick}")
            }
            Self::TooLarge {
                bytes,
                limit,
                math_tick,
            } => write!(
                f,
                "routing_capture_too_large: {bytes} bytes, limit {limit}, math_tick {math_tick}"
            ),
            Self::Shape { field, math_tick } => {
                write!(f, "routing_capture_shape: {field}, math_tick {math_tick}")
            }
            Self::Database(e) => write!(
                f,
                "routing_capture_database: {}",
                polis_queue_adapter::math::named(e)
            ),
        }
    }
}

impl std::error::Error for CaptureError {}

impl From<postgres::Error> for CaptureError {
    fn from(e: postgres::Error) -> Self {
        Self::Database(e)
    }
}

/// One update of one conversation's math, as the routing plan reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutingCapture {
    zid: i32,
    math_env: String,
    math_tick: i64,
    last_vote_timestamp: i64,
    modified: Option<i64>,
    /// The seven keys, as read.
    projection: Map<String, Value>,
}

impl RoutingCapture {
    /// Reads the capture of (`zid`, `math_env`) in one statement, in a
    /// read-only transaction of its own on `client` (the read pool's capture
    /// session, whose statement and lock timeouts bound it).
    pub fn read(
        client: &mut Client,
        zid: i32,
        math_env: &str,
        max_bytes: i32,
    ) -> Result<Self, CaptureError> {
        let mut tx = client.build_transaction().read_only(true).start()?;
        let row = tx.query_opt(ROUTING_CAPTURE_SQL, &[&zid, &math_env, &max_bytes])?;
        tx.commit()?;
        let Some(row) = row else {
            return Err(CaptureError::Absent);
        };
        let math_tick: i64 = row.try_get("math_tick")?;
        let last_vote_timestamp: i64 = row.try_get("last_vote_timestamp")?;
        let modified: Option<i64> = row.try_get("modified")?;
        let doc_bytes: i64 = row.try_get("doc_bytes")?;
        let doc: Option<String> = row.try_get("doc")?;
        if math_tick < 0 {
            return Err(CaptureError::Uncommitted { math_tick });
        }
        let Some(doc) = doc else {
            return Err(CaptureError::TooLarge {
                bytes: doc_bytes,
                limit: max_bytes,
                math_tick,
            });
        };
        Self::from_row(
            zid,
            math_env,
            math_tick,
            last_vote_timestamp,
            modified,
            &doc,
        )
    }

    /// The capture from one row's columns and its projection's JSON text, as
    /// the statement returns them: an object of exactly the seven keys.
    pub fn from_row(
        zid: i32,
        math_env: &str,
        math_tick: i64,
        last_vote_timestamp: i64,
        modified: Option<i64>,
        projection: &str,
    ) -> Result<Self, CaptureError> {
        if math_tick < 0 {
            return Err(CaptureError::Uncommitted { math_tick });
        }
        let shape = |field| CaptureError::Shape { field, math_tick };
        let Ok(Value::Object(projection)) = serde_json::from_str::<Value>(projection) else {
            return Err(shape("projection"));
        };
        if !is_routing_projection(&projection) {
            return Err(shape("projection"));
        }
        Ok(Self {
            zid,
            math_env: math_env.to_owned(),
            math_tick,
            last_vote_timestamp,
            modified,
            projection,
        })
    }

    /// The capture a routing job stored: its canonical bytes, read back. Any
    /// other bytes (another schema, a key more or less, a form that is not
    /// canonical) are refused.
    pub fn from_stored(bytes: &[u8]) -> Result<Self> {
        let Ok(Value::Object(mut doc)) = serde_json::from_slice::<Value>(bytes) else {
            return Err(anyhow!("routing_capture_stored: not an object"));
        };
        ensure!(
            doc.get("schema").and_then(Value::as_str) == Some(ROUTING_CAPTURE_SCHEMA),
            "routing_capture_stored: schema"
        );
        let int = |doc: &Map<String, Value>, k: &str| {
            doc.get(k)
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("routing_capture_stored: {k}"))
        };
        let zid = i32::try_from(int(&doc, "zid")?)?;
        let math_tick = int(&doc, "math_tick")?;
        let last_vote_timestamp = int(&doc, "last_vote_timestamp")?;
        let modified = match doc.get("modified") {
            Some(Value::Null) => None,
            _ => Some(int(&doc, "modified")?),
        };
        let math_env = doc
            .get("math_env")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("routing_capture_stored: math_env"))?
            .to_owned();
        let Some(Value::Object(projection)) = doc.remove("projection") else {
            return Err(anyhow!("routing_capture_stored: projection"));
        };
        ensure!(
            doc.len() == 6 && is_routing_projection(&projection) && math_tick >= 0,
            "routing_capture_stored: shape"
        );
        let capture = Self {
            zid,
            math_env,
            math_tick,
            last_vote_timestamp,
            modified,
            projection,
        };
        ensure!(
            capture.canonical_bytes() == bytes,
            "routing_capture_stored: not canonical"
        );
        Ok(capture)
    }

    pub fn zid(&self) -> i32 {
        self.zid
    }

    pub fn math_env(&self) -> &str {
        &self.math_env
    }

    pub fn math_tick(&self) -> i64 {
        self.math_tick
    }

    /// T: the update's `last_vote_timestamp`, the moment its votes run up to.
    pub fn t(&self) -> i64 {
        self.last_vote_timestamp
    }

    pub fn modified(&self) -> Option<i64> {
        self.modified
    }

    /// One of the seven keys as read; `None` for any other name.
    pub fn field(&self, name: &str) -> Option<&Value> {
        self.projection.get(name)
    }

    /// The seven keys as canonical JSON: what the plan crate parses.
    pub fn projection_bytes(&self) -> Vec<u8> {
        canonical_json(&Value::Object(self.projection.clone()))
    }

    /// The canonical byte form: the row's columns the plan reads and the
    /// seven keys. The stored input is these bytes.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        canonical_json(&json!({
            "schema": ROUTING_CAPTURE_SCHEMA,
            "zid": self.zid,
            "math_env": self.math_env,
            "math_tick": self.math_tick,
            "last_vote_timestamp": self.last_vote_timestamp,
            "modified": self.modified,
            "projection": Value::Object(self.projection.clone()),
        }))
    }

    /// SHA-256 of the canonical bytes: the stored input's key.
    pub fn digest(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }

    /// The source id naming the update: `tick:<math_tick>;capture:<digest>`.
    /// The digest covers the conversation, the label, T and the seven keys.
    pub fn source_id(&self) -> String {
        format!("tick:{};capture:{}", self.math_tick, self.digest())
    }
}

/// Exactly the seven keys, `pca` an object holding only
/// `comment-extremity`.
fn is_routing_projection(p: &Map<String, Value>) -> bool {
    p.len() == ROUTING_KEYS.len()
        && ROUTING_KEYS.iter().all(|k| p.contains_key(*k))
        && p.get("pca")
            .and_then(Value::as_object)
            .is_some_and(|pca| pca.len() == 1 && pca.contains_key("comment-extremity"))
}

use crate::{
    embeddings::{self, Absence, EmbeddingInput},
    marks,
    read_pool::ReadPool,
    settings::ScoreSettings,
};
use polis_queue_adapter::shadow;
use polis_routing_draw::{EmbeddingModel, EmbeddingSource};
use polis_routing_plan::{CommentId, DivisiveGicParams, SourceLimits};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const PAIR_SCHEMA: &str = "polis-math.routing-capture/2";
// A permanent failure holds the chain across updates. Use the worker's
// retryable read code for a lost pinned set, too.
pub const EMBEDDING_FAILURE: &str = "routing_reads_failed";
pub const EMBEDDING_DEADLINE: Duration = Duration::from_secs(2);

/// Shared by admission and the pinned step. Charge the complete binary
/// stream, including hidden rows and every real[] element's length.
pub const EMBEDDING_LIMITS: embeddings::Limits = embeddings::Limits {
    rows: 128,
    copy_bytes: 21 + 3142 * 128,
    working_bytes: 2 * 1024 * 1024,
    pair_coordinates: 384 * 128 * 128,
};

pub(crate) fn source_limits(source: SourceLimits) -> SourceLimits {
    SourceLimits {
        max_bytes: source.max_bytes.min(DEFAULT_MAX_CAPTURE_BYTES as u64),
        max_comments: source.max_comments.min(40_000),
        max_memberships: source.max_memberships.min(40_000),
        max_cells: source.max_cells.min(40_000),
        ..source
    }
}

fn limits(settings: &ScoreSettings) -> marks::Limits {
    marks::Limits {
        source: source_limits(settings.source_limits),
        history_rows: 10_000,
        history_bytes: 10_001 * 46,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fit {
    pub tids: Vec<CommentId>,
    pub rows: Vec<Vec<f64>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Components {
    Missing,
    Empty,
    Invalid,
    Limited,
    Available(Fit),
}

impl Components {
    // The statement has already bounded both dimensions before transfer.
    fn read(raw: Option<&str>) -> Self {
        match raw {
            None | Some("null") => Self::Missing,
            Some("\"empty\"") => Self::Empty,
            Some("\"limited\"") => Self::Limited,
            Some(text) if text.len() > 2 * 1024 * 1024 + 64 => Self::Limited,
            Some(text) => match serde_json::from_str::<Fit>(text) {
                Ok(fit) if fit.tids.is_empty() || fit.rows.is_empty() => Self::Empty,
                Ok(fit) if fit.valid() => Self::Available(fit),
                _ => Self::Invalid,
            },
        }
    }
}

impl Fit {
    pub(crate) fn valid(&self) -> bool {
        !self.tids.is_empty()
            && self.tids.len() <= 40_000
            && (1..=2).contains(&self.rows.len())
            && self
                .rows
                .iter()
                .all(|r| r.len() == self.tids.len() && r.iter().all(|v| v.is_finite()))
            && self
                .tids
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.tids.len()
    }
}

// Both reads are required. An empty successful read is distinct from a
// core failure, which never produces a capture.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Coverage {
    Empty,
    Present,
}

impl Coverage {
    pub(crate) fn of(len: usize) -> Self {
        if len == 0 { Self::Empty } else { Self::Present }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PairCapture {
    pub schema: String,
    pub zid: i32,
    pub math_env: String,
    pub math_tick: i64,
    pub last_vote_timestamp: i64,
    pub modified: i64,
    pub rule_sha256: String,
    pub source_policy: EmbeddingSource,
    pub model: EmbeddingModel,
    pub visibility: Coverage,
    pub groups: Coverage,
    pub aggregates: marks::Aggregates,
    pub components: Components,
    pub embedding: EmbeddingInput,
}

impl PairCapture {
    /// Fixed field order and sorted maps. Check the entire wire form,
    /// including the receipt and component rows, as it is written.
    pub(crate) fn bytes(&self, limit: usize) -> Result<Vec<u8>> {
        marks::Buffer::encode(self, limit).map_err(|_| anyhow!("paired_capture_limit"))
    }

    /// At admission only, drop the nearby receipt first, then component
    /// rows, then marks (or pooled history before groups form). Preserve
    /// each absence reason and refuse only if the required envelope is
    /// still too large. Stored captures always use the strict reader.
    fn admit_bytes(mut self, limit: usize, counts: &mut AvailabilityCounts) -> Result<Vec<u8>> {
        loop {
            match self.bytes(limit) {
                Ok(bytes) => {
                    counts.record(&self);
                    return Ok(bytes);
                }
                Err(_) if matches!(self.embedding, EmbeddingInput::Pinned(_)) => {
                    self.embedding = EmbeddingInput::Absent(Absence::OverBudget);
                }
                Err(_) if matches!(self.components, Components::Available(_)) => {
                    self.components = Components::Limited;
                }
                Err(_) if !self.aggregates.marks.is_empty() || self.aggregates.pooled.is_some() => {
                    self.aggregates.history = marks::Availability::ByteLimit;
                    self.aggregates.marks.clear();
                    self.aggregates.pooled = None;
                    self.aggregates.missing_flags = false;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

/// Counts are per admission pass, never labelled by conversation or person.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct AvailabilityCounts(pub std::collections::BTreeMap<&'static str, usize>);

impl AvailabilityCounts {
    pub(crate) fn add(&mut self, reason: &'static str, count: usize) {
        if count > 0 {
            *self.0.entry(reason).or_default() += count;
        }
    }

    fn record(&mut self, c: &PairCapture) {
        use marks::Availability::*;
        self.add(
            if c.visibility == Coverage::Empty {
                "visible_empty"
            } else {
                "visible_present"
            },
            1,
        );
        self.add(
            if c.groups == Coverage::Empty {
                "groups_empty"
            } else {
                "groups_present"
            },
            1,
        );
        self.add("missing_flags", usize::from(c.aggregates.missing_flags));
        self.add(
            match c.aggregates.history {
                Complete => "complete",
                Limited => "limited",
                Timeout => "timeout",
                GroupMismatch => "group_mismatch",
                ConflictingChoices => "conflicting_choices",
                Undecodable => "undecodable",
                ByteLimit => "history_byte_limit",
            },
            1,
        );
        self.add(
            match c.components {
                Components::Available(_) => "components_available",
                Components::Empty => "components_empty",
                Components::Invalid => "components_invalid",
                Components::Missing => "components_missing",
                Components::Limited => "components_limited",
            },
            1,
        );
        self.add(
            match c.embedding {
                EmbeddingInput::Pinned(_) => "embedding_pinned",
                EmbeddingInput::Absent(reason) => match reason {
                    Absence::NotNeeded => "embedding_not_needed",
                    Absence::NoScope => "embedding_no_scope",
                    Absence::NoSet => "embedding_no_set",
                    Absence::Incomplete => "embedding_incomplete",
                    Absence::OverBudget => "embedding_over_budget",
                    Absence::Unavailable => "embedding_unavailable",
                    Absence::InvalidReceipt => "embedding_invalid",
                    Absence::PreviousFailure => "embedding_previous_failure",
                },
            },
            1,
        );
    }
}

/// One job at a time. The optional probe has a shorter deadline than the
/// snapshot. Retry only if that probe cost us the session, once, without it.
pub(crate) fn paired(
    pool: &mut ReadPool,
    settings: &ScoreSettings,
    zid: i32,
    due_tick: i64,
    params: &DivisiveGicParams,
    previous_failure: bool,
    counts: &mut AvailabilityCounts,
) -> Result<Vec<u8>> {
    let limits = limits(settings);
    let scope = shadow::graph::scope(zid);
    let approved = settings
        .approved_shadow(zid)
        .map(|env| (env, scope.as_str()));
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut attempted = false;
    let first = pool.snapshot(deadline, |tx| {
        let pending = marks::read(tx, zid, &settings.math_env, due_tick, limits, deadline)?;
        tx.set_deadline(Some(deadline));
        if previous_failure {
            return Ok((pending, Err(Absence::PreviousFailure)));
        }
        attempted = approved.is_some();
        let cutoff =
            (deadline - Duration::from_millis(250)).min(Instant::now() + EMBEDDING_DEADLINE);
        let sample = embeddings::sample(tx, cutoff, zid, approved);
        tx.set_deadline(Some(deadline));
        if sample.is_err() {
            // A failed savepoint rollback or a lost socket must not be
            // mistaken for a successful read-only commit.
            let restored: bool = tx
                .query_one("SELECT current_user = 'polis_math_worker'", &[])?
                .try_get(0)?;
            ensure!(restored, "routing_role");
        }
        Ok((pending, sample.map_err(|_| Absence::Unavailable)))
    });
    let (pending, sample) = match first {
        Err(_) if attempted => {
            let retry = Instant::now() + Duration::from_secs(5);
            let pending = pool.snapshot(retry, |tx| {
                marks::read(tx, zid, &settings.math_env, due_tick, limits, retry)
            })?;
            (pending, Err(Absence::Unavailable))
        }
        result => result?,
    };
    let components = Components::read(pending.fit()?.map(|v| v.get()));
    let captured = pending
        .finish(params.d(), polis_routing_plan::dilution)
        .or_else(marks::counts_on_conflict)?;
    let mut aggregates = captured.aggregates;
    let removed = crate::decode::filter_marks(&mut aggregates);
    counts.add("invalid_mark", removed);
    let embedding = if aggregates.marks.is_empty() || aggregates.group_votes.len() < 2 {
        EmbeddingInput::Absent(Absence::NotNeeded)
    } else {
        let visible = aggregates
            .visible
            .iter()
            .copied()
            .map(CommentId::new)
            .collect::<Vec<_>>();
        let request = embeddings::Request {
            zid,
            approved,
            visible: &visible,
            k: params.k(),
            limits: EMBEDDING_LIMITS,
        };
        sample
            .and_then(|s| request.admit(s).map_err(|_| Absence::InvalidReceipt))
            .unwrap_or_else(EmbeddingInput::Absent)
    };
    let row = captured.row;
    let capture = PairCapture {
        schema: PAIR_SCHEMA.into(),
        zid: row.zid,
        math_env: row.math_env,
        math_tick: row.math_tick,
        last_vote_timestamp: row
            .last_vote_timestamp
            .ok_or_else(|| anyhow!("routing_cutoff"))?,
        modified: row.db_now_ms,
        rule_sha256: sha256_hex(params.to_plain().as_bytes()),
        source_policy: params.settings().source_policy,
        model: params.settings().model,
        visibility: Coverage::of(aggregates.visible.len()),
        groups: Coverage::of(aggregates.group_votes.len()),
        aggregates,
        components,
        embedding,
    };
    let limit = settings
        .max_capture_bytes
        .min(limits.source.max_bytes as i32);
    capture.admit_bytes(limit as usize, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A projection as the statement builds it from a jsonb column.
    const PROJECTION: &str = r#"{"group-votes" : {"0" : {"n-members" : 3, "votes" : {"3" : {"A" : 1, "D" : 0, "S" : 2}}}}, "pca" : {"comment-extremity" : [0.5, 0.0, 1.25]}, "tids" : [3, 7, 1], "meta-tids" : null, "comment-priorities" : {"3": 1.5}, "group-clusters" : [{"id": 0, "members": [0], "center": [0.5, -0.5]}], "base-clusters" : {"id" : [0], "members" : [[0, 0, 0]]}}"#;

    fn capture(projection: &str) -> RoutingCapture {
        match RoutingCapture::from_row(
            12,
            "prod",
            41,
            1_700_000_000_123,
            Some(1_700_000_000_456),
            projection,
        ) {
            Ok(c) => c,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn routing_capture_byte_form_is_pinned_and_reads_back() {
        let a = capture(PROJECTION);
        let text = String::from_utf8(a.canonical_bytes()).unwrap_or_default();
        // Pinned: a change to the byte form is a change to every stored key.
        assert_eq!(
            text,
            r#"{"last_vote_timestamp":1700000000123,"math_env":"prod","math_tick":41,"modified":1700000000456,"projection":{"base-clusters":{"id":[0],"members":[[0,0,0]]},"comment-priorities":{"3":1.5},"group-clusters":[{"center":[0.5,-0.5],"id":0,"members":[0]}],"group-votes":{"0":{"n-members":3,"votes":{"3":{"A":1,"D":0,"S":2}}}},"meta-tids":null,"pca":{"comment-extremity":[0.5,0.0,1.25]},"tids":[3,7,1]},"schema":"polis-math.routing-capture/1","zid":12}"#
        );
        assert_eq!(a.digest(), sha256_hex(text.as_bytes()));
        assert_eq!(a.source_id(), format!("tick:41;capture:{}", a.digest()));
        // The stored bytes read back to the same capture, and only they do.
        let back = RoutingCapture::from_stored(&a.canonical_bytes());
        assert!(back.is_ok_and(|b| b == a));
        let spaced = text.replace(',', ", ");
        assert!(RoutingCapture::from_stored(spaced.as_bytes()).is_err());
        let other = text.replace("routing-capture/1", "routing-capture/2");
        assert!(RoutingCapture::from_stored(other.as_bytes()).is_err());
        let mut v: Value = serde_json::from_slice(&a.canonical_bytes()).unwrap_or(Value::Null);
        v["modified"] = Value::Null;
        let null_modified = canonical_json(&v);
        assert!(RoutingCapture::from_stored(&null_modified).is_ok_and(|c| c.modified().is_none()));
    }

    #[test]
    fn a_routing_capture_holds_the_seven_keys_and_nothing_else() {
        let a = capture(PROJECTION);
        let text = String::from_utf8(a.projection_bytes()).unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let keys: Vec<&str> = v
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut want = ROUTING_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys, want);
        // A participant field, or a pca part the plan does not read, is refused.
        let more = PROJECTION.replacen('{', r#"{"in-conv" : [11, 12], "#, 1);
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", 3, 0, None, &more),
            Err(CaptureError::Shape {
                field: "projection",
                math_tick: 3
            })
        ));
        let comps = PROJECTION.replace(r#""pca" : {"#, r#""pca" : {"comps" : [], "#);
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", 3, 0, None, &comps),
            Err(CaptureError::Shape { .. })
        ));
        assert!(matches!(
            RoutingCapture::from_row(1, "prod", -1, 0, None, PROJECTION),
            Err(CaptureError::Uncommitted { math_tick: -1 })
        ));
    }

    #[test]
    fn the_statement_names_every_key_and_no_participant_field() {
        for key in ROUTING_KEYS {
            assert!(ROUTING_CAPTURE_SQL.contains(&format!("'{key}'")), "{key}");
        }
        for absent in [
            "in-conv",
            "user-vote-counts",
            "votes-base",
            "repness",
            "'comps'",
            "'center'",
        ] {
            assert!(!ROUTING_CAPTURE_SQL.contains(absent), "{absent}");
        }
    }
}

#[cfg(test)]
mod pair_tests {
    use super::*;
    use crate::decode::{filter_marks, pair_frames};

    fn example() -> Result<PairCapture> {
        let params = DivisiveGicParams::default();
        Ok(PairCapture {
            schema: PAIR_SCHEMA.into(),
            zid: 7,
            math_tick: 42,
            math_env: "example".into(),
            last_vote_timestamp: 90,
            modified: 100,
            rule_sha256: sha256_hex(params.to_plain().as_bytes()),
            source_policy: params.settings().source_policy,
            model: params.settings().model,
            visibility: Coverage::Present,
            groups: Coverage::Present,
            aggregates: serde_json::from_value(json!({
                "base-clusters":{"id":[10,11],"members":[[0,0],[0]]},
                "group-clusters":[{"id":3,"members":[10]},{"id":4,"members":[11]}],
                "group-votes":{"3":{"n-members":2,"votes":{"7":{"A":1,"D":0,"S":1},"9":{"A":1,"D":0,"S":1}}},
                               "4":{"n-members":1,"votes":{"19":{"A":1,"D":0,"S":1}}}},
                "visible":[7,19],"metadata":[19],"history":"complete","missing-flags":false,
                "marks":[[4,19,0.5]],"pooled":null
            }))?,
            components: Components::read(Some(
                r#"{"tids":[19,7],"rows":[[0.5,-0.25],[0.0,0.75]]}"#,
            )),
            embedding: EmbeddingInput::Absent(Absence::NoSet),
        })
    }

    #[test]
    fn inconsistent_marks_are_omitted_independently() -> Result<()> {
        for invalid in [
            vec![(3, 7, 1.01)],
            vec![(42, 7, 0.5)],
            vec![(3, 7, 0.25), (3, 7, 0.25)],
            vec![(3, 9, 0.5)],
        ] {
            let mut a = example()?.aggregates;
            a.marks.extend_from_slice(&invalid);
            assert_eq!(filter_marks(&mut a), invalid.len());
            assert_eq!(a.marks, [(4, 19, 0.5)]);
        }
        Ok(())
    }

    #[test]
    fn maximum_fit_and_binary_transfer_are_bounded() -> Result<()> {
        let ids = (0..40_000).map(CommentId::new).collect::<Vec<_>>();
        let fit = Fit {
            tids: ids.clone(),
            rows: vec![vec![-0.1234567890123456; 40_000]; 2],
        };
        let text = serde_json::to_string(&fit)?;
        assert!(matches!(
            Components::read(Some(&text)),
            Components::Available(_)
        ));
        let mut c = example()?;
        c.components = Components::Available(fit);
        let bytes = c.bytes(DEFAULT_MAX_CAPTURE_BYTES as usize)?;
        let params = DivisiveGicParams::default();
        pair_frames(&bytes, &params, &SourceLimits::default())?;
        let request = embeddings::Request {
            zid: 7,
            approved: None,
            visible: &ids[..128],
            k: params.k(),
            limits: EMBEDDING_LIMITS,
        };
        let cost = request
            .cost(128)
            .ok_or_else(|| anyhow!("128 vectors over budget"))?;
        assert_eq!(cost.copy_bytes, 402_197);
        assert!(request.cost(129).is_none());
        eprintln!(
            "fit bytes {} envelope bytes {} binary bytes {} charged working bytes {} coordinates {}",
            text.len(),
            bytes.len(),
            cost.copy_bytes,
            cost.working_bytes,
            cost.pair_coordinates
        );
        Ok(())
    }

    #[test]
    fn empty_fit_precedes_width_and_invalid_loadings_are_absent() {
        assert!(matches!(Components::read(None), Components::Missing));
        assert!(matches!(
            Components::read(Some(r#"{"tids":[],"rows":[[0],[0]]}"#)),
            Components::Empty
        ));
        for raw in [
            r#"{"tids":[7,19],"rows":[[1]]}"#,
            r#"{"tids":[7,7],"rows":[[1,2]]}"#,
            r#"{"tids":[7],"rows":[[1e999]]}"#,
            r#"{"tids":[7],"rows":[[null]]}"#,
            r#"{"tids":[7],"rows":[[1],[2],[3]]}"#,
        ] {
            assert!(matches!(Components::read(Some(raw)), Components::Invalid));
        }
    }

    #[test]
    fn complete_envelope_is_bounded_and_binds_order_values_availability_and_rule() -> Result<()> {
        let mut c = example()?;
        let bytes = c.bytes(4096)?;
        assert!(c.bytes(bytes.len() - 1).is_err());
        assert!(c.bytes(bytes.len())? == bytes);
        let digest = sha256_hex(&bytes);
        let params = DivisiveGicParams::default();
        let decode = |b: &[u8]| pair_frames(b, &params, &SourceLimits::default());
        for _ in 0..2 {
            decode(&bytes)?.with_inputs(None, |inputs| {
                let fit = inputs.components.ok_or_else(|| anyhow!("missing fit"))?;
                assert_eq!(fit.source(), inputs.groups.source());
                assert_eq!(fit.source().as_str(), digest);
                assert_eq!(fit.participants(), 3);
                assert_eq!(fit.ids(), [CommentId::new(19), CommentId::new(7)]);
                assert_eq!(fit.rows()[0], [0.5, -0.25]);
                Ok::<_, anyhow::Error>(())
            })??;
        }
        let mut other = serde_json::from_slice::<Value>(&bytes)?;
        other["unknown"] = json!(true);
        assert!(decode(&serde_json::to_vec(&other)?).is_err());
        for raw in [
            r#"{"tids":[7,19],"rows":[[0.5,-0.25],[0.0,0.75]]}"#,
            r#"{"tids":[19,7],"rows":[[0.5,0.25],[0.0,0.75]]}"#,
        ] {
            c.components = Components::read(Some(raw));
            assert_ne!(sha256_hex(&c.bytes(4096)?), digest);
        }
        c = example()?;
        c.embedding = EmbeddingInput::Absent(Absence::Unavailable);
        assert_ne!(sha256_hex(&c.bytes(4096)?), digest);
        c = example()?;
        c.components = Components::Missing;
        let missing = sha256_hex(&c.bytes(4096)?);
        c.components = Components::Invalid;
        assert_ne!(sha256_hex(&c.bytes(4096)?), missing);
        c.rule_sha256 = "a".repeat(64);
        assert!(decode(&c.bytes(4096)?).is_err());
        Ok(())
    }

    #[test]
    fn components_count_every_base_member_including_those_without_a_group() -> Result<()> {
        let mut c = example()?;
        c.aggregates.base_clusters.id.push(12);
        c.aggregates.base_clusters.members.push(vec![0, 0]);
        pair_frames(
            &c.bytes(4096)?,
            &DivisiveGicParams::default(),
            &SourceLimits::default(),
        )?
        .with_inputs(None, |i| {
            assert_eq!(i.groups.total_members(), 3);
            assert_eq!(i.components.map(|fit| fit.participants()), Some(5));
        })
    }

    #[test]
    fn byte_cap_sheds_nearby_then_components_then_marks_before_refusing() -> Result<()> {
        let mut c = example()?;
        c.embedding = serde_json::from_value(json!({"pinned":{
            "env":"shadow-test", "scope":"shadow-graph:7",
            "served":{
                "schema":"delphi-embedding-set/1", "artifact_id":uuid::Uuid::from_u128(11).to_string(),
                "generation":3, "batch_id":uuid::Uuid::from_u128(12).to_string(),
                "zid":7, "model":embeddings::GRANITE, "dims":384, "seq_mark":19,
                "row_count":2, "max_tid":19, "sha256":"a".repeat(64)
            }
        }}))?;
        let full = c.bytes(4096)?;
        let admit = |limit| {
            let mut counts = AvailabilityCounts::default();
            let bytes =
                serde_json::from_slice::<PairCapture>(&full)?.admit_bytes(limit, &mut counts)?;
            Ok::<_, anyhow::Error>((bytes, counts))
        };
        let params = DivisiveGicParams::default();
        for stage in 0..=3 {
            let expected = c.bytes(4096)?;
            let (bytes, counts) = admit(expected.len())?;
            assert_eq!(bytes, expected);
            assert_eq!(counts.0.contains_key("embedding_over_budget"), stage > 0);
            assert_eq!(counts.0.contains_key("components_limited"), stage >= 2);
            assert_eq!(counts.0.contains_key("history_byte_limit"), stage == 3);
            pair_frames(&bytes, &params, &SourceLimits::default())?.with_inputs(None, |i| {
                assert_eq!(i.groups.summed(CommentId::new(7)), [1, 0, 0]);
                assert_eq!(i.components.is_some(), stage < 2);
                assert_eq!(i.marks.is_empty(), stage == 3);
                assert!(polis_routing_plan::PairPlan::from_counts(&params, i).is_ok());
            })?;
            match stage {
                0 => c.embedding = EmbeddingInput::Absent(Absence::OverBudget),
                1 => c.components = Components::Limited,
                2 => {
                    c.aggregates.marks.clear();
                    c.aggregates.history = marks::Availability::ByteLimit;
                }
                _ => {
                    assert!(admit(expected.len() - 1).is_err());
                    break;
                }
            }
            assert_eq!(admit(expected.len() - 1)?.0, c.bytes(4096)?);
        }
        c.embedding = serde_json::from_slice::<PairCapture>(&full)?.embedding;
        assert!(pair_frames(&c.bytes(4096)?, &params, &SourceLimits::default()).is_err());
        Ok(())
    }

    #[test]
    fn pooled_before_groups_uses_the_same_source() -> Result<()> {
        let mut c = example()?;
        c.aggregates.group_votes.clear();
        c.groups = Coverage::Empty;
        c.aggregates.group_clusters.clear();
        c.aggregates.marks.clear();
        c.aggregates.pooled = Some(serde_json::from_value(
            json!({"participants":3,"votes":{"7":{"A":1,"D":0,"S":1}}}),
        )?);
        c.embedding = EmbeddingInput::Absent(Absence::NotNeeded);
        let frames = pair_frames(
            &c.bytes(4096)?,
            &DivisiveGicParams::default(),
            &SourceLimits::default(),
        )?;
        frames.with_inputs(None, |i| {
            assert_eq!(i.groups.group_count(), 0);
            assert_eq!(i.pooled.map(|p| p.source()), Some(i.groups.source()));
        })?;
        // Even the aggregate fragment alone exceeds this cap. Only the
        // full envelope decides when to drop pooled counts.
        let mut counts = AvailabilityCounts::default();
        c.aggregates.visible = (0..100).collect();
        let pool = c
            .aggregates
            .pooled
            .as_mut()
            .ok_or_else(|| anyhow!("no pool"))?;
        for tid in 0..100 {
            pool.votes.insert(
                tid,
                marks::Counts {
                    agreed: 1,
                    disagreed: 0,
                    seen: 1,
                },
            );
        }
        let cap = serde_json::to_vec(&c.aggregates)?.len() - 1;
        let bytes = c.admit_bytes(cap, &mut counts)?;
        assert!(bytes.len() <= cap);
        assert_eq!(counts.0.get("components_limited"), Some(&1));
        assert_eq!(counts.0.get("history_byte_limit"), Some(&1));
        let params = DivisiveGicParams::default();
        pair_frames(&bytes, &params, &SourceLimits::default())?.with_inputs(None, |i| {
            assert!(i.pooled.is_none());
            let plan = polis_routing_plan::PairPlan::from_counts(&params, i)
                .unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!(plan.pair().scores().len(), 100);
            let entry = plan.pair().scores()[0].1;
            assert_eq!((entry.early(), entry.later()), (params.w(), params.w()));
        })
    }
}
