//! Bounded single-transaction reader, executor, and orphan-input sweep for
//! math result retention (`1b` + `1c-ii`).
//!
//! Every retention pass runs on the math worker's own isolated connection in
//! one `READ COMMITTED` transaction under the shared conversation advisory
//! lock (`store::try_lock_conversation`), with a strict wall-time budget
//! checked before every SQL statement and every indivisible deletion unit.
//! Database pacing (`Pace::after`) always runs after `COMMIT` or `ROLLBACK` —
//! never while holding any lock.
use super::{
    Candidate, Candidates, Chain as PlanChain, Failure, Manifest as PlanManifest, NoPlan,
    Program as PlanProgram, Read, Removal, Rows, RunRecord as PlanRunRecord, StoredResult, Tail,
    protect,
};
use crate::jobs::config::KeepResults;
use crate::jobs::math::MathKind;
use crate::jobs::math::due;
use crate::jobs::math::pace::Pace;
use crate::jobs::math::store::{
    self, ADMISSION_SCHEMA, AdmissionFrame, ChainKey, ChainState,
    prune::{self, DeleteOutcome, PruneUnit},
};
use crate::math::{TIMED_OUT, described, sql_state};
use anyhow::Result;
use postgres::{Client, IsolationLevel, Transaction};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::time::{Duration, Instant, SystemTime};
use uuid::Uuid;

/// Database wall-time budget for one retention pass (checked including the
/// open transaction before every statement and every indivisible unit).
pub const RETAIN_PASS_LIMIT: Duration = Duration::from_millis(60);

/// Maximum planned removal units applied in one retention pass.
pub const MAX_JOBS_PER_PASS: usize = 8;

/// Maximum candidate rows fetched across all chains of one conversation in one
/// pass (applies strictly to candidate pages, never to protection reads).
pub const MAX_CANDIDATE_ROWS: usize = 500;

/// Remaining-admission ceiling above which the orphan-input sweep is skipped
/// while job removal continues.
pub const SWEEP_ADMISSION_BOUND: usize = 200;

/// Maximum orphan input rows selected for deletion in one pass.
pub const SWEEP_ROW_LIMIT: usize = 64;

/// Maximum orphan input bytes (by `pg_column_size`) deleted across a multi-row
/// sweep batch in one pass. Proved single-row exception: if the very first
/// orphan input alone exceeds `32 MiB`, it is deleted alone (1 row, no second
/// row started) so an oversized atom can never wedge cleanup permanently.
pub const SWEEP_BYTE_LIMIT: usize = 32 * 1024 * 1024;

/// Maximum byte length of an admission frame scanned by `M3` (only rows with
/// `octet_length(body) <= MAX_FRAME_BYTES` and exact `ADMISSION_PREFIX` are
/// decoded as frames).
const MAX_FRAME_BYTES: i32 = 4_096;

/// Maximum byte length of a manifest or run record fetched by `T0` / `M4`.
const MAX_MANIFEST_BYTES: i32 = 1_048_576;

/// Wire prefix of `store::AdmissionFrame` (serialized with `"schema"` first).
const ADMISSION_PREFIX: &str = "{\"schema\":\"polis-math.admission/1\"";

/// Manifest schemas recognized by `Ts` (`M4`). Any manifest whose parsed JSON
/// does not match one of these three exact schemas and its required fields
/// fails the sweep closed (`unknown_manifest_schema` or `malformed_manifest`).
const ROUTING_ADMISSION_SCHEMA: &str = "polis-math.routing-admission/1";

fn validate_sweep_manifest(body: &[u8], val: &Value) -> std::result::Result<(), &'static str> {
    let Some(obj) = val.as_object() else {
        return Err("malformed_manifest");
    };
    let Some(schema) = obj.get("schema").and_then(Value::as_str) else {
        return Err("unknown_manifest_schema");
    };
    if schema == super::super::admission::MANIFEST_SCHEMA {
        super::super::admission::Manifest::parse(body).map_err(|_| "malformed_manifest")?;
        return Ok(());
    }
    if schema == super::super::admission::REFUSAL_SCHEMA {
        let ok = obj.get("kind").and_then(Value::as_str).is_some()
            && obj.get("zid").and_then(Value::as_i64).is_some()
            && obj.get("math_env").and_then(Value::as_str).is_some()
            && obj.get("chain_key").and_then(Value::as_str).is_some()
            && obj
                .get("refused")
                .and_then(Value::as_object)
                .is_some_and(|r| {
                    r.get("math_tick").and_then(Value::as_i64).is_some()
                        && r.get("source_id").and_then(Value::as_str).is_some()
                        && r.get("reason").and_then(Value::as_str).is_some()
                });
        return if ok {
            Ok(())
        } else {
            Err("malformed_manifest")
        };
    }
    if schema == ROUTING_ADMISSION_SCHEMA {
        let ok = obj.get("kind").and_then(Value::as_str) == Some("routing_weights")
            && obj.get("zid").and_then(Value::as_i64).is_some()
            && obj.get("math_env").and_then(Value::as_str).is_some()
            && obj.get("chain_key").and_then(Value::as_str).is_some()
            && obj.contains_key("capture")
            && obj.contains_key("refused");
        return if ok {
            Ok(())
        } else {
            Err("malformed_manifest")
        };
    }
    Err("unknown_manifest_schema")
}

/// Immutable atom wire prefixes protected by migrations 000056 and 000058.
const TOPIC_REPORT_PREFIX: &[u8] = b"{\"schema\":\"polis-topic-report.inputs/1\",";
const BLOCS_ATOM_PREFIX: &[u8] = b"{\"schema\":\"polis-blocs.inputs/1\",";

/// Stages inside a retention pass where tests may inject deterministic
/// two-session barriers (zero overhead when unused).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassStage {
    /// Immediately after the conversation advisory try-lock is granted.
    AfterLock,
    /// Immediately after `T0` step 2 freezes unfinished tail IDs `U`.
    AfterTails,
    /// Immediately after building the `M3` frame argument vectors (`ckeys`, `sids`)
    /// and directly before sending the `M3` frame `SELECT`.
    BeforeFrameSelect,
    /// Immediately after building the batched newest-`N` argument vectors
    /// (`q_roots`, `q_keys`, `q_lims`) and directly before sending the newest-`N` `SELECT`.
    BeforeNewestSelect,
    /// Immediately after `T0` step 3c reads newest-`N` results and before
    /// candidate pages are read.
    AfterNewest,
    /// Immediately after candidate pages and planning succeed, before the
    /// first deletion unit runs.
    AfterCandidates,
    /// Immediately after `SAVEPOINT cand_page` and before the candidate `SELECT`.
    BeforeCandidateSelect,
    /// After collecting candidate IDs and before reading their queue states.
    BeforeCandidateStateSelect,
    /// After sorting, deduplicating and formatting the job IDs, before locking.
    BeforeJobLock,
    /// Immediately after taking the job locks and before `SET LOCAL statement_timeout='1s'`.
    AfterJobLock,
    /// Immediately after deletions finish and before `Ts` orphan sweep begins.
    BeforeSweep,
    /// Immediately after `SAVEPOINT sweep` and before `M1` chain read.
    BeforeSweepQuery,
    /// Immediately after building the `Ts` candidate argument vectors
    /// (`marked_vec`, `refused_vec`) and directly before sending the sweep candidate `SELECT`.
    BeforeSweepCandidatesSelect,
    /// Immediately after deletions and sweep finish and directly before `tx.commit()`.
    BeforeCommit,
    /// Invoked after a `40P01` deadlock before deciding whether to retry.
    OnDeadlockRetry,
}

/// Parameters controlling one retention pass.
#[derive(Debug, Clone, Copy)]
pub struct PassPolicy {
    pub keep: KeepResults,
    pub pass_limit: Duration,
    pub max_jobs: usize,
    pub max_candidate_rows: usize,
}

impl PassPolicy {
    pub fn new(keep: KeepResults) -> Self {
        Self {
            keep,
            pass_limit: RETAIN_PASS_LIMIT,
            max_jobs: MAX_JOBS_PER_PASS,
            max_candidate_rows: MAX_CANDIDATE_ROWS,
        }
    }
}

/// Process-local hints carried across passes. Postgres owns all correctness;
/// losing this state on restart only re-encounters refused IDs once and re-scans
/// listed conversations for quiet backlog.
#[derive(Debug, Default)]
pub struct RetentionState {
    pub owed: VecDeque<i32>,
    pub lock_skips: BTreeMap<i32, u32>,
    pub refused_jobs: BTreeSet<Uuid>,
    pub refused_digests: BTreeSet<String>,
    pub said_refused_jobs: BTreeSet<Uuid>,
    pub said_refused_digests: BTreeSet<String>,
    pub quiet_clean: BTreeSet<i32>,
    /// Conversations that returned `LockHeld` in the current idle sweep round,
    /// so quiet checks rotate past a busy key to give every other listed
    /// conversation a turn before sleeping `cfg.poll`.
    pub busy_skipped: BTreeSet<i32>,
    pub quiet_cursor: usize,
    pub quiet_checked_at: Option<Instant>,
}

impl RetentionState {
    /// Schedules `zid` on the FIFO owed list if not already present.
    pub fn mark_owed(&mut self, zid: i32) {
        if !self.owed.contains(&zid) {
            self.owed.push_back(zid);
        }
        self.quiet_clean.remove(&zid);
        self.quiet_checked_at = None;
    }

    /// Arms `quiet_checked_at` whenever every listed conversation is clean and
    /// no listed conversation is owed. Returns `true` when all listed
    /// conversations are clean with no owed work.
    pub fn arm_recheck_if_all_clean(&mut self, listed: &BTreeSet<i32>) -> bool {
        let owed_listed = self.owed.iter().any(|z| listed.contains(z));
        let all_clean = !listed.is_empty() && listed.iter().all(|z| self.quiet_clean.contains(z));
        if all_clean && !owed_listed {
            self.busy_skipped.clear();
            self.quiet_checked_at.get_or_insert_with(Instant::now);
            true
        } else {
            false
        }
    }

    /// Whether any listed conversation outside `busy_skipped` still needs a
    /// quiet/owed pass in the current idle round.
    pub fn has_non_busy_quiet_work(&self, listed: &BTreeSet<i32>) -> bool {
        let owed_ready = self
            .owed
            .iter()
            .any(|z| listed.contains(z) && !self.busy_skipped.contains(z));
        if owed_ready {
            return true;
        }
        listed
            .iter()
            .any(|z| !self.quiet_clean.contains(z) && !self.busy_skipped.contains(z))
    }

    /// Pops the oldest owed conversation that is still listed and distinct from
    /// `exclude`.
    pub fn pop_owed(&mut self, listed: &BTreeSet<i32>, exclude: Option<i32>) -> Option<i32> {
        let len = self.owed.len();
        for _ in 0..len {
            let zid = self.owed.pop_front()?;
            if !listed.contains(&zid) {
                continue;
            }
            if Some(zid) == exclude {
                self.owed.push_back(zid);
                continue;
            }
            return Some(zid);
        }
        None
    }

    fn pop_owed_not_busy(&mut self, listed: &BTreeSet<i32>) -> Option<i32> {
        let len = self.owed.len();
        for _ in 0..len {
            let zid = self.owed.pop_front()?;
            if !listed.contains(&zid) {
                continue;
            }
            if self.busy_skipped.contains(&zid) {
                self.owed.push_back(zid);
                continue;
            }
            return Some(zid);
        }
        None
    }

    /// Picks the next quiet listed conversation needing a bounded check when
    /// the worker is idle: non-busy owed conversations first, then round-robin
    /// over uncleaned non-busy listed conversations. When every remaining owed
    /// or uncleaned conversation was already `LockHeld` in this round, clears
    /// `busy_skipped` and returns `None` so the caller observes the ordinary
    /// poll delay before retrying busy keys.
    pub fn next_quiet(
        &mut self,
        listed_set: &BTreeSet<i32>,
        recheck_after: Duration,
    ) -> Option<i32> {
        if listed_set.is_empty() {
            return None;
        }
        if let Some(zid) = self.pop_owed_not_busy(listed_set) {
            return Some(zid);
        }
        let owed_listed = self.owed.iter().any(|z| listed_set.contains(z));
        if !owed_listed && listed_set.iter().all(|z| self.quiet_clean.contains(z)) {
            let checked_at = *self.quiet_checked_at.get_or_insert_with(Instant::now);
            if checked_at.elapsed() < recheck_after {
                return None;
            }
            self.quiet_clean.clear();
            self.busy_skipped.clear();
            self.quiet_checked_at = None;
        }
        let listed: Vec<i32> = listed_set.iter().copied().collect();
        let n = listed.len();
        for offset in 0..n {
            let idx = (self.quiet_cursor + offset) % n;
            let zid = listed[idx];
            if !self.quiet_clean.contains(&zid) && !self.busy_skipped.contains(&zid) {
                self.quiet_cursor = (idx + 1) % n;
                return Some(zid);
            }
        }
        self.busy_skipped.clear();
        None
    }
}

/// Outcome of the orphan-input sweep (`Ts`) inside a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepOutcome {
    NotRun,
    SkippedBudget,
    SkippedOverBound {
        admissions: usize,
    },
    Aborted(&'static str),
    NoOrphans,
    Swept {
        deleted: usize,
        bytes: usize,
        more: bool,
    },
    StoppedOnRefusal {
        deleted: usize,
        bytes: usize,
        digest: String,
    },
}

/// Top-level disposition of one retention pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PassOutcome {
    Disabled,
    LockHeld { consecutive: u32 },
    NoChains,
    NoPlan(NoPlan),
    Completed,
}

/// What a committed unit deleted. A result always matched the expected digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedRemoval {
    WholeJobWithResult(Uuid),
    WholeJobWithoutResult(Uuid),
    ResultOnly(Uuid),
}

/// Structured metrics from one retention pass (for logs and tests).
#[derive(Debug, Clone)]
pub struct PassReport {
    pub zid: i32,
    pub outcome: PassOutcome,
    pub planned_whole_jobs: usize,
    pub planned_result_only: usize,
    pub committed_whole_jobs: usize,
    pub committed_result_only: usize,
    /// Job IDs and removal kinds in the order the pass applied them.
    pub committed_removals: Vec<CommittedRemoval>,
    pub stopped_on_refusal: Option<(Uuid, String)>,
    pub cut_candidate_chains: usize,
    pub sweep: SweepOutcome,
    /// Number of `40P01` deadlocks observed during this pass.
    pub deadlocks: usize,
    /// Number of retry attempts actually started after a `40P01` deadlock
    /// (zero when the shared pass deadline had already expired).
    pub retries: usize,
    pub hold: Duration,
    pub longest_unit: Duration,
    pub remaining_debt: bool,
}

impl PassReport {
    fn empty(zid: i32, outcome: PassOutcome) -> Self {
        Self {
            zid,
            outcome,
            planned_whole_jobs: 0,
            planned_result_only: 0,
            committed_whole_jobs: 0,
            committed_result_only: 0,
            committed_removals: Vec::new(),
            stopped_on_refusal: None,
            cut_candidate_chains: 0,
            sweep: SweepOutcome::NotRun,
            deadlocks: 0,
            retries: 0,
            hold: Duration::ZERO,
            longest_unit: Duration::ZERO,
            remaining_debt: false,
        }
    }

    /// Whether another bounded pass on this conversation is expected to make
    /// further progress.
    pub fn more_work(&self) -> bool {
        matches!(self.outcome, PassOutcome::LockHeld { .. }) || self.remaining_debt
    }

    /// Concise operator-facing log line covering skip reason, planned and
    /// committed counts by type, hold, longest unit, and debt. Only passes
    /// that committed removals append job IDs in removal order within each type.
    pub fn summary_line(&self) -> String {
        let outcome = match &self.outcome {
            PassOutcome::Disabled => "disabled".to_owned(),
            PassOutcome::LockHeld { consecutive } => format!("lock_held(skip={consecutive})"),
            PassOutcome::NoChains => "no_chains".to_owned(),
            PassOutcome::NoPlan(np) => format!("no_plan({:?},{:?})", np.0, np.1),
            PassOutcome::Completed => "completed".to_owned(),
        };
        let sweep = match &self.sweep {
            SweepOutcome::NotRun => "not_run".to_owned(),
            SweepOutcome::SkippedBudget => "skipped_budget".to_owned(),
            SweepOutcome::SkippedOverBound { admissions } => {
                format!("skipped_over_bound({admissions})")
            }
            SweepOutcome::Aborted(why) => format!("aborted({why})"),
            SweepOutcome::NoOrphans => "no_orphans".to_owned(),
            SweepOutcome::Swept {
                deleted,
                bytes,
                more,
            } => format!("swept(rows={deleted},bytes={bytes},more={more})"),
            SweepOutcome::StoppedOnRefusal {
                deleted,
                bytes,
                digest,
            } => format!(
                "stopped_on_refusal(rows={deleted},bytes={bytes},digest={})",
                &digest[..digest.len().min(12)]
            ),
        };
        let summary = format!(
            "retention conv={} outcome={} planned=whole:{}/result_only:{} \
             committed=whole:{}/result_only:{} cut_chains={} deadlocks={} retries={} \
             sweep={} hold_ms={:.1} longest_unit_ms={:.1} debt={}",
            self.zid,
            outcome,
            self.planned_whole_jobs,
            self.planned_result_only,
            self.committed_whole_jobs,
            self.committed_result_only,
            self.cut_candidate_chains,
            self.deadlocks,
            self.retries,
            sweep,
            self.hold.as_secs_f64() * 1000.0,
            self.longest_unit.as_secs_f64() * 1000.0,
            self.remaining_debt,
        );
        if self.committed_removals.is_empty() {
            return summary;
        }
        let mut with_result = Vec::new();
        let mut without_result = Vec::new();
        let mut result_only = Vec::new();
        for removal in &self.committed_removals {
            match removal {
                CommittedRemoval::WholeJobWithResult(id) => with_result.push(id.to_string()),
                CommittedRemoval::WholeJobWithoutResult(id) => without_result.push(id.to_string()),
                CommittedRemoval::ResultOnly(id) => result_only.push(id.to_string()),
            }
        }
        format!(
            "{summary} committed_whole_job_ids_with_result=[{}] \
             committed_whole_job_ids_without_result=[{}] committed_result_only_job_ids=[{}]",
            with_result.join(","),
            without_result.join(","),
            result_only.join(","),
        )
    }
}

fn parse_chain_state(s: &str) -> Option<ChainState> {
    match s {
        "active" => Some(ChainState::Active),
        "superseded" => Some(ChainState::Superseded),
        "stopped" => Some(ChainState::Stopped),
        _ => None,
    }
}

fn is_finished_state(s: Option<&str>) -> bool {
    matches!(s, Some("succeeded" | "dead" | "cancelled"))
}

fn past_deadline(deadline: Instant) -> bool {
    Instant::now() >= deadline
}

fn is_timeout_error(err: &postgres::Error) -> bool {
    sql_state(err) == Some(TIMED_OUT)
}

fn extract_hex64_tokens(text: &str, out: &mut BTreeSet<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_hexdigit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                i += 1;
            }
            if i - start == 64 {
                out.insert(text[start..i].to_ascii_lowercase());
            }
        } else {
            i += 1;
        }
    }
}

/// Runs one paced retention pass for one conversation, pacing AFTER `COMMIT`
/// or `ROLLBACK` (never holding a lock during sleep) and retrying fresh on
/// `40P01` deadlock up to `prune::DEADLOCK_RETRIES`.
pub fn run_pass_paced(
    db: &mut Client,
    env: &str,
    label: &str,
    zid: i32,
    policy: PassPolicy,
    state: &mut RetentionState,
    pace: &mut Pace,
) -> Result<(PassReport, bool)> {
    run_pass_paced_with_hook(db, env, label, zid, policy, state, pace, &mut |_| {})
}

/// Like [`run_pass_paced`], invoking `hook` at named barriers inside the pass
/// transaction (for deterministic race tests).
#[allow(clippy::too_many_arguments)]
pub fn run_pass_paced_with_hook(
    db: &mut Client,
    env: &str,
    label: &str,
    zid: i32,
    policy: PassPolicy,
    state: &mut RetentionState,
    pace: &mut Pace,
    hook: &mut dyn FnMut(PassStage),
) -> Result<(PassReport, bool)> {
    let KeepResults::Newest(keep) = policy.keep else {
        // Explicit "all" runs ZERO cleanup SQL.
        return Ok((PassReport::empty(zid, PassOutcome::Disabled), true));
    };
    pace.begin_pass();
    let mut deadlocks = 0usize;
    let mut retries = 0usize;
    let total_start = Instant::now();
    let deadline = total_start
        .checked_add(policy.pass_limit)
        .unwrap_or(total_start);
    let outcome = loop {
        if past_deadline(deadline) {
            let mut rep = PassReport::empty(
                zid,
                PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
            );
            rep.deadlocks = deadlocks;
            rep.retries = retries;
            rep.hold = total_start.elapsed();
            break Ok(rep);
        }
        match run_pass_once(db, env, label, zid, keep, policy, state, deadline, hook) {
            Ok(mut rep) => {
                rep.deadlocks = deadlocks;
                rep.retries = retries;
                break Ok(rep);
            }
            Err(err) if prune::is_deadlock(&err) => {
                deadlocks += 1;
                hook(PassStage::OnDeadlockRetry);
                if deadlocks < prune::DEADLOCK_RETRIES && !past_deadline(deadline) {
                    prune::deadlock_backoff(deadlocks);
                    if past_deadline(deadline) {
                        let mut rep = PassReport::empty(
                            zid,
                            PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
                        );
                        rep.deadlocks = deadlocks;
                        rep.retries = retries;
                        rep.hold = total_start.elapsed();
                        break Ok(rep);
                    }
                    retries += 1;
                    continue;
                }
                if past_deadline(deadline) {
                    let mut rep = PassReport::empty(
                        zid,
                        PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
                    );
                    rep.deadlocks = deadlocks;
                    rep.retries = retries;
                    rep.hold = total_start.elapsed();
                    break Ok(rep);
                }
                break Err(err);
            }
            Err(err) => break Err(err),
        }
    };
    // Always pace AFTER transaction end (COMMIT or ROLLBACK), never under lock.
    let go_on = pace.after(total_start.elapsed());
    let report = outcome?;
    if matches!(report.outcome, PassOutcome::LockHeld { .. }) {
        state.mark_owed(zid);
        state.busy_skipped.insert(zid);
    } else if report.more_work() {
        state.busy_skipped.remove(&zid);
        state.quiet_clean.remove(&zid);
        state.quiet_checked_at = None;
    } else if matches!(
        report.outcome,
        PassOutcome::Completed | PassOutcome::NoChains
    ) {
        state.busy_skipped.remove(&zid);
        state.quiet_clean.insert(zid);
    }
    Ok((report, go_on))
}

#[allow(clippy::too_many_arguments)]
fn run_pass_once(
    db: &mut Client,
    env: &str,
    label: &str,
    zid: i32,
    keep: NonZeroUsize,
    policy: PassPolicy,
    state: &mut RetentionState,
    deadline: Instant,
    hook: &mut dyn FnMut(PassStage),
) -> Result<PassReport> {
    let pass_start = Instant::now();
    if past_deadline(deadline) {
        let mut rep = PassReport::empty(
            zid,
            PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
        );
        rep.hold = pass_start.elapsed();
        return Ok(rep);
    }
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    if past_deadline(deadline) {
        tx.rollback()?;
        let mut rep = PassReport::empty(
            zid,
            PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
        );
        rep.hold = pass_start.elapsed();
        return Ok(rep);
    }
    tx.batch_execute(
        "SET LOCAL statement_timeout='500ms'; SET LOCAL lock_timeout='1s'; \
         SET LOCAL idle_in_transaction_session_timeout='2s'; SET LOCAL TimeZone='UTC'",
    )?;

    // 1. Standalone conversation advisory try-lock BEFORE any read.
    if past_deadline(deadline) {
        tx.rollback()?;
        let mut rep = PassReport::empty(
            zid,
            PassOutcome::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)),
        );
        rep.hold = pass_start.elapsed();
        return Ok(rep);
    }
    if !store::try_lock_conversation(&mut tx, env, zid)? {
        tx.rollback()?;
        let n = state.lock_skips.entry(zid).or_insert(0);
        *n = n.saturating_add(1);
        let consecutive = *n;
        let mut rep = PassReport::empty(zid, PassOutcome::LockHeld { consecutive });
        rep.hold = pass_start.elapsed();
        return Ok(rep);
    }
    state.lock_skips.remove(&zid);
    hook(PassStage::AfterLock);

    // 2. T0 protection reads (fail closed: any error, budget overrun, or
    //    unreadable row rolls back with ZERO deletions and ZERO sweep).
    let (rows, unfinished_vec) =
        match read_protection(&mut tx, env, label, zid, keep, state, deadline, hook) {
            Ok(Some(v)) => v,
            Ok(None) => {
                tx.rollback()?;
                let mut rep = PassReport::empty(zid, PassOutcome::NoChains);
                rep.hold = pass_start.elapsed();
                return Ok(rep);
            }
            Err(ReadAbort::NoPlan(np)) => {
                tx.rollback()?;
                let mut rep = PassReport::empty(zid, PassOutcome::NoPlan(np));
                rep.hold = pass_start.elapsed();
                return Ok(rep);
            }
            Err(ReadAbort::Db(e)) => {
                drop(tx);
                return Err(e);
            }
        };

    // 3. Planner step 1: `retention::protect`.
    let program = PlanProgram::Math {
        zid,
        label: label.to_owned(),
    };
    let protection = match protect(&program, keep, Ok(&rows)) {
        Ok(p) => p,
        Err(np) => {
            tx.rollback()?;
            let mut rep = PassReport::empty(zid, PassOutcome::NoPlan(np));
            rep.hold = pass_start.elapsed();
            return Ok(rep);
        }
    };

    // 4. T0 step 4: candidate pages (per-chain savepoint, global 500-row cap,
    //    excluding protected results, U, and refused jobs BEFORE LIMIT).
    let (pages, sha_by_job, cut_chains, candidate_cap_hit) = match read_candidates(
        &mut tx,
        env,
        &rows,
        &unfinished_vec,
        protection.excluded_results(),
        &state.refused_jobs,
        policy,
        deadline,
        hook,
    ) {
        Ok(v) => v,
        Err(ReadAbort::NoPlan(np)) => {
            tx.rollback()?;
            let mut rep = PassReport::empty(zid, PassOutcome::NoPlan(np));
            rep.hold = pass_start.elapsed();
            return Ok(rep);
        }
        Err(ReadAbort::Db(e)) => {
            drop(tx);
            return Err(e);
        }
    };

    // 5. Planner step 2: `protection.removals(&pages)` (fails closed on any
    //    contradictory short read before ANY deletion or sweep).
    let all_removals = match protection.removals(&pages) {
        Ok(r) => r,
        Err(np) => {
            tx.rollback()?;
            let mut rep = PassReport::empty(zid, PassOutcome::NoPlan(np));
            rep.hold = pass_start.elapsed();
            return Ok(rep);
        }
    };
    hook(PassStage::AfterCandidates);

    let total_planned = all_removals.len();
    let bounded_removals: Vec<Removal> = all_removals.into_iter().take(policy.max_jobs).collect();
    let mut rep = PassReport::empty(zid, PassOutcome::Completed);
    rep.cut_candidate_chains = cut_chains;
    rep.planned_whole_jobs = bounded_removals
        .iter()
        .filter(|r| matches!(r, Removal::WholeJob(_)))
        .count();
    rep.planned_result_only = bounded_removals
        .iter()
        .filter(|r| matches!(r, Removal::ResultOnly(_)))
        .count();

    // 6. Sorted batched per-job advisory locks BEFORE row locks (`result -> job`).
    let mut executed_all_bounded = true;
    if !bounded_removals.is_empty() {
        let locks = prune::JobLocks::prepare(bounded_removals.iter().map(|r| match *r {
            Removal::ResultOnly(id) | Removal::WholeJob(id) => id,
        }));
        hook(PassStage::BeforeJobLock);
        if past_deadline(deadline) {
            executed_all_bounded = false;
        } else {
            locks.acquire(&mut tx, env)?;
            hook(PassStage::AfterJobLock);
            if past_deadline(deadline) {
                executed_all_bounded = false;
            } else {
                tx.batch_execute("SET LOCAL statement_timeout='1s'")?;

                for rem in &bounded_removals {
                    if past_deadline(deadline) {
                        executed_all_bounded = false;
                        break;
                    }
                    let unit_start = Instant::now();
                    match *rem {
                        Removal::ResultOnly(job_id) => {
                            let Some(expected_sha) = sha_by_job.get(&job_id) else {
                                rep.stopped_on_refusal =
                                    Some((job_id, "missing_expected_result_digest".to_owned()));
                                executed_all_bounded = false;
                                break;
                            };
                            let mut sp = tx.savepoint("one_result")?;
                            let res = sp.execute(
                                "DELETE FROM public.math_job_results \
                             WHERE env=$1 AND job_id=$2 AND output_sha256=$3",
                                &[&env, &job_id, &expected_sha],
                            );
                            match res {
                                Ok(1) => {
                                    sp.commit()?;
                                    rep.committed_result_only += 1;
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                }
                                Ok(_) => {
                                    sp.rollback()?;
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                    rep.stopped_on_refusal =
                                        Some((job_id, "result_mismatch".to_owned()));
                                    executed_all_bounded = false;
                                    break;
                                }
                                Err(e) => {
                                    let is_dl =
                                        e.as_db_error().map(|d| d.code().code()) == Some("40P01");
                                    sp.rollback()?;
                                    if is_dl {
                                        return Err(e.into());
                                    }
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                    rep.stopped_on_refusal = Some((job_id, described(&e.into())));
                                    executed_all_bounded = false;
                                    break;
                                }
                            }
                        }
                        Removal::WholeJob(job_id) => {
                            let unit = match sha_by_job.get(&job_id) {
                                Some(sha) => PruneUnit::with_result(job_id, sha.clone()),
                                None => PruneUnit::whole_job(job_id),
                            };
                            match prune::delete_job_locked_in_transaction(&mut tx, env, &unit) {
                                Ok(DeleteOutcome::Deleted) => {
                                    rep.committed_whole_jobs += 1;
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                }
                                Ok(DeleteOutcome::Missing) => {
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                    rep.stopped_on_refusal = Some((job_id, "missing".to_owned()));
                                    executed_all_bounded = false;
                                    break;
                                }
                                Ok(DeleteOutcome::Refused(code)) => {
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                    if code != "result_mismatch" {
                                        state.refused_jobs.insert(job_id);
                                    }
                                    rep.stopped_on_refusal = Some((job_id, code));
                                    executed_all_bounded = false;
                                    break;
                                }
                                Err(e) if prune::is_deadlock(&e) => return Err(e),
                                Err(e) => {
                                    // `delete_job_locked_in_transaction` drops its
                                    // uncommitted savepoint on error, restoring tx
                                    // state so earlier units still commit cleanly.
                                    rep.longest_unit = rep.longest_unit.max(unit_start.elapsed());
                                    rep.stopped_on_refusal = Some((job_id, described(&e)));
                                    executed_all_bounded = false;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 7. Ts orphan-input sweep AFTER `result -> job` deletions, strictly
    //    inside the same shared deadline. On ANY refusal in the job loop, stop
    //    immediately and commit only the accepted prefix — never sweep.
    hook(PassStage::BeforeSweep);
    if rep.stopped_on_refusal.is_some() {
        rep.sweep = SweepOutcome::NotRun;
    } else if !past_deadline(deadline) {
        rep.sweep = run_input_sweep(
            &mut tx,
            env,
            zid,
            &mut state.refused_digests,
            deadline,
            hook,
        )?;
    } else {
        rep.sweep = SweepOutcome::SkippedBudget;
    }

    // 8. Single COMMIT releasing job locks and conversation lock together.
    hook(PassStage::BeforeCommit);
    tx.commit()?;
    rep.hold = pass_start.elapsed();
    let committed_jobs = rep.committed_whole_jobs + rep.committed_result_only;
    // The loop stops at the first unaccepted unit, so the commit covers this exact prefix.
    // The same digest map selected with_result, which requires one matching deletion.
    rep.committed_removals = bounded_removals
        .into_iter()
        .take(committed_jobs)
        .map(|removal| match removal {
            Removal::WholeJob(id) if sha_by_job.contains_key(&id) => {
                CommittedRemoval::WholeJobWithResult(id)
            }
            Removal::WholeJob(id) => CommittedRemoval::WholeJobWithoutResult(id),
            Removal::ResultOnly(id) => CommittedRemoval::ResultOnly(id),
        })
        .collect();
    let job_debt = total_planned > policy.max_jobs
        || !executed_all_bounded
        || cut_chains > 0
        || candidate_cap_hit
        || committed_jobs >= policy.max_jobs;
    // Over-bound admissions (`> 200`) are actionable debt only while job
    // removals are making progress or remain queued; when 0 jobs are removable
    // (e.g. `keep = 100` retaining >= 300 active results), back off to the
    // ordinary poll interval instead of hot-spinning.
    let sweep_has_more = match &rep.sweep {
        SweepOutcome::SkippedBudget
        | SweepOutcome::Swept { more: true, .. }
        | SweepOutcome::StoppedOnRefusal { .. } => true,
        SweepOutcome::SkippedOverBound { .. } => committed_jobs > 0 || job_debt,
        SweepOutcome::NotRun | SweepOutcome::NoOrphans | SweepOutcome::Aborted(_) => false,
        SweepOutcome::Swept { more: false, .. } => false,
    };
    rep.remaining_debt = job_debt || sweep_has_more;
    Ok(rep)
}

enum ReadAbort {
    NoPlan(NoPlan),
    Db(anyhow::Error),
}

fn map_read_err(read: Read, err: postgres::Error) -> ReadAbort {
    if err.as_db_error().map(|d| d.code().code()) == Some("40P01") {
        return ReadAbort::Db(err.into());
    }
    if is_timeout_error(&err) {
        ReadAbort::NoPlan(NoPlan(read, Failure::TimeLimit))
    } else {
        ReadAbort::NoPlan(NoPlan(read, Failure::Failed))
    }
}

/// Single-parse O(N) `jsonb` hash join over `(env, zid)` admission frames
/// matching `wanted` `(chain_key, source_id)` pairs. Never scans with
/// `LIKE ANY` and fails closed on any non-UTF8, non-JSON, or schema-mismatched
/// frame matching `ADMISSION_PREFIX`.
fn fetch_frames_matching(
    tx: &mut impl postgres::GenericClient,
    env: &str,
    zid: i32,
    wanted: &[(String, String)],
    deadline: Instant,
    hook: &mut dyn FnMut(PassStage),
) -> std::result::Result<Vec<(String, AdmissionFrame)>, ReadAbort> {
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let ckeys: Vec<&str> = wanted.iter().map(|(k, _)| k.as_str()).collect();
    let sids: Vec<&str> = wanted.iter().map(|(_, s)| s.as_str()).collect();
    hook(PassStage::BeforeFrameSelect);
    if past_deadline(deadline) {
        return Err(ReadAbort::NoPlan(NoPlan(Read::Frames, Failure::TimeLimit)));
    }
    let frame_rows = tx
        .query(
            "WITH want(ckey, sid) AS ( \
               SELECT DISTINCT w.ckey, w.sid \
               FROM unnest($5::text[], $6::text[]) AS w(ckey, sid) \
             ), \
             frames AS ( \
               SELECT i.digest, i.body, \
                      convert_from(i.body, 'UTF8')::jsonb AS doc \
               FROM public.math_job_inputs i \
               WHERE i.env=$1 AND i.zid=$2 \
                 AND CASE WHEN octet_length(i.body) <= $3 \
                          THEN substring(i.body FROM 1 FOR 34) = convert_to($4::text, 'UTF8') \
                          ELSE false END \
             ) \
             SELECT f.digest, f.body \
             FROM frames f \
             JOIN want w \
               ON w.ckey = f.doc->>'chain_key' \
              AND w.sid  = f.doc->>'source_id'",
            &[
                &env,
                &zid,
                &MAX_FRAME_BYTES,
                &ADMISSION_PREFIX,
                &ckeys,
                &sids,
            ],
        )
        .map_err(|e| map_read_err(Read::Frames, e))?;
    let mut frames = Vec::with_capacity(frame_rows.len());
    for r in frame_rows {
        let digest: String = r.try_get(0).map_err(|e| map_read_err(Read::Frames, e))?;
        let body: Vec<u8> = r.try_get(1).map_err(|e| map_read_err(Read::Frames, e))?;
        let frame = serde_json::from_slice::<AdmissionFrame>(&body)
            .map_err(|_| ReadAbort::NoPlan(NoPlan(Read::Frames, Failure::Unreadable)))?;
        if frame.schema != ADMISSION_SCHEMA {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Frames, Failure::Unreadable)));
        }
        frames.push((digest, frame));
    }
    Ok(frames)
}

type ProtectionBundle = (Rows, Vec<Uuid>);

#[allow(clippy::too_many_arguments)]
fn read_protection(
    tx: &mut Transaction<'_>,
    env: &str,
    label: &str,
    zid: i32,
    keep: NonZeroUsize,
    state: &RetentionState,
    deadline: Instant,
    hook: &mut dyn FnMut(PassStage),
) -> std::result::Result<Option<ProtectionBundle>, ReadAbort> {
    if past_deadline(deadline) {
        return Err(ReadAbort::NoPlan(NoPlan(Read::Chains, Failure::TimeLimit)));
    }
    let kinds: [&str; 3] = [
        MathKind::Pca.name(),
        MathKind::Kmeans.name(),
        MathKind::Repness.name(),
    ];
    let chain_rows = tx
        .query(
            "SELECT root_job_id, kind, chain_key, state, created_at \
             FROM public.math_job_chains \
             WHERE env=$1 AND zid=$2 AND kind = ANY($3::text[])",
            &[&env, &zid, &&kinds[..]],
        )
        .map_err(|e| map_read_err(Read::Chains, e))?;
    if chain_rows.is_empty() {
        return Ok(None);
    }
    let root_ids: Vec<Uuid> = chain_rows
        .iter()
        .map(|r| r.try_get(0))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| map_read_err(Read::Chains, e))?;

    // T0 step 2: indexed newest + two successor lookups (due.rs:195-209),
    // never an unindexed scan of admissions, fixing unfinished tail set U.
    if past_deadline(deadline) {
        return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::TimeLimit)));
    }
    let tail_rows = tx
        .query(
            "SELECT c.root_job_id, \
                    ra.source_id AS root_source, \
                    t.job_id AS tail_job, \
                    t.previous_job_id AS tail_prev, \
                    t.source_id AS tail_source, \
                    q.state AS tail_state, \
                    CASE \
                      WHEN q.state IN ('succeeded', 'dead', 'cancelled') THEN nr.job_id \
                      WHEN nr.job_id = t.job_id THEN prev_nr.job_id \
                      ELSE nr.job_id \
                    END AS newest_job, \
                    tn.job_id AS unexpected_succ \
             FROM public.math_job_chains c \
             LEFT JOIN public.math_job_admissions ra \
               ON ra.env = $1::text AND ra.job_id = c.root_job_id \
             LEFT JOIN LATERAL ( \
               SELECT r.job_id FROM public.math_job_results r \
               WHERE r.env = $1::text AND r.chain_key = c.chain_key \
                 AND r.root_job_id = c.root_job_id \
                 AND r.order_key >= split_part(split_part(ra.source_id, ';', 1), ':', 2)::int8 \
               ORDER BY r.order_key DESC, r.job_id LIMIT 1 \
             ) nr ON true \
             LEFT JOIN public.math_job_admissions ns \
               ON ns.env = $1::text AND ns.root_job_id = c.root_job_id \
              AND ns.previous_job_id = nr.job_id \
             LEFT JOIN public.math_job_admissions t \
               ON t.env = $1::text AND t.job_id = COALESCE(ns.job_id, nr.job_id, ra.job_id) \
             LEFT JOIN public.math_job_admissions tn \
               ON tn.env = $1::text AND tn.root_job_id = c.root_job_id \
              AND tn.previous_job_id = t.job_id \
             LEFT JOIN public.polis_queue_jobs q \
               ON q.env = $1::text AND q.job_id = t.job_id \
             LEFT JOIN LATERAL ( \
               SELECT r.job_id FROM public.math_job_results r \
               WHERE r.env = $1::text AND r.chain_key = c.chain_key \
                 AND r.root_job_id = c.root_job_id \
                 AND r.order_key >= split_part(split_part(ra.source_id, ';', 1), ':', 2)::int8 \
                 AND r.job_id <> t.job_id \
               ORDER BY r.order_key DESC, r.job_id LIMIT 1 \
             ) prev_nr ON (nr.job_id = t.job_id \
               AND COALESCE(q.state, '') NOT IN ('succeeded', 'dead', 'cancelled')) \
             WHERE c.env = $1::text AND c.root_job_id = ANY($2::uuid[])",
            &[&env, &root_ids],
        )
        .map_err(|e| map_read_err(Read::Tails, e))?;

    let mut tail_by_root: BTreeMap<Uuid, (i64, Tail)> = BTreeMap::new();
    let mut unfinished_vec: Vec<Uuid> = Vec::new();
    for r in &tail_rows {
        let root: Uuid = r.try_get(0).map_err(|e| map_read_err(Read::Tails, e))?;
        let root_source: Option<String> = r.try_get(1).map_err(|e| map_read_err(Read::Tails, e))?;
        let Some(root_source) = root_source else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Missing)));
        };
        let Some(root_order) = due::tick_of(&root_source) else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Unreadable)));
        };
        let tail_job: Option<Uuid> = r.try_get(2).map_err(|e| map_read_err(Read::Tails, e))?;
        let Some(tail_job) = tail_job else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Missing)));
        };
        let tail_prev: Option<Uuid> = r.try_get(3).map_err(|e| map_read_err(Read::Tails, e))?;
        let tail_source: Option<String> = r.try_get(4).map_err(|e| map_read_err(Read::Tails, e))?;
        let Some(tail_source) = tail_source else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Missing)));
        };
        let tail_state: Option<String> = r.try_get(5).map_err(|e| map_read_err(Read::Tails, e))?;
        let newest: Option<Uuid> = r.try_get(6).map_err(|e| map_read_err(Read::Tails, e))?;
        let unexpected_successor: Option<Uuid> =
            r.try_get(7).map_err(|e| map_read_err(Read::Tails, e))?;
        if !is_finished_state(tail_state.as_deref()) {
            unfinished_vec.push(tail_job);
        }
        tail_by_root.insert(
            root,
            (
                root_order,
                Tail {
                    job: tail_job,
                    previous: tail_prev,
                    source: tail_source,
                    state: tail_state,
                    newest,
                    unexpected_successor,
                },
            ),
        );
    }
    if tail_by_root.len() != chain_rows.len() {
        return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Missing)));
    }
    hook(PassStage::AfterTails);

    let mut rows = Rows {
        chains: BTreeMap::new(),
        results: BTreeMap::new(),
        frames: Vec::new(),
        manifests: BTreeMap::new(),
        records: BTreeMap::new(),
        inputs: BTreeSet::new(),
        refused: state.refused_jobs.clone(),
    };
    for r in &chain_rows {
        let root: Uuid = r.try_get(0).map_err(|e| map_read_err(Read::Chains, e))?;
        let kind_s: String = r.try_get(1).map_err(|e| map_read_err(Read::Chains, e))?;
        let key_s: String = r.try_get(2).map_err(|e| map_read_err(Read::Chains, e))?;
        let state_s: String = r.try_get(3).map_err(|e| map_read_err(Read::Chains, e))?;
        let created: SystemTime = r.try_get(4).map_err(|e| map_read_err(Read::Chains, e))?;
        let Some(kind) = MathKind::parse(&kind_s) else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Chains, Failure::Unreadable)));
        };
        let Ok(key) = ChainKey::parse(&key_s) else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Chains, Failure::Unreadable)));
        };
        let Some(chain_state) = parse_chain_state(&state_s) else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Chains, Failure::Unreadable)));
        };
        let Some((root_order, tail)) = tail_by_root.remove(&root) else {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Tails, Failure::Missing)));
        };
        rows.chains.insert(
            root,
            PlanChain {
                key,
                kind,
                state: chain_state,
                created,
                root_order,
                tail,
            },
        );
    }

    // T0 step 3a/3b: only scan M3 frames in T0 when there is an unfinished tail.
    // On quiet/backlog passes with zero unfinished jobs, Ts runs M3 only after
    // M2 confirms remaining admissions <= 200.
    let unfinished_set: BTreeSet<Uuid> = unfinished_vec.iter().copied().collect();
    let mut bound_result_ids: BTreeSet<Uuid> = BTreeSet::new();
    if !unfinished_set.is_empty() {
        let wanted_u: Vec<(String, String)> = rows
            .chains
            .values()
            .filter(|c| unfinished_set.contains(&c.tail.job))
            .map(|c| (c.key.as_str().to_owned(), c.tail.source.clone()))
            .collect();
        let frames = fetch_frames_matching(tx, env, zid, &wanted_u, deadline, hook)?;
        let mut needed_manifests = BTreeSet::<String>::new();
        for (_, f) in &frames {
            needed_manifests.insert(f.manifest_sha256.clone());
            rows.frames.push(f.clone());
        }

        let mut needed_inputs = BTreeSet::<String>::new();
        if !needed_manifests.is_empty() {
            let dvec: Vec<String> = needed_manifests.iter().cloned().collect();
            if past_deadline(deadline) {
                return Err(ReadAbort::NoPlan(NoPlan(
                    Read::Manifests,
                    Failure::TimeLimit,
                )));
            }
            let m_rows = tx
                .query(
                    "SELECT digest, body FROM public.math_job_inputs \
                     WHERE env=$1 AND zid=$2 AND digest = ANY($3::text[]) \
                       AND octet_length(body) <= $4",
                    &[&env, &zid, &dvec, &MAX_MANIFEST_BYTES],
                )
                .map_err(|e| map_read_err(Read::Manifests, e))?;
            for r in m_rows {
                let d: String = r.try_get(0).map_err(|e| map_read_err(Read::Manifests, e))?;
                let body: Vec<u8> = r.try_get(1).map_err(|e| map_read_err(Read::Manifests, e))?;
                let pm = PlanManifest::math(&body).map_err(ReadAbort::NoPlan)?;
                needed_inputs.insert(pm.capture.clone());
                if let Some(s) = &pm.seed {
                    needed_inputs.insert(s.clone());
                }
                for b in [&pm.previous, &pm.upstream, &pm.pca_start]
                    .into_iter()
                    .flatten()
                {
                    bound_result_ids.insert(b.job);
                }
                rows.manifests.insert(d, pm);
            }
        }
        if !needed_inputs.is_empty() {
            let ivec: Vec<String> = needed_inputs.iter().cloned().collect();
            if past_deadline(deadline) {
                return Err(ReadAbort::NoPlan(NoPlan(Read::Inputs, Failure::TimeLimit)));
            }
            let i_rows = tx
                .query(
                    "SELECT digest FROM public.math_job_inputs \
                     WHERE env=$1 AND zid=$2 AND digest = ANY($3::text[])",
                    &[&env, &zid, &ivec],
                )
                .map_err(|e| map_read_err(Read::Inputs, e))?;
            for r in i_rows {
                let d: String = r.try_get(0).map_err(|e| map_read_err(Read::Inputs, e))?;
                rows.inputs.insert(d);
            }
        }
    }

    // T0 step 3c: newest N results per root in ONE batched LATERAL query,
    // excluding U before LIMIT. Check deadline AFTER constructing argument vectors.
    let mut q_roots = Vec::with_capacity(rows.chains.len());
    let mut q_keys = Vec::with_capacity(rows.chains.len());
    let mut q_lims = Vec::with_capacity(rows.chains.len());
    for (&root, c) in &rows.chains {
        q_roots.push(root);
        q_keys.push(c.key.as_str().to_owned());
        q_lims.push(if c.state == ChainState::Active {
            keep.get() as i64
        } else {
            1
        });
    }
    hook(PassStage::BeforeNewestSelect);
    if past_deadline(deadline) {
        return Err(ReadAbort::NoPlan(NoPlan(Read::Results, Failure::TimeLimit)));
    }
    let newest_rows = tx
        .query(
            "SELECT r.job_id, r.root_job_id, r.order_key, r.output_sha256, r.input_digest \
             FROM unnest($2::uuid[], $3::text[], $4::bigint[]) AS q(root_id, ckey, lim) \
             CROSS JOIN LATERAL ( \
               SELECT job_id, root_job_id, order_key, output_sha256, input_digest \
               FROM public.math_job_results \
               WHERE env=$1 AND chain_key=q.ckey AND root_job_id=q.root_id \
                 AND NOT (job_id = ANY($5::uuid[])) \
               ORDER BY order_key DESC, job_id \
               LIMIT q.lim \
             ) r",
            &[&env, &q_roots, &q_keys, &q_lims, &unfinished_vec],
        )
        .map_err(|e| map_read_err(Read::Results, e))?;
    insert_stored_results(&mut rows.results, &newest_rows)?;
    hook(PassStage::AfterNewest);

    // T0 step 3d: bound result rows (unfinished jobs' previous/upstream/pca_start).
    let missing_bound: Vec<Uuid> = bound_result_ids
        .iter()
        .copied()
        .filter(|id| !rows.results.contains_key(id))
        .collect();
    if !missing_bound.is_empty() {
        if past_deadline(deadline) {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Results, Failure::TimeLimit)));
        }
        let br = tx
            .query(
                "SELECT job_id, root_job_id, order_key, output_sha256, input_digest \
                 FROM public.math_job_results \
                 WHERE env=$1 AND job_id = ANY($2::uuid[]) \
                   AND NOT (job_id = ANY($3::uuid[]))",
                &[&env, &missing_bound, &unfinished_vec],
            )
            .map_err(|e| map_read_err(Read::Results, e))?;
        insert_stored_results(&mut rows.results, &br)?;
    }

    // T0 step 3e: complete Rule 6 downstream skip-count ranges in ONE batched
    // LATERAL query, derived directly from the planner's parent map one active
    // edge at a time (including active k-means -> active repness under an ended
    // PCA root!).
    let mut parent_by_key = BTreeMap::<(MathKind, ChainKey), Uuid>::new();
    for (&root, c) in &rows.chains {
        let Some(next) = (match c.kind {
            MathKind::Pca => Some(MathKind::Kmeans),
            MathKind::Kmeans => Some(MathKind::Repness),
            MathKind::Repness | MathKind::RoutingWeights | MathKind::VoteFactors => None,
        }) else {
            continue;
        };
        parent_by_key.insert((next, due::chain_key(zid, label, next, Some(root))), root);
    }
    let mut range_roots = Vec::<Uuid>::new();
    let mut range_keys = Vec::<String>::new();
    let mut range_floors = Vec::<i64>::new();
    for c in rows.chains.values() {
        if c.state != ChainState::Active {
            continue;
        }
        let Some(&up_root) = parent_by_key.get(&(c.kind, c.key.clone())) else {
            continue;
        };
        let up = &rows.chains[&up_root];
        if up.state != ChainState::Active {
            continue;
        }
        let floor = c
            .tail
            .newest
            .and_then(|id| rows.results.get(&id))
            .map_or(c.root_order, |r| r.order);
        range_roots.push(up_root);
        range_keys.push(up.key.as_str().to_owned());
        range_floors.push(floor);
    }
    if !range_roots.is_empty() {
        if past_deadline(deadline) {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Results, Failure::TimeLimit)));
        }
        let r_rows = tx
            .query(
                "SELECT r.job_id, r.root_job_id, r.order_key, r.output_sha256, r.input_digest \
                 FROM unnest($2::uuid[], $3::text[], $4::bigint[]) AS q(up_root, up_key, floor_ord) \
                 CROSS JOIN LATERAL ( \
                   SELECT job_id, root_job_id, order_key, output_sha256, input_digest \
                   FROM public.math_job_results \
                   WHERE env=$1 AND chain_key=q.up_key AND root_job_id=q.up_root \
                     AND order_key > q.floor_ord \
                     AND NOT (job_id = ANY($5::uuid[])) \
                 ) r",
                &[&env, &range_roots, &range_keys, &range_floors, &unfinished_vec],
            )
            .map_err(|e| map_read_err(Read::Results, e))?;
        insert_stored_results(&mut rows.results, &r_rows)?;
    }

    // T0 step 3f: run records for active k-means newest results AND unfinished
    // k-means & representativeness bound upstreams, plus folded_in PCA results.
    let mut record_digests = BTreeSet::<String>::new();
    for c in rows.chains.values() {
        if c.kind == MathKind::Kmeans
            && c.state == ChainState::Active
            && let Some(newest) = c.tail.newest
            && let Some(res) = rows.results.get(&newest)
            && let Some(d) = &res.input_digest
        {
            record_digests.insert(d.clone());
        }
        if matches!(c.kind, MathKind::Kmeans | MathKind::Repness)
            && unfinished_set.contains(&c.tail.job)
        {
            for f in &rows.frames {
                if f.chain_key == c.key.as_str()
                    && f.source_id == c.tail.source
                    && let Some(man) = rows.manifests.get(&f.manifest_sha256)
                    && let Some(up) = &man.upstream
                    && let Some(res) = rows.results.get(&up.job)
                    && let Some(d) = &res.input_digest
                {
                    record_digests.insert(d.clone());
                }
            }
        }
    }
    let mut folded_ids = BTreeSet::<Uuid>::new();
    if !record_digests.is_empty() {
        let dvec: Vec<String> = record_digests.iter().cloned().collect();
        if past_deadline(deadline) {
            return Err(ReadAbort::NoPlan(NoPlan(
                Read::RunRecords,
                Failure::TimeLimit,
            )));
        }
        let rec_rows = tx
            .query(
                "SELECT digest, body FROM public.math_job_inputs \
                 WHERE env=$1 AND zid=$2 AND digest = ANY($3::text[]) \
                   AND octet_length(body) <= $4",
                &[&env, &zid, &dvec, &MAX_MANIFEST_BYTES],
            )
            .map_err(|e| map_read_err(Read::RunRecords, e))?;
        for r in rec_rows {
            let d: String = r
                .try_get(0)
                .map_err(|e| map_read_err(Read::RunRecords, e))?;
            let body: Vec<u8> = r
                .try_get(1)
                .map_err(|e| map_read_err(Read::RunRecords, e))?;
            let pr = PlanRunRecord::math(&body).map_err(ReadAbort::NoPlan)?;
            if let Some(fi) = &pr.folded_in {
                folded_ids.insert(fi.job);
            }
            rows.records.insert(d, pr);
        }
    }
    let missing_folded: Vec<Uuid> = folded_ids
        .iter()
        .copied()
        .filter(|id| !rows.results.contains_key(id))
        .collect();
    if !missing_folded.is_empty() {
        if past_deadline(deadline) {
            return Err(ReadAbort::NoPlan(NoPlan(Read::Results, Failure::TimeLimit)));
        }
        let fr = tx
            .query(
                "SELECT job_id, root_job_id, order_key, output_sha256, input_digest \
                 FROM public.math_job_results \
                 WHERE env=$1 AND job_id = ANY($2::uuid[]) \
                   AND NOT (job_id = ANY($3::uuid[]))",
                &[&env, &missing_folded, &unfinished_vec],
            )
            .map_err(|e| map_read_err(Read::Results, e))?;
        insert_stored_results(&mut rows.results, &fr)?;
    }

    Ok(Some((rows, unfinished_vec)))
}

fn insert_stored_results(
    dst: &mut BTreeMap<Uuid, StoredResult>,
    src: &[postgres::Row],
) -> std::result::Result<(), ReadAbort> {
    for r in src {
        let job_id: Uuid = r.try_get(0).map_err(|e| map_read_err(Read::Results, e))?;
        dst.insert(
            job_id,
            StoredResult {
                root: r.try_get(1).map_err(|e| map_read_err(Read::Results, e))?,
                order: r.try_get(2).map_err(|e| map_read_err(Read::Results, e))?,
                output_digest: r.try_get(3).map_err(|e| map_read_err(Read::Results, e))?,
                input_digest: r.try_get(4).map_err(|e| map_read_err(Read::Results, e))?,
            },
        );
    }
    Ok(())
}

type CandidateBundle = (
    BTreeMap<Uuid, Candidates>,
    BTreeMap<Uuid, String>,
    usize,
    bool,
);

#[allow(clippy::too_many_arguments)]
fn read_candidates(
    tx: &mut Transaction<'_>,
    env: &str,
    rows: &Rows,
    unfinished_vec: &[Uuid],
    protected_results: &BTreeSet<Uuid>,
    refused_jobs: &BTreeSet<Uuid>,
    policy: PassPolicy,
    deadline: Instant,
    hook: &mut dyn FnMut(PassStage),
) -> std::result::Result<CandidateBundle, ReadAbort> {
    let mut excluded: Vec<Uuid> = protected_results.iter().copied().collect();
    excluded.extend(unfinished_vec.iter().copied());
    excluded.extend(refused_jobs.iter().copied());
    excluded.sort_unstable();
    excluded.dedup();

    let mut cand_job_ids = BTreeSet::<Uuid>::new();
    let mut sha_by_job = BTreeMap::<Uuid, String>::new();
    type RawCand = (Uuid, Option<Uuid>, i64, bool);
    let mut raw_oldest = BTreeMap::<Uuid, Vec<RawCand>>::new();
    let mut raw_tail = BTreeMap::<Uuid, Vec<RawCand>>::new();

    // Order chains oldest first (created, root) so neglected chains drain first.
    let mut ordered_roots: Vec<(&Uuid, &PlanChain)> = rows.chains.iter().collect();
    ordered_roots.sort_by_key(|(root, c)| (c.created, **root));

    let mut remaining_rows = policy.max_candidate_rows;
    let mut cut_chains = 0usize;
    let mut cap_hit = false;

    for (&root, c) in ordered_roots {
        if remaining_rows == 0 {
            cap_hit = true;
            cut_chains += 1;
            continue;
        }
        if past_deadline(deadline) {
            cut_chains += 1;
            continue;
        }
        let per_chain_lim = policy.max_jobs.min(remaining_rows) as i64;
        let mut sp = tx
            .savepoint("cand_page")
            .map_err(|e| ReadAbort::Db(e.into()))?;
        hook(PassStage::BeforeCandidateSelect);
        if past_deadline(deadline) {
            sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
            cut_chains += 1;
            continue;
        }
        let old_res = sp.query(
            "SELECT r.job_id, a.previous_job_id, r.order_key, r.output_sha256 \
             FROM public.math_job_results r \
             JOIN public.math_job_admissions a \
               ON a.env = r.env AND a.job_id = r.job_id \
             WHERE r.env=$1 AND r.chain_key=$2 AND r.root_job_id=$3 \
               AND NOT (r.job_id = ANY($4::uuid[])) \
             ORDER BY r.order_key, r.job_id LIMIT $5",
            &[&env, &c.key.as_str(), &root, &excluded, &per_chain_lim],
        );
        let old_rows = match old_res {
            Ok(v) => v,
            Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
                sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
                return Err(ReadAbort::Db(e.into()));
            }
            Err(_) => {
                sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
                cut_chains += 1;
                continue;
            }
        };
        let mut old_vec = Vec::with_capacity(old_rows.len());
        let mut chain_shas = Vec::<(Uuid, String)>::new();
        for r in old_rows {
            let jid: Uuid = r.try_get(0).map_err(|e| ReadAbort::Db(e.into()))?;
            let prev: Option<Uuid> = r.try_get(1).map_err(|e| ReadAbort::Db(e.into()))?;
            let ord: i64 = r.try_get(2).map_err(|e| ReadAbort::Db(e.into()))?;
            let sha: String = r.try_get(3).map_err(|e| ReadAbort::Db(e.into()))?;
            chain_shas.push((jid, sha));
            old_vec.push((jid, prev, ord, true));
        }

        let mut tw_vec = Vec::new();
        if c.state != ChainState::Active && !unfinished_vec.contains(&c.tail.job) {
            let tail_budget = remaining_rows.saturating_sub(old_vec.len());
            if tail_budget > 0 && !past_deadline(deadline) {
                // Depth bound counts admission steps from the tail (including
                // kept/refused rows); the planner stops walking an ended chain
                // at any kept job anyway, so a deeper suffix resumes on the
                // next pass once the tail moves.
                let tail_lim = policy.max_jobs.min(tail_budget) as i32;
                let tw_res = sp.query(
                    "WITH RECURSIVE walk(job_id, previous_job_id, source_id, depth) AS ( \
                       SELECT a.job_id, a.previous_job_id, a.source_id, 1 \
                       FROM public.math_job_admissions a \
                       WHERE a.env=$1 AND a.job_id=$2 \
                       UNION ALL \
                       SELECT p.job_id, p.previous_job_id, p.source_id, w.depth + 1 \
                       FROM walk w \
                       JOIN public.math_job_admissions p \
                         ON p.env=$1 AND p.job_id=w.previous_job_id \
                       WHERE w.depth < $3 \
                     ) \
                     SELECT w.job_id, w.previous_job_id, w.source_id, \
                            r.order_key, r.output_sha256 \
                     FROM walk w \
                     LEFT JOIN public.math_job_results r \
                       ON r.env=$1 AND r.job_id=w.job_id \
                     ORDER BY w.depth",
                    &[&env, &c.tail.job, &tail_lim],
                );
                let tail_walk = match tw_res {
                    Ok(v) => v,
                    Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
                        sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
                        return Err(ReadAbort::Db(e.into()));
                    }
                    Err(_) => {
                        sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
                        cut_chains += 1;
                        continue;
                    }
                };
                for r in tail_walk {
                    let jid: Uuid = r.try_get(0).map_err(|e| ReadAbort::Db(e.into()))?;
                    let prev: Option<Uuid> = r.try_get(1).map_err(|e| ReadAbort::Db(e.into()))?;
                    let src: String = r.try_get(2).map_err(|e| ReadAbort::Db(e.into()))?;
                    let ord: Option<i64> = r.try_get(3).map_err(|e| ReadAbort::Db(e.into()))?;
                    let sha: Option<String> = r.try_get(4).map_err(|e| ReadAbort::Db(e.into()))?;
                    let order = match ord {
                        Some(o) => o,
                        None => match due::tick_of(&src) {
                            Some(o) => o,
                            None => {
                                sp.rollback().map_err(|re| ReadAbort::Db(re.into()))?;
                                return Err(ReadAbort::NoPlan(NoPlan(
                                    Read::Tails,
                                    Failure::Unreadable,
                                )));
                            }
                        },
                    };
                    let has_res = sha.is_some();
                    if let Some(s) = sha {
                        chain_shas.push((jid, s));
                    }
                    tw_vec.push((jid, prev, order, has_res));
                }
            }
        }
        sp.commit().map_err(|e| ReadAbort::Db(e.into()))?;

        remaining_rows = remaining_rows.saturating_sub(old_vec.len() + tw_vec.len());
        for (jid, sha) in chain_shas {
            sha_by_job.insert(jid, sha);
        }
        for (jid, _, _, _) in &old_vec {
            cand_job_ids.insert(*jid);
        }
        for (jid, _, _, _) in &tw_vec {
            cand_job_ids.insert(*jid);
        }
        raw_oldest.insert(root, old_vec);
        if !tw_vec.is_empty() {
            raw_tail.insert(root, tw_vec);
        }
    }

    let mut q_states = BTreeMap::<Uuid, String>::new();
    if !cand_job_ids.is_empty() {
        let ids: Vec<Uuid> = cand_job_ids.iter().copied().collect();
        hook(PassStage::BeforeCandidateStateSelect);
        if past_deadline(deadline) {
            cut_chains = cut_chains.max(1);
        } else {
            let qrows = tx
                .query(
                    "SELECT job_id, state FROM public.polis_queue_jobs \
                     WHERE env=$1 AND job_id = ANY($2::uuid[]) \
                       AND NOT (job_id = ANY($3::uuid[]))",
                    &[&env, &ids, &unfinished_vec],
                )
                .map_err(|e| map_read_err(Read::Tails, e))?;
            for r in qrows {
                q_states.insert(
                    r.try_get(0).map_err(|e| ReadAbort::Db(e.into()))?,
                    r.try_get(1).map_err(|e| ReadAbort::Db(e.into()))?,
                );
            }
        }
    }

    let mut pages = BTreeMap::<Uuid, Candidates>::new();
    for &root in rows.chains.keys() {
        let mut page = Candidates::default();
        if let Some(v) = raw_oldest.remove(&root) {
            for (job, previous, order, has_result) in v {
                if let Some(state) = q_states.get(&job) {
                    page.oldest.push(Candidate {
                        job,
                        previous,
                        order,
                        state: state.clone(),
                        has_result,
                    });
                }
            }
        }
        if let Some(v) = raw_tail.remove(&root) {
            for (job, previous, order, has_result) in v {
                if let Some(state) = q_states.get(&job) {
                    page.from_tail.push(Candidate {
                        job,
                        previous,
                        order,
                        state: state.clone(),
                        has_result,
                    });
                }
            }
        }
        pages.insert(root, page);
    }

    Ok((pages, sha_by_job, cut_chains, cap_hit))
}

fn run_input_sweep(
    tx: &mut Transaction<'_>,
    env: &str,
    zid: i32,
    refused_digests: &mut BTreeSet<String>,
    deadline: Instant,
    hook: &mut dyn FnMut(PassStage),
) -> Result<SweepOutcome> {
    if past_deadline(deadline) {
        return Ok(SweepOutcome::SkippedBudget);
    }
    tx.batch_execute("SET LOCAL statement_timeout='250ms'")?;
    if past_deadline(deadline) {
        return Ok(SweepOutcome::SkippedBudget);
    }
    let mut sp = tx.savepoint("sweep")?;
    hook(PassStage::BeforeSweepQuery);
    if past_deadline(deadline) {
        sp.rollback()?;
        return Ok(SweepOutcome::SkippedBudget);
    }

    // M1: ALL chains of (env, zid) across all kinds (math AND routing).
    let c_rows = match sp.query(
        "SELECT root_job_id, chain_key FROM public.math_job_chains WHERE env=$1 AND zid=$2",
        &[&env, &zid],
    ) {
        Ok(r) => r,
        Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
            sp.rollback()?;
            return Err(e.into());
        }
        Err(_) => {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("m1_failed"));
        }
    };
    let mut key_by_root = BTreeMap::<Uuid, String>::new();
    let mut roots = Vec::<Uuid>::with_capacity(c_rows.len());
    for r in c_rows {
        let root: Uuid = r.try_get(0)?;
        roots.push(root);
        key_by_root.insert(root, r.try_get(1)?);
    }

    if past_deadline(deadline) {
        sp.rollback()?;
        return Ok(SweepOutcome::SkippedBudget);
    }
    // M2: remaining admissions up to SWEEP_ADMISSION_BOUND + 1.
    let a_rows = if roots.is_empty() {
        Vec::new()
    } else {
        match sp.query(
            "SELECT root_job_id, job_id, source_id FROM public.math_job_admissions \
             WHERE env=$1 AND root_job_id = ANY($2::uuid[]) LIMIT $3",
            &[&env, &roots, &((SWEEP_ADMISSION_BOUND + 1) as i64)],
        ) {
            Ok(r) => r,
            Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
                sp.rollback()?;
                return Err(e.into());
            }
            Err(_) => {
                sp.rollback()?;
                return Ok(SweepOutcome::Aborted("m2_failed"));
            }
        }
    };
    if a_rows.len() > SWEEP_ADMISSION_BOUND {
        sp.rollback()?;
        return Ok(SweepOutcome::SkippedOverBound {
            admissions: a_rows.len(),
        });
    }

    // Collect surviving admissions' (chain_key, source_id) pairs and fetch
    // their matching frames via one O(N) jsonb hash join (only when <= 200!).
    let mut marked = BTreeSet::<String>::new();
    let mut wanted_ts = Vec::<(String, String)>::with_capacity(a_rows.len());
    for r in &a_rows {
        let root: Uuid = r.try_get(0)?;
        let source_id: String = r.try_get(2)?;
        extract_hex64_tokens(&source_id, &mut marked);
        let Some(ckey) = key_by_root.get(&root) else {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("missing_chain"));
        };
        wanted_ts.push((ckey.clone(), source_id));
    }

    let frames = match fetch_frames_matching(&mut sp, env, zid, &wanted_ts, deadline, hook) {
        Ok(f) => f,
        Err(ReadAbort::Db(e)) => {
            sp.rollback()?;
            return Err(e);
        }
        Err(ReadAbort::NoPlan(NoPlan(_, Failure::TimeLimit))) => {
            sp.rollback()?;
            return Ok(SweepOutcome::SkippedBudget);
        }
        Err(ReadAbort::NoPlan(_)) => {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("m3_unreadable"));
        }
    };

    // Index matched frames by (chain_key, source_id) in O(N) and require every
    // surviving admission to match at least one frame.
    let mut frames_by_pair: BTreeMap<(&str, &str), Vec<&(String, AdmissionFrame)>> =
        BTreeMap::new();
    for pair in &frames {
        frames_by_pair
            .entry((pair.1.chain_key.as_str(), pair.1.source_id.as_str()))
            .or_default()
            .push(pair);
    }
    let mut manifest_digests = BTreeSet::<String>::new();
    for (ckey, source_id) in &wanted_ts {
        let Some(matched) = frames_by_pair.get(&(ckey.as_str(), source_id.as_str())) else {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("missing_frame"));
        };
        for (digest, frame) in matched {
            marked.insert(digest.clone());
            marked.insert(frame.manifest_sha256.clone());
            manifest_digests.insert(frame.manifest_sha256.clone());
            extract_hex64_tokens(&frame.source_id, &mut marked);
        }
    }

    // M4: fetch surviving manifests by PK and mark all 64-hex tokens.
    // Missing, over-1MiB, or non-JSON manifests fail the sweep closed.
    if !manifest_digests.is_empty() {
        let mvec: Vec<String> = manifest_digests.iter().cloned().collect();
        if past_deadline(deadline) {
            sp.rollback()?;
            return Ok(SweepOutcome::SkippedBudget);
        }
        let m_rows = match sp.query(
            "SELECT digest, body FROM public.math_job_inputs \
             WHERE env=$1 AND zid=$2 AND digest = ANY($3::text[]) \
               AND octet_length(body) <= $4",
            &[&env, &zid, &mvec, &MAX_MANIFEST_BYTES],
        ) {
            Ok(r) => r,
            Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
                sp.rollback()?;
                return Err(e.into());
            }
            Err(_) => {
                sp.rollback()?;
                return Ok(SweepOutcome::Aborted("m4_failed"));
            }
        };
        if m_rows.len() != manifest_digests.len() {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("missing_or_oversized_manifest"));
        }
        for r in m_rows {
            let body: Vec<u8> = r.try_get(1)?;
            let Ok(text) = std::str::from_utf8(&body) else {
                sp.rollback()?;
                return Ok(SweepOutcome::Aborted("non_utf8_manifest"));
            };
            let Ok(val) = serde_json::from_str::<Value>(text) else {
                sp.rollback()?;
                return Ok(SweepOutcome::Aborted("malformed_manifest"));
            };
            if let Err(why) = validate_sweep_manifest(&body, &val) {
                sp.rollback()?;
                return Ok(SweepOutcome::Aborted(why));
            }
            extract_hex64_tokens(text, &mut marked);
        }
    }

    let marked_vec: Vec<String> = marked.into_iter().collect();
    let refused_vec: Vec<String> = refused_digests.iter().cloned().collect();
    hook(PassStage::BeforeSweepCandidatesSelect);
    if past_deadline(deadline) {
        sp.rollback()?;
        return Ok(SweepOutcome::SkippedBudget);
    }
    let cands = match sp.query(
        "SELECT i.digest, pg_column_size(i.body)::bigint \
         FROM public.math_job_inputs i \
         WHERE i.env=$1 AND i.zid=$2 \
           AND NOT (i.digest = ANY($3::text[])) \
           AND NOT (i.digest = ANY($4::text[])) \
           AND NOT EXISTS ( \
             SELECT 1 FROM public.math_job_results r \
             WHERE r.env=i.env AND r.zid=i.zid AND r.input_digest=i.digest \
           ) \
           AND substring(i.body FROM 1 FOR $5) <> $6::bytea \
           AND substring(i.body FROM 1 FOR $7) <> $8::bytea \
         ORDER BY i.digest LIMIT $9",
        &[
            &env,
            &zid,
            &marked_vec,
            &refused_vec,
            &(TOPIC_REPORT_PREFIX.len() as i32),
            &TOPIC_REPORT_PREFIX,
            &(BLOCS_ATOM_PREFIX.len() as i32),
            &BLOCS_ATOM_PREFIX,
            &(SWEEP_ROW_LIMIT as i64),
        ],
    ) {
        Ok(r) => r,
        Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
            sp.rollback()?;
            return Err(e.into());
        }
        Err(_) => {
            sp.rollback()?;
            return Ok(SweepOutcome::Aborted("candidates_failed"));
        }
    };
    if cands.is_empty() {
        sp.commit()?;
        return Ok(SweepOutcome::NoOrphans);
    }

    let total_cands = cands.len();
    let mut deleted = 0usize;
    let mut bytes_acc = 0usize;
    let mut stopped_early = false;

    for r in cands {
        if past_deadline(deadline) {
            stopped_early = true;
            break;
        }
        let digest: String = r.try_get(0)?;
        let sz: i64 = r.try_get(1)?;
        let sz = sz.max(0) as usize;
        if bytes_acc > 0 && bytes_acc.saturating_add(sz) > SWEEP_BYTE_LIMIT {
            stopped_early = true;
            break;
        }
        let mut isp = sp.savepoint("one_input")?;
        if past_deadline(deadline) {
            isp.rollback()?;
            stopped_early = true;
            break;
        }
        let res = isp.execute(
            "DELETE FROM public.math_job_inputs i \
             WHERE i.env=$1 AND i.zid=$2 AND i.digest=$3 \
               AND NOT EXISTS ( \
                 SELECT 1 FROM public.math_job_results r \
                 WHERE r.env=i.env AND r.zid=i.zid AND r.input_digest=i.digest \
               )",
            &[&env, &zid, &digest],
        );
        match res {
            Ok(1) => {
                isp.commit()?;
                deleted += 1;
                bytes_acc = bytes_acc.saturating_add(sz);
            }
            Ok(_) => {
                // Zero-row delete (vanished or concurrently referenced): stop
                // immediately and commit only the accepted prefix.
                isp.rollback()?;
                sp.commit()?;
                return Ok(SweepOutcome::StoppedOnRefusal {
                    deleted,
                    bytes: bytes_acc,
                    digest,
                });
            }
            Err(e) if e.as_db_error().map(|d| d.code().code()) == Some("40P01") => {
                isp.rollback()?;
                sp.rollback()?;
                return Err(e.into());
            }
            Err(e) if is_timeout_error(&e) => {
                isp.rollback()?;
                stopped_early = true;
                break;
            }
            Err(_) => {
                // Immutable atom trigger or concurrent FK reference: undo this
                // input, remember it, commit only the accepted prefix, and stop
                // immediately at the first refusal.
                isp.rollback()?;
                refused_digests.insert(digest.clone());
                sp.commit()?;
                return Ok(SweepOutcome::StoppedOnRefusal {
                    deleted,
                    bytes: bytes_acc,
                    digest,
                });
            }
        }
    }

    sp.commit()?;
    let more = stopped_early || total_cands >= SWEEP_ROW_LIMIT;
    Ok(SweepOutcome::Swept {
        deleted,
        bytes: bytes_acc,
        more,
    })
}

#[test]
fn routing_manifest_checks_key_presence_but_does_not_validate_nested_bodies() {
    let mut manifest = serde_json::json!({
        "schema": ROUTING_ADMISSION_SCHEMA, "kind": "routing_weights",
        "zid": 1, "math_env": "test", "chain_key": "routing",
        "capture": null, "refused": null
    });
    let check = |value: &Value| validate_sweep_manifest(value.to_string().as_bytes(), value);
    // Neither pair is emitted by routing. These are the limits of the sweep's check.
    assert_eq!(check(&manifest), Ok(()));
    manifest["capture"] = serde_json::json!({"sha256": false});
    manifest["refused"] = serde_json::json!("invalid");
    assert_eq!(check(&manifest), Ok(()));
    for key in ["capture", "refused"] {
        let mut missing = manifest.clone();
        assert!(
            missing
                .as_object_mut()
                .and_then(|obj| obj.remove(key))
                .is_some()
        );
        assert_eq!(check(&missing), Err("malformed_manifest"));
    }
}
