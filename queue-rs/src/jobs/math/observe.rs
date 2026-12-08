//! The comparison of each update's three results with the Python engine's
//! document of the same update, and its one log line
//! (`math_shadow_observation`).
//!
//! **When.** In the math worker, right after a representativeness job's
//! finishing transaction committed as succeeded: that job is the last of its
//! update, so the update's PCA, k-means and representativeness results and its
//! capture are all in Postgres. An update whose chains were replaced before
//! its representativeness ran has no such job and so no line: that hole, just
//! before an update a chain is seeded again at, is expected and is no
//! failure.
//!
//! **What it may do.** Read, then log. [`read`] runs on the worker's own
//! connection in one read-only transaction (2 s a statement, 1 s a lock, and
//! no further statement once the whole read has taken 10 s), over the
//! queue's own tables only (`math_job_admissions`, `math_job_results`,
//! `math_job_inputs`: no vote, no `math_main`, nothing a vote, a comment or a
//! next-comment request uses) and it ends before anything is compared. It
//! writes nothing to the database and keeps nothing: what a chain did before
//! is read each time from the facts its results carry ([`carried`], written
//! with each result by the finish), or from the chain's rows for a result
//! stored before those. The comparison is of stored results the jobs
//! themselves just read or wrote, with no votes, so it is less work than any
//! of the three steps.
//!
//! **What it can never do.** Fail, retry or stop a job, a chain or the loop:
//! the job has already succeeded, and whatever goes wrong here (a capture
//! that does not parse, a result gone, a statement timed out, a panic) is
//! caught and becomes a line with the verdict `not_compared` and a fixed
//! reason ([`NotCompared`]). A line lost because the process died between the
//! commit and the line is accepted: nothing is stored to write it again, and
//! the next update's line reads the same chain.
//!
//! **The verdict.** "Agrees" is said only where something was tested.
//! - `agrees`: every exact value equal and every float within its tolerance,
//!   at least one update after the younger of the two chains was seeded.
//! - `agrees_at_seed`: the same at a chain's first update. There the
//!   in-conversation set, both orders, the base clusters and the groups all
//!   started from Python's own document of that same update, so their agreement
//!   tests little; a `differs` there is as real as anywhere, because the PCA's
//!   centre, the representativeness and the consensus come from the votes.
//! - `differs_in_window`: something differs and a named reason that holds for
//!   this update explains each difference.
//! - `differs`: some difference has none.
//! - `not_compared`.
//!
//! The fields, the tolerances, the reasons with the fields each explains, and
//! what the comparison cannot tell are in `math::compare`; the facts behind the
//! reasons are read here ([`reasons`]): the root of each chain and its tick (its
//! admission) and its first result's facts (`comments`, `in_conv`), the last
//! five results' facts (`skipped_updates`, `row_order`, `reseed`, `in_conv`),
//! how many results the chain has, and a new PCA chain's admission manifest
//! (`pca_start`). Each PCA and k-means result carries these for its own chain
//! in its facts ([`carried`]), so they are taken from the two rows the
//! comparison reads anyway; for a row stored before that, they are rebuilt
//! from the chain's rows, walked down through the results each run record
//! names, so that a result removed from the middle of a chain is never
//! counted as an update passed over. A chain whose history is incomplete
//! (cut, unreadable, or carried as such) is read as inside its window
//! (`history_incomplete`), and the line's two counts since the seed are then
//! null.
//!
//! **A judged update** (`"judged":1`, [`Judged::is_judged`]) is one that can be
//! counted as evidence: `agrees` or `differs`, at least one update after the
//! seed, and no reason in `window_reasons`. A conversation whose updates come
//! faster than its chains follow is seeded again and again and may never have
//! one. It then appears as many short chains, so the line also names the
//! conversation by an id that says nothing about it and outlives a new seed:
//! `first_chain`, the root job of the oldest PCA chain under the same chain key
//! ([`FIRST_CHAIN_SQL`]). Never the chain key: it is a plain SHA-256 over a
//! conversation number, which trying every number reverses. `first_chain` is on
//! a `not_compared` line too, unless the read failed before it. It changes only
//! when the oldest result does: when Python's tick starts again from a lower
//! number than that result's (its math was deleted and started over), or once
//! something deletes results.
//!
//! **The line** is one JSON object with the fixed keys of [`line`], all of
//! them on every line, null where there is nothing to say (an `<field>_equal`
//! of a float field too, when there was nothing to compare). It never carries a
//! participant, a comment, a vote, a coordinate, a comment's text or the
//! conversation: its ids are the queue's own (the PCA chain's root job, the
//! oldest PCA chain's and this job), its names come from closed lists, and its
//! numbers are counts, ticks, times and largest differences (three significant
//! digits).
//!
//! This file and `math::compare` are not in the steps' code identity
//! (`steps::code_digest`): they decide no stored byte.
use super::MathKind;
use super::admission::{Manifest, Reseed};
use super::due;
use super::steps::RunRecord;
use super::store::{self, ChainKey, JobContext, ResultRow};
use crate::math::capture::Capture;
use crate::math::compare::{
    Chain, Compared, Field, Held, PythonUpdate, Reason, RustUpdate, compare, in_conv_can_move,
    unexplained,
};
use polis_pca_kmeans::kmeans::IN_CONV_GREEDY_N;
use polis_pca_kmeans::smoother::GROUP_K_BUFFER;
use polis_pca_kmeans::state::{read_kmeans, read_pca, read_repness};
use postgres::error::SqlState;
use postgres::{Client, IsolationLevel, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The line's event name.
pub const EVENT: &str = "math_shadow_observation";
/// The version of the line's keys.
pub const SCHEMA: &str = "polis_jobs.math_shadow_observation/1";
/// How many of the chain's own updates before this one still count: the
/// smoother's buffer, after which a seed's lost count no longer decides k.
pub const WINDOW: usize = GROUP_K_BUFFER as usize;
/// No line is longer (a fixed set of keys and closed names: the longest
/// possible is about half of it, which a test holds).
pub const MAX_LINE_BYTES: usize = 4096;

const BOUNDS: &str = "SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'; \
     SET LOCAL idle_in_transaction_session_timeout='10s'; SET LOCAL TimeZone='UTC'";
/// Once the read has taken this long, no further statement is started.
const READ_LIMIT: Duration = Duration::from_secs(10);

/// The root job of the oldest chain under a chain key: the chain of the key's
/// lowest update. One step down `math_job_results_newest` from its other end,
/// however many chains and results the key has (the order is the index's own,
/// reversed). Parameters: env, chain key.
pub const FIRST_CHAIN_SQL: &str = "SELECT root_job_id FROM public.math_job_results \
     WHERE env=$1 AND chain_key=$2 ORDER BY order_key,job_id DESC LIMIT 1";

/// Why an update was not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotCompared {
    /// The worker could not get its database connection.
    NoConnection,
    /// A statement failed or timed out.
    ReadFailed,
    /// The whole read took longer than its limit.
    ReadTooSlow,
    /// The job's admission manifest is not one.
    ManifestUnreadable,
    /// One of the update's three results is not stored.
    ResultMissing,
    /// A result is not the one the job after it names, or not of this update.
    ResultMismatch,
    /// A result's bytes are not its stored form.
    ResultUnreadable,
    /// A step's run record is not stored or does not parse.
    RunRecordUnreadable,
    CaptureMissing,
    /// The capture's bytes are not its stored form, or of another update.
    CaptureUnreadable,
    /// The document in the capture is not the shape Python writes.
    DocumentUnreadable,
    Panicked,
}

impl NotCompared {
    pub const ALL: [NotCompared; 12] = [
        Self::NoConnection,
        Self::ReadFailed,
        Self::ReadTooSlow,
        Self::ManifestUnreadable,
        Self::ResultMissing,
        Self::ResultMismatch,
        Self::ResultUnreadable,
        Self::RunRecordUnreadable,
        Self::CaptureMissing,
        Self::CaptureUnreadable,
        Self::DocumentUnreadable,
        Self::Panicked,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::NoConnection => "no_connection",
            Self::ReadFailed => "read_failed",
            Self::ReadTooSlow => "read_too_slow",
            Self::ManifestUnreadable => "manifest_unreadable",
            Self::ResultMissing => "result_missing",
            Self::ResultMismatch => "result_mismatch",
            Self::ResultUnreadable => "result_unreadable",
            Self::RunRecordUnreadable => "run_record_unreadable",
            Self::CaptureMissing => "capture_missing",
            Self::CaptureUnreadable => "capture_unreadable",
            Self::DocumentUnreadable => "document_unreadable",
            Self::Panicked => "panicked",
        }
    }
}

impl From<postgres::Error> for NotCompared {
    fn from(_: postgres::Error) -> Self {
        Self::ReadFailed
    }
}

/// The verdict's names, in the order of the module's notes.
pub const VERDICTS: [&str; 5] = [
    "agrees",
    "agrees_at_seed",
    "differs_in_window",
    "differs",
    "not_compared",
];

/// One of a chain's last results, as its facts tell it. Also the form an
/// entry of the carried history takes in a result's facts ([`carried`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PastUpdate {
    /// The chain's first job.
    pub root: bool,
    /// Python updates passed over just before it.
    pub skipped: i64,
    /// PCA: its rows were not in Python's order.
    pub row_order_differs: bool,
    /// The class of a chain seeded again (its first job).
    pub reseed: Option<Reseed>,
    /// k-means: the size of its in-conversation set.
    pub in_conv: Option<i64>,
}

impl PastUpdate {
    /// A result's entry from the facts its step wrote; `root`: it is its
    /// chain's first job. The one reading of those facts, for the rows read
    /// back and for the carried history alike.
    pub fn of_facts(root: bool, facts: &Value) -> Self {
        PastUpdate {
            root,
            skipped: facts["skipped_updates"].as_i64().unwrap_or(0),
            row_order_differs: facts["row_order"] == "differs",
            reseed: facts["reseed"].as_str().and_then(Reseed::parse),
            in_conv: facts["in_conv"].as_i64(),
        }
    }
}

/// What Postgres holds of a chain up to the update compared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChainPast {
    /// The chain's results after its first.
    pub updates_since_seed: i64,
    /// Python updates since the chain's first that it has no result for.
    pub skipped_since_seed: i64,
    /// This update and at most [`WINDOW`] before it, newest first.
    pub recent: Vec<PastUpdate>,
    /// PCA: the comments at the chain's first update.
    pub comments_at_root: Option<i64>,
    /// k-means: the size of its in-conversation set at the chain's first update.
    pub in_conv_at_root: Option<i64>,
    /// PCA: the chain began in the window and its first job's start vectors
    /// are older than the update before it (`Manifest::pca_start`).
    pub started_from_an_older_update: bool,
    /// The carried history could not be built whole (`carried::Incomplete`):
    /// the counts since the seed and the root's facts are not known, and
    /// `recent` holds only the updates since. The chain is then read as
    /// inside its window (`Reason::HistoryIncomplete`).
    pub history_incomplete: bool,
}

/// The reasons the stored rows give for this update, each with the fields it
/// covers through the chain whose facts gave it.
pub fn reasons(pca: &ChainPast, kmeans: &ChainPast) -> Held {
    let mut held = Held::new();
    let can_move = in_conv_can_move(pca.comments_at_root, kmeans.in_conv_at_root);
    let mut hold = |reason: Reason, covered: BTreeSet<Field>| {
        held.entry(reason).or_default().extend(covered);
    };
    // A k-means chain admitted after its PCA chain's first update carries no
    // class of its own; the PCA chain's is the one that counts then.
    let class = pca
        .recent
        .iter()
        .chain(&kmeans.recent)
        .find_map(|u| u.reseed);
    let seeded = match class {
        None => Reason::Seeded,
        Some(Reseed::Rebuilt) => Reason::ReseededRebuilt,
        Some(Reseed::Parted) => Reason::ReseededParted,
    };
    for (chain, past) in [(Chain::Pca, pca), (Chain::Kmeans, kmeans)] {
        let any = |fact: fn(&PastUpdate) -> bool| past.recent.iter().any(fact);
        for (holds, reason) in [
            (any(|u| u.root), seeded),
            (any(|u| u.row_order_differs), Reason::RowOrder),
            (any(|u| u.skipped > 0), Reason::SkippedUpdates),
            (past.skipped_since_seed > 0, Reason::SkippedSinceSeed),
        ] {
            if holds {
                hold(reason, reason.covers(chain, can_move));
            }
        }
    }
    let floor = i64::try_from(IN_CONV_GREEDY_N).unwrap_or(i64::MAX);
    if class == Some(Reseed::Rebuilt)
        && kmeans
            .recent
            .iter()
            .any(|u| u.root && u.in_conv.is_some_and(|n| n <= floor))
    {
        let reason = Reason::RestartSmallConversation;
        hold(reason, reason.covers(Chain::Kmeans, can_move));
    }
    for (chain, past) in [(Chain::Pca, pca), (Chain::Kmeans, kmeans)] {
        if past.history_incomplete {
            let reason = Reason::HistoryIncomplete;
            hold(reason, reason.covers(chain, can_move));
        }
    }
    if pca.started_from_an_older_update {
        // Only where the new chain's power iteration began: what a seed of the
        // PCA chain covers, and neither order nor the in-conversation set,
        // which the seed gave.
        hold(
            Reason::SkippedUpdates,
            Reason::Seeded.covers(Chain::Pca, false),
        );
    }
    held
}

/// Everything one comparison reads.
pub struct Material {
    capture: Vec<u8>,
    capture_sha256: String,
    math_tick: i64,
    pca: ResultRow,
    kmeans: ResultRow,
    repness: ResultRow,
    pca_past: ChainPast,
    kmeans_past: ChainPast,
}

/// The read's transaction and when it began.
struct Reading<'a, 'b> {
    tx: &'a mut Transaction<'b>,
    env: &'a str,
    zid: i32,
    began: Instant,
    /// The optional read at a finish ([`finishing`]): when its allowance
    /// ends. Then no statement starts after it, each statement may wait only
    /// for what is left of it, and a walk reads one page; past it the read
    /// ends as `ReadTooSlow`. None for the comparison's own read.
    until: Option<Instant>,
}

impl Reading<'_, '_> {
    /// Before each statement: within the read's limit, and at a finish
    /// within its allowance, the statement's own waits (its run and its
    /// locks) bounded by what is left of it (one `SET LOCAL` round trip).
    fn in_time(&mut self) -> Result<(), NotCompared> {
        if self.began.elapsed() > READ_LIMIT {
            return Err(NotCompared::ReadTooSlow);
        }
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(NotCompared::ReadTooSlow);
            }
            // Whole milliseconds, never 0 (which would mean no limit).
            let ms = left.as_millis().max(1);
            self.tx
                .batch_execute(&format!(
                    "SET LOCAL statement_timeout={ms}; SET LOCAL lock_timeout={ms}"
                ))
                .map_err(|e| failed(self.until, &e))?;
        }
        Ok(())
    }

    fn result(
        &mut self,
        job: Uuid,
        sha256: Option<&str>,
        tick: i64,
    ) -> Result<ResultRow, NotCompared> {
        self.in_time()?;
        let row = store::result(self.tx, self.env, job)
            .map_err(|_| NotCompared::ReadFailed)?
            .ok_or(NotCompared::ResultMissing)?;
        if sha256.is_some_and(|s| s != row.output_sha256) || row.order_key != tick {
            return Err(NotCompared::ResultMismatch);
        }
        Ok(row)
    }

    fn input(&mut self, digest: &str) -> Result<Option<Vec<u8>>, NotCompared> {
        self.in_time()?;
        let until = self.until;
        store::input(self.tx, self.env, self.zid, digest).map_err(|e| failed_any(until, &e))
    }

    fn run_record(&mut self, input_digest: Option<&str>) -> Result<RunRecord, NotCompared> {
        let digest = input_digest.ok_or(NotCompared::RunRecordUnreadable)?;
        self.input(digest)?
            .and_then(|b| RunRecord::parse(&b))
            .ok_or(NotCompared::RunRecordUnreadable)
    }

    /// [`FIRST_CHAIN_SQL`] of the conversation's PCA chains, whose key is the
    /// same whatever chain is the active one.
    fn first_chain(&mut self, math_env: &str) -> Result<Option<Uuid>, NotCompared> {
        self.in_time()?;
        let key = due::chain_key(self.zid, math_env, MathKind::Pca, None);
        let row = self
            .tx
            .query_opt(FIRST_CHAIN_SQL, &[&self.env, &key.as_str()])?;
        Ok(row.map(|r| r.try_get(0)).transpose()?)
    }

    /// A chain up to `tick` as the comparison read it before histories were
    /// carried: its last results' facts (an index range), the count of its
    /// results (the chain's own, so it grows with the updates since its seed
    /// and never with other chains), its first result's facts and its root's
    /// tick. It cannot tell a result removed from the middle of a chain from
    /// an update the chain passed over, so it is no longer what the
    /// comparison reads ([`Self::reconstructed`] is); it is kept as the
    /// reference the tests hold the carried and reconstructed histories to.
    fn counted(&mut self, key: &ChainKey, root: Uuid, tick: i64) -> Result<Counted, NotCompared> {
        self.in_time()?;
        let limit = i64::try_from(WINDOW + 1).unwrap_or(i64::MAX);
        let rows = self.tx.query(
            "SELECT job_id,input_digest,facts FROM public.math_job_results \
             WHERE env=$1 AND chain_key=$2 AND root_job_id=$3 AND order_key<=$4 \
             ORDER BY order_key DESC,job_id LIMIT $5",
            &[&self.env, &key.as_str(), &root, &tick, &limit],
        )?;
        self.in_time()?;
        let results: i64 = self
            .tx
            .query_one(
                "SELECT count(*) FROM public.math_job_results \
                 WHERE env=$1 AND chain_key=$2 AND root_job_id=$3 AND order_key<=$4",
                &[&self.env, &key.as_str(), &root, &tick],
            )?
            .try_get(0)?;
        self.in_time()?;
        let root_tick = store::admission(self.tx, self.env, root)
            .map_err(|_| NotCompared::ReadFailed)?
            .and_then(|a| due::tick_of(&a.source_id))
            .ok_or(NotCompared::ResultMismatch)?;
        self.in_time()?;
        let first: Option<Value> = self
            .tx
            .query_opt(
                "SELECT facts FROM public.math_job_results WHERE env=$1 AND job_id=$2",
                &[&self.env, &root],
            )?
            .map(|r| r.try_get(0))
            .transpose()?;
        let at_root = |name: &str| first.as_ref().and_then(|facts| facts[name].as_i64());
        let updates_since_seed = (results - 1).max(0);
        let mut past = ChainPast {
            comments_at_root: at_root("comments"),
            in_conv_at_root: at_root("in_conv"),
            updates_since_seed,
            skipped_since_seed: (tick - root_tick - updates_since_seed).max(0),
            ..ChainPast::default()
        };
        for row in &rows {
            let (job, digest, facts): (Uuid, Option<String>, Value) =
                (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
            let update = PastUpdate::of_facts(job == root, &facts);
            if update.root && update.reseed.is_some() {
                let record = self.run_record(digest.as_deref())?;
                let manifest = self
                    .input(&record.manifest_sha256)?
                    .and_then(|b| Manifest::parse(&b).ok())
                    .ok_or(NotCompared::ManifestUnreadable)?;
                past.started_from_an_older_update = manifest
                    .pca_start
                    .is_some_and(|start| start.math_tick < root_tick - 1);
            }
            past.recent.push(update);
        }
        Ok(Counted { past, root_tick })
    }

    /// The whole history of a chain up to its result `start` (at `tick`),
    /// rebuilt only from what proves it continuous: each result's run record
    /// names the result it continued from (`RunRecord::previous`, written by
    /// the step that read it and never changed), so the chain's rows are
    /// walked from `start` down, newest first, each one required to be the
    /// result the one above it names, until the chain's first result or a
    /// result that carries a whole history. An update the chain passed over is
    /// no gap (the result after it names the one before it); a result removed
    /// from the middle is one (the result after it names a row that is not
    /// there), and so is a missing first result. Then this is `ResultMissing`
    /// or `ResultMismatch`, never a history counted over the gap. Bounded by
    /// the read's limits: [`WALK_ROWS`] rows a statement, each statement
    /// under the transaction's own timeouts, and none started after
    /// [`READ_LIMIT`]. At a finish ([`finishing`]) it reads one page only:
    /// a walk that reaches neither a whole history nor the first result
    /// within [`WALK_ROWS`] rows, or within [`FINISH_READ_TIME`], ends as
    /// `ReadTooSlow`.
    fn reconstructed(
        &mut self,
        key: &ChainKey,
        root: Uuid,
        start: Uuid,
        tick: i64,
    ) -> Result<carried::Carried, NotCompared> {
        let batch = i64::try_from(WALK_ROWS).unwrap_or(i64::MAX);
        // The entries walked past, newest first, and what the next row must be.
        let mut walked: Vec<PastUpdate> = Vec::new();
        let mut next: (Uuid, Option<String>) = (start, None);
        let mut below = (tick, true);
        loop {
            self.in_time()?;
            let until = self.until;
            let rows = self
                .tx
                .query(
                    "SELECT r.job_id,r.order_key,r.output_sha256,r.facts,i.body \
                 FROM public.math_job_results r LEFT JOIN public.math_job_inputs i \
                 ON i.env=r.env AND i.zid=r.zid AND i.digest=r.input_digest \
                 WHERE r.env=$1 AND r.chain_key=$2 AND r.root_job_id=$3 \
                 AND (r.order_key<$4 OR ($5 AND r.order_key=$4)) \
                 ORDER BY r.order_key DESC,r.job_id LIMIT $6",
                    &[&self.env, &key.as_str(), &root, &below.0, &below.1, &batch],
                )
                .map_err(|e| failed(until, &e))?;
            if rows.is_empty() {
                // The result named last is not there.
                return Err(NotCompared::ResultMissing);
            }
            for row in &rows {
                let (job, order_key, sha256, facts, body): (
                    Uuid,
                    i64,
                    String,
                    Value,
                    Option<Vec<u8>>,
                ) = (
                    row.try_get(0)?,
                    row.try_get(1)?,
                    row.try_get(2)?,
                    row.try_get(3)?,
                    row.try_get(4)?,
                );
                if job != next.0 || next.1.as_ref().is_some_and(|s| *s != sha256) {
                    // The next row of the chain is not the result named: that
                    // one is gone.
                    return Err(NotCompared::ResultMismatch);
                }
                let update = PastUpdate::of_facts(job == root, &facts);
                if let carried::Stored::Present(c) = carried::Stored::of(&facts)
                    && c.incomplete.is_none()
                {
                    return Ok(walked.into_iter().rev().fold(c, |c, u| c.then(u)));
                }
                if job == root {
                    walked.push(update);
                    return self.down_to_root(root, walked, &facts, body.as_deref());
                }
                let previous = body
                    .as_deref()
                    .and_then(RunRecord::parse)
                    .and_then(|r| r.previous)
                    .ok_or(NotCompared::RunRecordUnreadable)?;
                next = (
                    Uuid::parse_str(&previous.job_id)
                        .map_err(|_| NotCompared::RunRecordUnreadable)?,
                    Some(previous.output_sha256),
                );
                walked.push(update);
                below = (order_key, false);
            }
            if self.until.is_some() {
                // A finish reads one page. A short page held every row left
                // below, so the result named last is not there; a full one
                // leaves the walk over its allowance.
                return Err(if rows.len() < WALK_ROWS {
                    NotCompared::ResultMissing
                } else {
                    NotCompared::ReadTooSlow
                });
            }
        }
    }

    /// A history walked down to the chain's first result: `walked` every entry
    /// from the start down to the first result's own, newest first; `facts`
    /// and `record` the first result's.
    fn down_to_root(
        &mut self,
        root: Uuid,
        walked: Vec<PastUpdate>,
        facts: &Value,
        record: Option<&[u8]>,
    ) -> Result<carried::Carried, NotCompared> {
        self.in_time()?;
        let until = self.until;
        let root_tick = store::admission(self.tx, self.env, root)
            .map_err(|e| failed_any(until, &e))?
            .and_then(|a| due::tick_of(&a.source_id))
            .ok_or(NotCompared::ResultMismatch)?;
        let started = match walked.last().and_then(|u| u.reseed) {
            None => false,
            Some(_) => {
                let record = record
                    .and_then(RunRecord::parse)
                    .ok_or(NotCompared::RunRecordUnreadable)?;
                self.input(&record.manifest_sha256)?
                    .and_then(|b| Manifest::parse(&b).ok())
                    .ok_or(NotCompared::ManifestUnreadable)?
                    .pca_start
                    .is_some_and(|start| start.math_tick < root_tick - 1)
            }
        };
        let updates_since_seed = i64::try_from(walked.len()).unwrap_or(i64::MAX) - 1;
        Ok(carried::Carried {
            incomplete: None,
            updates_since_seed,
            root_tick: Some(root_tick),
            recent: walked.into_iter().take(WINDOW + 1).collect(),
            comments_at_root: facts["comments"].as_i64(),
            in_conv_at_root: facts["in_conv"].as_i64(),
            root_started_from_an_older_update: started,
        })
    }

    /// The previous result of the job `ctx` names (`job`): its tick and what
    /// its facts hold. One statement by its key. A row that is not there is a
    /// cut history; one of another chain, or not older, does not parse here.
    fn previous(
        &mut self,
        ctx: &JobContext,
        job: Uuid,
    ) -> Result<(i64, carried::Stored), NotCompared> {
        self.in_time()?;
        let until = self.until;
        let row = self
            .tx
            .query_opt(
                "SELECT root_job_id,order_key,facts FROM public.math_job_results \
                 WHERE env=$1 AND job_id=$2",
                &[&ctx.env, &job],
            )
            .map_err(|e| failed(until, &e))?
            .ok_or(NotCompared::ResultMissing)?;
        let columns = || -> Result<(Uuid, i64, Value), postgres::Error> {
            Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
        };
        let (root, tick, facts) = columns().map_err(|_| NotCompared::ResultUnreadable)?;
        if root != ctx.root_job_id || tick >= ctx.order_key {
            return Err(NotCompared::ResultUnreadable);
        }
        Ok((tick, carried::Stored::of(&facts)))
    }

    /// The history the comparison reads for one of the two results it reads:
    /// the one the row carries; for a row that carries none (stored before
    /// histories were carried), the one rebuilt from the chain's rows
    /// ([`Self::reconstructed`]). A carried history that does not parse, or a
    /// rebuilt one with a gap or an unreadable record in it, is read as
    /// incomplete, never counted over; a read that fails is the line's
    /// `not_compared`, as before.
    fn chain_past(&mut self, row: &ResultRow, tick: i64) -> Result<ChainPast, NotCompared> {
        let own = || PastUpdate::of_facts(row.job_id == row.root_job_id, &row.facts);
        let incomplete = |why| carried::Carried::incomplete(why, None, own()).past(tick);
        match carried::Stored::of(&row.facts) {
            carried::Stored::Present(c) => Ok(c.past(tick)),
            carried::Stored::Unreadable => Ok(incomplete(carried::Incomplete::Unreadable)),
            carried::Stored::Absent => {
                match self.reconstructed(&row.chain_key, row.root_job_id, row.job_id, tick) {
                    Ok(c) => Ok(c.past(tick)),
                    Err(e) => match carried::Incomplete::of(e) {
                        carried::Incomplete::ReadFailed => Err(e),
                        why => Ok(incomplete(why)),
                    },
                }
            }
        }
    }
}

/// How many of a chain's rows one statement of [`Reading::reconstructed`]
/// reads at most, and so how many older rows the optional read at a finish
/// walks at most: it reads one such page. A chosen bound, not a measurement.
pub const WALK_ROWS: usize = 128;

/// How long the optional read at a finish ([`finishing`]) may take in all,
/// from its first statement (the previous result's lookup) to its last (a
/// walk's page, the first result's admission, its manifest); each statement
/// may wait only for what is left of it. A chosen bound, not a measurement.
pub const FINISH_READ_TIME: Duration = Duration::from_millis(250);

/// What a failed statement means for the read: at a finish, a statement
/// cancelled by the allowance's own timeouts (the statement's or its lock's)
/// is the allowance spent, `ReadTooSlow`; anything else, and everything in
/// the comparison's own read, is a failed read, as before.
fn failed(until: Option<Instant>, e: &postgres::Error) -> NotCompared {
    let timed_out = matches!(
        e.code(),
        Some(c) if *c == SqlState::QUERY_CANCELED || *c == SqlState::LOCK_NOT_AVAILABLE
    );
    if until.is_some() && timed_out {
        NotCompared::ReadTooSlow
    } else {
        NotCompared::ReadFailed
    }
}

/// [`failed`], for a statement run by the store's own functions.
fn failed_any(until: Option<Instant>, e: &anyhow::Error) -> NotCompared {
    e.downcast_ref::<postgres::Error>()
        .map_or(NotCompared::ReadFailed, |e| failed(until, e))
}

/// What the rows of a chain say of it up to one update, and its root's tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counted {
    pub past: ChainPast,
    pub root_tick: i64,
}

/// One bounded read-only transaction of the comparison's own (the same
/// bounds as [`read`]) around `f`.
fn reading<T>(
    db: &mut Client,
    env: &str,
    zid: i32,
    f: impl FnOnce(&mut Reading) -> Result<T, NotCompared>,
) -> Result<T, NotCompared> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    let got = f(&mut Reading {
        tx: &mut tx,
        env,
        zid,
        began: Instant::now(),
        until: None,
    })?;
    tx.commit()?;
    Ok(got)
}

/// A chain's history up to `tick` as the comparison read it before
/// histories were carried (`Reading::counted`): the reference the tests hold
/// the carried and rebuilt histories to. Nothing in the worker reads it.
pub fn counted(
    db: &mut Client,
    env: &str,
    zid: i32,
    key: &ChainKey,
    root: Uuid,
    tick: i64,
) -> Result<Counted, NotCompared> {
    reading(db, env, zid, |r| r.counted(key, root, tick))
}

/// The optional read at a finish, around `f`: one read-only transaction with
/// the comparison's bounds, its statements within [`FINISH_READ_TIME`] of
/// `began` (see [`Reading::in_time`]) and a walk one page long. A read that
/// runs out of either is `ReadTooSlow`. Errors of `f` are its own to keep:
/// the transaction is then rolled back as it is dropped.
fn finishing<T, E>(
    db: &mut Client,
    env: &str,
    zid: i32,
    began: Instant,
    f: impl FnOnce(&mut Reading) -> Result<T, E>,
) -> Result<Result<T, E>, NotCompared> {
    let until = Some(began + FINISH_READ_TIME);
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(|e| failed(until, &e))?;
    tx.batch_execute(BOUNDS).map_err(|e| failed(until, &e))?;
    let got = f(&mut Reading {
        tx: &mut tx,
        env,
        zid,
        began,
        until,
    });
    if got.is_ok() {
        tx.commit().map_err(|e| failed(until, &e))?;
    }
    Ok(got)
}

/// The whole history of a chain up to its result `start` at `tick`, rebuilt
/// from rows proved continuous (`Reading::reconstructed`), in its own bounded
/// read-only transaction, with no allowance but the comparison's own read
/// limits: the reference the tests hold the rebuild to.
pub fn reconstructed(
    db: &mut Client,
    env: &str,
    zid: i32,
    key: &ChainKey,
    root: Uuid,
    start: Uuid,
    tick: i64,
) -> Result<carried::Carried, NotCompared> {
    reading(db, env, zid, |r| r.reconstructed(key, root, start, tick))
}

/// Reads what a succeeded representativeness job's update and its chains are,
/// in one bounded read-only transaction that ends before this returns. Only
/// what the job's manifest and the run records name is read, so it is the
/// update the job was for whatever was written since. `first_chain` is set as
/// soon as it is known, so that a read that fails after it still names it.
pub fn read(
    db: &mut Client,
    ctx: &JobContext,
    first_chain: &mut Option<Uuid>,
) -> Result<Material, NotCompared> {
    let manifest = Manifest::parse(&ctx.manifest).map_err(|_| NotCompared::ManifestUnreadable)?;
    let upstream = manifest
        .upstream
        .as_ref()
        .filter(|_| manifest.kind == MathKind::Repness.name())
        .ok_or(NotCompared::ManifestUnreadable)?;
    let id = |text: &str| Uuid::parse_str(text).map_err(|_| NotCompared::ManifestUnreadable);
    let tick = ctx.order_key;
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    let mut reading = Reading {
        tx: &mut tx,
        env: &ctx.env,
        zid: ctx.zid,
        began: Instant::now(),
        until: None,
    };
    *first_chain = reading.first_chain(&manifest.math_env)?;
    let repness = reading.result(ctx.job_id, None, tick)?;
    let kmeans = reading.result(
        id(&upstream.job_id)?,
        Some(upstream.output_sha256.as_str()),
        tick,
    )?;
    let folded_in = reading
        .run_record(kmeans.input_digest.as_deref())?
        .folded_in
        .ok_or(NotCompared::RunRecordUnreadable)?;
    let pca = reading.result(
        id(&folded_in.job_id)?,
        Some(folded_in.output_sha256.as_str()),
        tick,
    )?;
    let capture = reading
        .input(&manifest.capture.sha256)?
        .ok_or(NotCompared::CaptureMissing)?;
    // Each chain's history as its row carries it; a row stored before the
    // history was carried is rebuilt from the chain's rows.
    let pca_past = reading.chain_past(&pca, tick)?;
    let kmeans_past = reading.chain_past(&kmeans, tick)?;
    tx.commit()?;
    Ok(Material {
        capture,
        capture_sha256: manifest.capture.sha256,
        math_tick: tick,
        pca,
        kmeans,
        repness,
        pca_past,
        kmeans_past,
    })
}

impl Material {
    /// The PCA and k-means results the update was compared with, each with
    /// the history its chain was read to have: what the comparison selected,
    /// for the tests that hold that selection to the rows.
    pub fn chains(&self) -> [(&ResultRow, &ChainPast); 2] {
        [
            (&self.pca, &self.pca_past),
            (&self.kmeans, &self.kmeans_past),
        ]
    }
}

/// One update judged.
#[derive(Clone, Debug, PartialEq)]
pub struct Judged {
    pub compared: Compared,
    /// The reasons that hold, with the fields each covers here.
    pub reasons: Held,
    /// The differing fields no reason explains.
    pub unexplained: BTreeSet<Field>,
    /// The PCA chain's first job.
    pub chain: Uuid,
    /// The code that computed the representativeness result.
    pub code_digest: String,
    /// Of the younger of the PCA and k-means chains.
    pub updates_since_seed: i64,
    /// Python updates passed over just before this one, by either chain.
    pub skipped_updates: i64,
    /// Python updates passed over since the seed, by either chain.
    pub skipped_since_seed: i64,
    /// Either chain's carried history is incomplete: the two counts since
    /// the seed are not known, and the line says null for them.
    pub history_incomplete: bool,
}

impl Judged {
    pub fn verdict(&self) -> &'static str {
        if self.compared.differing().is_empty() {
            VERDICTS[usize::from(self.updates_since_seed == 0)]
        } else if self.unexplained.is_empty() {
            VERDICTS[2]
        } else {
            VERDICTS[3]
        }
    }

    /// Whether this update says something about the engines that no seed and no
    /// other reason had a part in: `agrees` or `differs`, at least one update
    /// after the seed, and no reason at all.
    pub fn is_judged(&self) -> bool {
        [VERDICTS[0], VERDICTS[3]].contains(&self.verdict())
            && self.updates_since_seed >= 1
            && self.reasons.is_empty()
    }
}

/// The comparison itself, with no connection.
pub fn judge(m: &Material) -> Result<Judged, NotCompared> {
    let capture = Capture::from_stored(&m.capture).map_err(|_| NotCompared::CaptureUnreadable)?;
    if capture.digest() != m.capture_sha256 || capture.math_tick() != m.math_tick {
        return Err(NotCompared::CaptureUnreadable);
    }
    let rust = RustUpdate::new(
        read_pca(&m.pca.output).map_err(|_| NotCompared::ResultUnreadable)?,
        read_kmeans(&m.kmeans.output).map_err(|_| NotCompared::ResultUnreadable)?,
        read_repness(&m.repness.output).map_err(|_| NotCompared::ResultUnreadable)?,
    )
    .map_err(|_| NotCompared::ResultUnreadable)?;
    let python = PythonUpdate::of(&capture).map_err(|_| NotCompared::DocumentUnreadable)?;
    let compared = compare(&rust, &python);
    let (pca, kmeans) = (&m.pca_past, &m.kmeans_past);
    let mut reasons = reasons(pca, kmeans);
    let differing = compared.differing();
    // An update passed over before the window has nothing left to explain once
    // the fields it lastingly changes are equal.
    reasons.retain(|reason, covered| {
        *reason != Reason::SkippedSinceSeed || !covered.is_disjoint(&differing)
    });
    if compared.consensus_tie {
        let tie = Reason::ConsensusTie;
        reasons.insert(tie, tie.covers(Chain::Pca, false));
    }
    let just_before = |past: &ChainPast| past.recent.first().map_or(0, |u| u.skipped);
    Ok(Judged {
        unexplained: unexplained(&differing, &reasons, compared.repness_tie),
        compared,
        reasons,
        chain: m.pca.root_job_id,
        code_digest: m.repness.code_digest.clone(),
        updates_since_seed: pca.updates_since_seed.min(kmeans.updates_since_seed),
        skipped_updates: just_before(pca).max(just_before(kmeans)),
        skipped_since_seed: pca.skipped_since_seed.max(kmeans.skipped_since_seed),
        history_incomplete: pca.history_incomplete || kmeans.history_incomplete,
    })
}

/// Names joined by commas, or "none": one string is one value to group by in
/// a log query.
fn names(list: impl Iterator<Item = &'static str>) -> String {
    let joined = list.collect::<Vec<_>>().join(",");
    if joined.is_empty() {
        "none".into()
    } else {
        joined
    }
}

/// A difference with three significant digits.
fn rounded(diff: f64) -> f64 {
    format!("{diff:.2e}").parse().unwrap_or(diff)
}

/// The line: one JSON object. Its keys are always all here: those of the
/// update and its verdict, then for each of [`Field::ALL`]
/// `<field>_equal` and, for a float field, `<field>_max_diff`, then the
/// three counts and the two times. `judged` is 1 or 0 on every line, a number
/// so that a log query can add it up.
pub fn line(
    ctx: &JobContext,
    first_chain: Option<Uuid>,
    judged: &Result<Judged, NotCompared>,
    read_ms: u64,
    compare_ms: u64,
) -> String {
    let j = judged.as_ref().ok();
    let mut o = Map::new();
    let mut put = |key: &str, value: Value| {
        o.insert(key.to_owned(), value);
    };
    put("event", json!(EVENT));
    put("schema", json!(SCHEMA));
    put("env", json!(ctx.env));
    put("job_id", json!(ctx.job_id.to_string()));
    put("first_chain", json!(first_chain.map(|id| id.to_string())));
    put("chain", json!(j.map(|j| j.chain.to_string())));
    put("math_tick", json!(ctx.order_key));
    put(
        "code",
        json!(j.map(|j| j.code_digest.chars().take(12).collect::<String>())),
    );
    put("verdict", json!(j.map_or(VERDICTS[4], Judged::verdict)));
    put("judged", json!(i32::from(j.is_some_and(Judged::is_judged))));
    put("reason", json!(judged.as_ref().err().map(|r| r.name())));
    // Not known while a chain's carried history is incomplete.
    let known = j.filter(|j| !j.history_incomplete);
    put(
        "updates_since_seed",
        json!(known.map(|j| j.updates_since_seed)),
    );
    put("skipped_updates", json!(j.map(|j| j.skipped_updates)));
    put(
        "skipped_since_seed",
        json!(known.map(|j| j.skipped_since_seed)),
    );
    put(
        "window_reasons",
        json!(j.map(|j| names(j.reasons.keys().map(|r| r.name())))),
    );
    put(
        "differing",
        json!(j.map(|j| names(j.compared.differing().iter().map(|f| f.name())))),
    );
    put(
        "unexplained",
        json!(j.map(|j| names(j.unexplained.iter().map(|f| f.name())))),
    );
    put("k_rust", json!(j.and_then(|j| j.compared.k_rust)));
    put("k_python", json!(j.and_then(|j| j.compared.k_python)));
    for field in Field::ALL {
        let outcome = j.and_then(|j| j.compared.outcomes.get(&field));
        put(
            &format!("{}_equal", field.name()),
            json!(outcome.and_then(|o| o.said(field))),
        );
        if field.tolerance().is_some() {
            put(
                &format!("{}_max_diff", field.name()),
                json!(outcome.and_then(|o| o.max_diff).map(rounded)),
            );
        }
    }
    put(
        "participants_in_another_group",
        json!(j.map(|j| j.compared.in_another_group)),
    );
    put(
        "participants_in_another_base_cluster",
        json!(j.map(|j| j.compared.in_another_base_cluster)),
    );
    put(
        "participants_in_one_in_conv_only",
        json!(j.map(|j| j.compared.in_one_in_conv_only)),
    );
    put("read_ms", json!(read_ms));
    put("compare_ms", json!(compare_ms));
    Value::Object(o).to_string()
}

/// Runs `f`; a panic is a reason like any other.
fn caught<T>(f: impl FnOnce() -> Result<T, NotCompared>) -> Result<T, NotCompared> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(Err(NotCompared::Panicked))
}

fn ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The line of one succeeded representativeness job: read, release, compare.
/// `db` is the worker's connection, or none when there is none to be had.
/// Never an error and never a panic.
pub fn observation(db: Option<&mut Client>, ctx: &JobContext) -> String {
    observed(
        ctx,
        |first_chain| match db {
            Some(db) => read(db, ctx, first_chain),
            None => Err(NotCompared::NoConnection),
        },
        judge,
    )
}

/// `observation` with its two halves given, so that a test can have either of
/// them panic.
fn observed(
    ctx: &JobContext,
    read: impl FnOnce(&mut Option<Uuid>) -> Result<Material, NotCompared>,
    judge: impl FnOnce(&Material) -> Result<Judged, NotCompared>,
) -> String {
    let began = Instant::now();
    let mut first_chain = None;
    let material = caught(|| read(&mut first_chain));
    let read_ms = ms(began);
    let began = Instant::now();
    let judged = material.and_then(|m| caught(|| judge(&m)));
    line(ctx, first_chain, &judged, read_ms, ms(began))
}

pub mod carried;

#[cfg(test)]
mod tests;
