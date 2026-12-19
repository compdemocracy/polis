//! Anonymous inputs for the paired rule. Read on the scores job's snapshot,
//! release the connection, then call Pending::finish. Only the reduced result
//! may enter the admission manifest or the stored capture.
use crate::visible::{self, Visible};
use anyhow::{Result, anyhow, ensure};
use polis_pca_kmeans::votes::{StorageConvention, VoteChoice};
use polis_queue_adapter::math::votes::PAGE_ROWS;
use polis_routing_plan::{FrameNeeds, Projection, RowIdentity, SourceLimits};
use postgres::{Transaction, error::SqlState};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Write};
use std::time::{Duration, Instant};

/// Extract groups and the optional two-row fit from the same document.
/// Bound each array before transferring it, including malformed wide rows.
/// The group decoder ignores the fit. Neither sees an unbounded document.
pub const GROUPS_SQL: &str = r#"
SELECT m.math_tick, m.last_vote_timestamp, m.modified,
       CASE WHEN m.math_tick >= $3 AND octet_length(p.doc) <= $4 THEN p.doc END
FROM public.math_main m
CROSS JOIN LATERAL (
    SELECT CASE WHEN m.math_tick >= $3 AND octet_length(m.data::text) <= 16777216
                THEN m.data::json END AS doc OFFSET 0
) bounded
CROSS JOIN LATERAL (
    SELECT json_build_object(
        'fit', CASE
          WHEN d.tids IS NULL OR fit.rows IS NULL THEN NULL
          WHEN json_typeof(d.tids) <> 'array' OR json_typeof(fit.rows) <> 'array'
            THEN '"invalid"'::json
          WHEN json_array_length(d.tids) = 0 OR json_array_length(fit.rows) = 0
            THEN '"empty"'::json
          WHEN json_array_length(d.tids) > 40000 OR json_array_length(fit.rows) > 2
            OR octet_length(d.tids::text)::bigint + octet_length(fit.rows::text) > 2097152
            THEN '"limited"'::json
          WHEN json_typeof(fit.rows->0) <> 'array' OR json_typeof(fit.rows->1) <> 'array'
            THEN '"invalid"'::json
          WHEN json_array_length(fit.rows->0) <> json_array_length(d.tids)
            OR json_array_length(fit.rows->1) <> json_array_length(d.tids)
            THEN '"invalid"'::json
          ELSE json_build_object('tids',d.tids,'rows',fit.rows) END,
        'group-votes', d."group-votes",
        'group-clusters', d."group-clusters",
        'base-clusters', CASE WHEN json_typeof(d."base-clusters") = 'object'
            THEN json_build_object('id', d."base-clusters" -> 'id',
                                   'members', d."base-clusters" -> 'members')
            ELSE d."base-clusters" END)::text AS doc
    FROM json_to_record(bounded.doc) AS d(
        "group-votes" json, "group-clusters" json, "base-clusters" json, tids json, pca json)
    CROSS JOIN LATERAL (SELECT d.pca -> 'comps' AS rows OFFSET 0) fit
    OFFSET 0
) p
WHERE m.zid = $1 AND m.math_env = $2 AND bounded.doc IS NOT NULL LIMIT 1"#;

/// A single-element equality keeps both ordering keys useful to PostgreSQL.
/// With plain zid = $1 it can discard the constant sort key and walk the
/// global created index, filtering other conversations before the limit.
/// `votes_zid_created_idx` supplies both keys. Pages resume the same portal,
/// so ties need no further SQL ordering. `latest` resolves them after release.
pub const HISTORY_SQL: &str = "SELECT pid, tid, created, vote, high_priority
    FROM public.votes
    WHERE zid = ANY (ARRAY[$1::integer]) AND created IS NOT NULL AND created <= $2
    ORDER BY zid, created
    LIMIT $3";

/// Supplied by admission. The projection limit includes unredacted membership.
/// The history byte budget includes the overflow probe and DataRow framing.
#[derive(Clone, Copy)]
pub struct Limits {
    pub source: SourceLimits,
    pub history_rows: u32,
    pub history_bytes: usize,
}

impl Limits {
    fn history_limit(self) -> usize {
        // Message tag and length, column count, five lengths and binary values.
        const ROW_BYTES: usize = 5 + 2 + 5 * 4 + 4 + 4 + 8 + 2 + 1;
        let rows = self.history_bytes / ROW_BYTES.max(size_of::<Stored>());
        rows.saturating_sub(1).min(self.history_rows as usize)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Complete,
    Limited,
    Timeout,
    GroupMismatch,
    ConflictingChoices,
    Undecodable,
    ByteLimit,
}

// No Debug or Serialize on raw rows, raw membership, or their container.
struct Stored {
    pid: i32,
    tid: i32,
    created: i64,
    raw: Option<i16>,
    marked: Option<bool>,
}

type History = Result<Vec<Stored>, Availability>;

pub struct Pending {
    row: RowIdentity,
    projection: String,
    comments: Visible,
    history: History,
    limits: Limits,
}

/// Read in admission's read-only, repeatable-read transaction on the capture
/// session. The caller may pin other inputs there, then ends the transaction
/// before reduction. This sets the driver's absolute deadline for these reads
/// and clears it on return. Core errors require rollback and no admission.
pub fn read(
    tx: &mut Transaction<'_>,
    zid: i32,
    math_env: &str,
    due_tick: i64,
    limits: Limits,
    deadline: Instant,
) -> Result<Pending> {
    ensure!(Instant::now() < deadline, "group read deadline");
    tx.set_deadline(Some(deadline));
    let result = read_snapshot(tx, zid, math_env, due_tick, limits, deadline);
    tx.set_deadline(None);
    result
}

fn read_snapshot(
    tx: &mut Transaction<'_>,
    zid: i32,
    math_env: &str,
    due_tick: i64,
    limits: Limits,
    deadline: Instant,
) -> Result<Pending> {
    let max_bytes = i32::try_from(limits.source.max_bytes)?;
    let row = tx.query_one(GROUPS_SQL, &[&zid, &math_env, &due_tick, &max_bytes])?;
    let math_tick = row.try_get(0)?;
    ensure!(
        math_tick >= 0 && math_tick >= due_tick,
        "math tick unavailable"
    );
    let t = row.try_get(1)?;
    let projection = row
        .try_get::<_, Option<String>>(3)?
        .ok_or_else(|| anyhow!("group projection limit"))?;
    let modified = row.try_get::<_, Option<i64>>(2)?.unwrap_or_default();
    drop(row);
    let comments = visible::read(
        tx,
        zid,
        u32::try_from(limits.source.max_comments)?,
        deadline,
    )?;
    // Leave one complete statement timeout and rollback margin for the
    // last page. The driver's hard deadline would close the socket.
    let cutoff = deadline
        .checked_sub(Duration::from_millis(2250))
        .unwrap_or_else(Instant::now);
    let history = read_history(tx, zid, t, limits.history_limit(), cutoff)?;
    Ok(Pending {
        row: RowIdentity {
            zid,
            math_env: math_env.to_owned(),
            math_tick,
            last_vote_timestamp: Some(t),
            db_now_ms: modified,
        },
        projection,
        comments,
        history,
        limits,
    })
}

fn read_history(
    tx: &mut Transaction<'_>,
    zid: i32,
    t: i64,
    cap: usize,
    deadline: Instant,
) -> Result<History> {
    if cap == 0 {
        return Ok(Err(Availability::Limited));
    }
    if Instant::now() >= deadline {
        return Ok(Err(Availability::Timeout));
    }
    // A statement timeout aborts the subtransaction. Roll back to the same
    // snapshot before using the core inputs. Never retry a partial read.
    let mut attempt = tx.transaction()?;
    let result = pages(&mut attempt, zid, t, cap, deadline);
    if matches!(result, Ok(Ok(_))) {
        attempt.commit()?;
    } else {
        attempt.rollback()?;
    }
    match result {
        Ok(history) => Ok(history),
        Err(e)
            if e.code() == Some(&SqlState::QUERY_CANCELED)
                || e.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) =>
        {
            Ok(Err(Availability::Timeout))
        }
        Err(e) => Err(e.into()),
    }
}

fn pages(
    tx: &mut Transaction<'_>,
    zid: i32,
    t: i64,
    cap: usize,
    deadline: Instant,
) -> Result<History, postgres::Error> {
    let statement = tx.prepare(HISTORY_SQL)?;
    if Instant::now() >= deadline {
        return Ok(Err(Availability::Timeout));
    }
    let portal = tx.bind(&statement, &[&zid, &t, &(cap as i64 + 1)])?;
    let mut rows = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Ok(Err(Availability::Timeout));
        }
        let page = tx.query_portal(&portal, PAGE_ROWS)?;
        let len = page.len();
        if len > cap - rows.len() || rows.try_reserve(len).is_err() {
            return Ok(Err(Availability::Limited));
        }
        for row in page {
            rows.push(Stored {
                pid: row.try_get(0)?,
                tid: row.try_get(1)?,
                created: row.try_get(2)?,
                raw: row.try_get(3)?,
                marked: row.try_get(4)?,
            });
        }
        if Instant::now() >= deadline {
            return Ok(Err(Availability::Timeout));
        }
        if len < PAGE_ROWS as usize {
            return Ok(Ok(rows));
        }
    }
}

#[derive(Deserialize, Default)]
struct Bases {
    id: Vec<u32>,
    members: Vec<Vec<u32>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Cluster {
    id: u32,
    members: Vec<u32>, // base cluster ids
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
struct Groups {
    base_clusters: Option<Bases>,
    group_clusters: Option<Vec<Cluster>>,
    group_votes: Option<BTreeMap<u32, Group>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Group {
    #[serde(rename = "n-members")]
    pub(crate) members: u32,
    pub(crate) votes: BTreeMap<u32, Counts>,
}

#[derive(Deserialize, Serialize, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    #[serde(rename = "A")]
    pub(crate) agreed: u32,
    #[serde(rename = "D")]
    pub(crate) disagreed: u32,
    #[serde(rename = "S")]
    pub(crate) seen: u64,
}

impl Counts {
    // At most history_rows (a u32) responses can contribute to any cell.
    fn add(&mut self, choice: VoteChoice) {
        self.seen += 1;
        match choice {
            VoteChoice::Agree => self.agreed += 1,
            VoteChoice::Disagree => self.disagreed += 1,
            VoteChoice::Pass => {}
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Redacted {
    pub(crate) id: Vec<u32>,
    pub(crate) members: Vec<Vec<u8>>,
}

type Assignments = HashMap<u32, Option<u32>>;

impl Groups {
    fn parse(bytes: &[u8], row: RowIdentity, limits: &SourceLimits) -> Result<Self> {
        // Check duplicate keys and membership, depth and cell limits before
        // expanding any list. This temporary projection's identity is discarded.
        let p = Projection::parse(bytes, row, limits)
            .map_err(|_| anyhow!("group projection refused"))?;
        if p.tally().groups != 0 {
            p.frames(FrameNeeds {
                groups: true,
                ..Default::default()
            })
            .map_err(|_| anyhow!("group frame refused"))?;
        }
        drop(p);
        serde_json::from_slice(bytes).map_err(|_| anyhow!("group shape refused"))
    }
}

/// Verify the join even when there are no group counts. An engine cluster
/// omitted from group-votes has no scoring group. A participant can appear
/// only once, including in a base that has no group yet.
fn membership(
    bases: Bases,
    clusters: &[Cluster],
    groups: &BTreeMap<u32, Group>,
) -> Result<(Assignments, Redacted)> {
    ensure!(
        bases.id.len() == bases.members.len(),
        "base cluster columns"
    );
    let mut owners = HashMap::new();
    for &base in &bases.id {
        ensure!(
            owners.insert(base, None).is_none(),
            "duplicate base cluster"
        );
    }
    let mut sizes = HashMap::new();
    for cluster in clusters {
        ensure!(
            sizes.insert(cluster.id, 0usize).is_none(),
            "duplicate group"
        );
        for base in &cluster.members {
            let owner = owners
                .get_mut(base)
                .ok_or_else(|| anyhow!("unknown base cluster"))?;
            ensure!(owner.replace(cluster.id).is_none(), "repeated base cluster");
        }
    }
    let mut assignments = HashMap::new();
    let mut zeros = Vec::with_capacity(bases.id.len());
    for (base, members) in bases.id.iter().zip(bases.members) {
        let group = owners[base];
        if let Some(id) = group {
            *sizes.get_mut(&id).ok_or_else(|| anyhow!("unknown group"))? += members.len();
        }
        zeros.push(vec![0; members.len()]);
        let scoring_group = group.filter(|id| groups.contains_key(id));
        for pid in members {
            ensure!(
                assignments.insert(pid, scoring_group).is_none(),
                "repeated participant"
            );
        }
    }
    for (id, group) in groups {
        ensure!(
            sizes.get(id) == Some(&(group.members as usize)),
            "group size mismatch"
        );
    }
    Ok((
        assignments,
        Redacted {
            id: bases.id,
            members: zeros,
        },
    ))
}

#[derive(Clone, Copy)]
struct Latest {
    created: i64,
    choice: VoteChoice,
    marked: Option<bool>,
    conflict: bool,
}

type Pair = (u32, u32);
type LatestPairs = Vec<(Pair, Latest)>;

// One undecodable response invalidates the history, including any prefix
// already folded. Keep identity errors separate from missing choices.
fn latest(rows: Vec<Stored>, t: i64) -> Result<Option<LatestPairs>> {
    let mut by_pair: HashMap<Pair, Latest> = HashMap::new();
    for row in rows {
        if row.created > t {
            continue;
        }
        let Some(choice) = StorageConvention::CURRENT.decode(row.raw.map(i32::from)) else {
            return Ok(None);
        };
        let key = (u32::try_from(row.pid)?, u32::try_from(row.tid)?);
        let candidate = Latest {
            created: row.created,
            choice,
            marked: row.marked,
            conflict: false,
        };
        by_pair
            .entry(key)
            .and_modify(|current| {
                if row.created > current.created {
                    *current = candidate;
                } else if row.created == current.created {
                    // A later timestamp can still supersede a conflicting older tie.
                    current.conflict |= choice != current.choice;
                    current.marked = current.marked.max(row.marked);
                }
            })
            .or_insert(candidate);
    }
    let mut pairs: Vec<_> = by_pair.into_iter().collect();
    pairs.sort_unstable_by_key(|(key, _)| *key);
    Ok(Some(pairs))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Pooled {
    pub(crate) participants: u64,
    pub(crate) votes: BTreeMap<u32, Counts>,
}

type Marks = Vec<(u32, u32, f64)>;

struct Reduced {
    history: Availability,
    missing_flags: bool,
    marks: Marks,
    pooled: Option<Pooled>,
}

impl Reduced {
    fn without_history(history: Availability) -> Self {
        Self {
            history,
            missing_flags: false,
            marks: Vec::new(),
            pooled: None,
        }
    }
}

/// The comparison includes passes, hidden comments, and both directions
/// of missing cells. A committed zero cell agrees with no responses.
fn consistent(groups: &BTreeMap<u32, Group>, mut observed: HashMap<Pair, Counts>) -> bool {
    for (&group, frame) in groups {
        for (&tid, expected) in &frame.votes {
            if observed.remove(&(group, tid)).unwrap_or_default() != *expected {
                return false;
            }
        }
    }
    observed.is_empty()
}

fn reduce(
    pairs: LatestPairs,
    assignments: Assignments,
    groups: &BTreeMap<u32, Group>,
    visible: &[u32],
    votes_per_mark: u32,
    dilution: fn(u32, u32, u32) -> f64,
) -> Result<Reduced> {
    if pairs.iter().any(|(_, r)| r.conflict) {
        return Ok(Reduced::without_history(Availability::ConflictingChoices));
    }
    let mut pooled = groups.is_empty().then(|| Pooled {
        participants: 0,
        votes: BTreeMap::new(),
    });
    let mut missing_flags = false;
    let mut observed: HashMap<Pair, Counts> = HashMap::new();
    let mut marks: BTreeMap<Pair, f64> = BTreeMap::new();
    for responses in pairs.chunk_by(|((a, _), _), ((b, _), _)| a == b) {
        let ((pid, _), _) = responses[0];
        let group = assignments.get(&pid).copied().flatten();
        let votes = u32::try_from(responses.len())?;
        let used = u32::try_from(
            responses
                .iter()
                .filter(|(_, r)| r.marked == Some(true))
                .count(),
        )?;
        if let Some(all) = &mut pooled {
            all.participants += 1;
        }
        let weight = if group.is_some() && groups.len() >= 2 && used > 0 {
            let w = dilution(votes, used, votes_per_mark);
            ensure!(w.is_finite() && w > 0.0 && w <= 1.0, "invalid dilution");
            w
        } else {
            0.0
        };
        for &((_, tid), ref response) in responses {
            missing_flags |= response.marked.is_none();
            if let Some(id) = group {
                observed.entry((id, tid)).or_default().add(response.choice);
                if weight > 0.0
                    && response.marked == Some(true)
                    && visible.binary_search(&tid).is_ok()
                {
                    *marks.entry((id, tid)).or_default() += weight;
                }
            } else if let Some(all) = &mut pooled
                && visible.binary_search(&tid).is_ok()
            {
                all.votes.entry(tid).or_default().add(response.choice);
            }
        }
    }
    if !consistent(groups, observed) {
        return Ok(Reduced::without_history(Availability::GroupMismatch));
    }
    Ok(Reduced {
        history: Availability::Complete,
        missing_flags,
        marks: marks
            .into_iter()
            .map(|((group, tid), sum)| (group, tid, sum))
            .collect(),
        pooled,
    })
}

/// Only declared fields survive, even when math supplied other member data.
/// Member positions are zero placeholders as in the existing capture.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) struct Aggregates {
    pub(crate) base_clusters: Redacted,
    pub(crate) group_clusters: Vec<Cluster>,
    pub(crate) group_votes: BTreeMap<u32, Group>,
    pub(crate) history: Availability,
    pub(crate) marks: Marks,
    pub(crate) metadata: Vec<u32>,
    pub(crate) missing_flags: bool,
    pub(crate) pooled: Option<Pooled>,
    pub(crate) visible: Vec<u32>,
}

/// Serialize directly into a bounded buffer.
pub(crate) struct Buffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Buffer {
    pub(crate) fn encode(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
        let mut out = Self {
            bytes: Vec::new(),
            limit,
        };
        serde_json::to_writer(&mut out, value)?;
        Ok(out.bytes)
    }
}

impl Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other("aggregate byte limit"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub struct Captured {
    pub row: RowIdentity,
    pub(crate) aggregates: Aggregates,
}

// A conflicting history is refused by the strict reducer. Admission can
// still use the redacted committed counts, with the omission recorded.
struct Conflict(Captured);

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("conflicting latest responses")
    }
}

impl std::fmt::Debug for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::error::Error for Conflict {}

pub fn counts_on_conflict(error: anyhow::Error) -> Result<Captured> {
    error.downcast::<Conflict>().map(|e| e.0)
}

impl Pending {
    pub fn fit(&self) -> Result<Option<&serde_json::value::RawValue>> {
        #[derive(Deserialize)]
        struct ProjectionFit<'a> {
            #[serde(borrow)]
            fit: Option<&'a serde_json::value::RawValue>,
        }
        Ok(serde_json::from_str::<ProjectionFit>(&self.projection)?.fit)
    }

    /// After release, pass the validated rule's d and the equation library's
    /// dilution function. Nothing derived from a participant is used as a key
    /// in the returned aggregates. Admission applies the byte cap to the
    /// whole envelope so it can shed optional inputs in order.
    pub fn finish(
        self,
        votes_per_mark: u32,
        dilution: fn(u32, u32, u32) -> f64,
    ) -> Result<Captured> {
        ensure!(votes_per_mark > 0, "zero votes per mark");
        let groups = Groups::parse(
            self.projection.as_bytes(),
            self.row.clone(),
            &self.limits.source,
        )?;
        drop(self.projection);
        let group_votes = groups.group_votes.unwrap_or_default();
        let group_clusters = groups.group_clusters.unwrap_or_default();
        let (assignments, base_clusters) = membership(
            groups.base_clusters.unwrap_or_default(),
            &group_clusters,
            &group_votes,
        )?;
        let visible = self.comments.ordered()?;
        let reduced = match self.history {
            Ok(rows) => {
                let t = self
                    .row
                    .last_vote_timestamp
                    .ok_or_else(|| anyhow!("missing vote fence"))?;
                match latest(rows, t)? {
                    Some(pairs) => reduce(
                        pairs,
                        assignments,
                        &group_votes,
                        &visible.tids,
                        votes_per_mark,
                        dilution,
                    )?,
                    None => Reduced::without_history(Availability::Undecodable),
                }
            }
            Err(reason) => Reduced::without_history(reason),
        };
        let captured = Captured {
            row: self.row,
            aggregates: Aggregates {
                base_clusters,
                group_clusters,
                group_votes,
                history: reduced.history,
                marks: reduced.marks,
                metadata: visible.metadata,
                missing_flags: reduced.missing_flags,
                pooled: reduced.pooled,
                visible: visible.tids,
            },
        };
        if captured.aggregates.history == Availability::ConflictingChoices {
            return Err(Conflict(captured).into());
        }
        Ok(captured)
    }
}

#[cfg(test)]
#[path = "../tests/marks/reduce.rs"]
pub(crate) mod tests;
