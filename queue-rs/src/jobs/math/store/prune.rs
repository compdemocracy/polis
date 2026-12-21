//! Coordinated per-job locking and bounded deadlock recovery for math job
//! finish, cancel, attempt-ending, and deletion.
//!
//! Migration 000051's `math_job_delete` locks a finished job in bottom-up
//! order (`polis_queue_jobs -> math_job_chains -> polis_queue_runs ->
//! polis_queue_heads -> math_job_admissions -> polis_queue_attempts`), while
//! `pq_finalize`, `pq_cancel`, and `pq_end_attempt` lock top-down
//! (`conversations -> [polis_queue_heads] -> polis_queue_runs ->
//! polis_queue_jobs`) and `store::finish` takes foreign-key share locks on
//! `math_job_admissions` and `polis_queue_attempts` before finalizing.
//!
//! Without changing any schema, SQL function, or grant, every Rust caller
//! acquires one transaction-scoped advisory lock per `(env, job_id)` before
//! any table row lock, checks live state via non-locking `pq_job_status`
//! before conflicting writes, and rolls back with bounded fresh-transaction
//! retries if an uncoordinated caller ever triggers PostgreSQL `40P01`.
//! Advisory locks live in their own namespace and touch no participation
//! table or lock.
use super::{BOUNDS, Lease};
use anyhow::{Result, anyhow, bail};
use postgres::{Client, GenericClient, IsolationLevel, Transaction};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// Maximum attempts for a transaction retried after PostgreSQL deadlock
/// detection (`40P01`) against an uncoordinated caller.
pub const DEADLOCK_RETRIES: usize = 5;

const TERMINAL_STATES: [&str; 3] = ["succeeded", "dead", "cancelled"];

/// Acquires the transaction-scoped advisory lock for one math job
/// `(env, job_id)` as its own statement before any table row lock.
///
/// Uses built-in `pg_catalog.pg_advisory_xact_lock` and `hashtextextended`
/// (callable by the least-privilege worker login without extra grants) and
/// touches no participation table.
pub fn lock_job(tx: &mut Transaction<'_>, env: &str, job: Uuid) -> Result<()> {
    let id = job.to_string();
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended(\
         jsonb_build_array('polis-math:job', $1::text, $2::text)::text, 0))",
        &[&env, &id],
    )?;
    Ok(())
}

/// Acquires the per-job advisory locks for a batch of jobs in canonical
/// sorted `Uuid` order (deduplicated) before any table row lock is taken.
///
/// Locking the whole batch up front prevents AB-BA cycles between concurrent
/// batches and guarantees no transaction requests a job lock while already
/// holding a chain row lock from an earlier `math_job_delete`.
pub fn lock_jobs(tx: &mut Transaction<'_>, env: &str, jobs: &[Uuid]) -> Result<()> {
    JobLocks::prepare(jobs.iter().copied()).acquire(tx, env)
}

/// Keep the lock order private so a caller can check its deadline after
/// formatting the batch without having to reproduce the ordering rule.
pub(in crate::jobs::math) struct JobLocks(Vec<String>);

impl JobLocks {
    pub(in crate::jobs::math) fn prepare(jobs: impl Iterator<Item = Uuid>) -> Self {
        let mut ordered: Vec<Uuid> = jobs.collect();
        ordered.sort_unstable();
        ordered.dedup();
        Self(ordered.into_iter().map(|u| u.to_string()).collect())
    }

    pub(in crate::jobs::math) fn acquire(&self, tx: &mut Transaction<'_>, env: &str) -> Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        tx.query(
            "SELECT pg_advisory_xact_lock(hashtextextended(           jsonb_build_array('polis-math:job', $1::text, s.id)::text, 0))          FROM (            SELECT u.id FROM unnest($2::text[]) WITH ORDINALITY AS u(id, ord)            ORDER BY u.ord          ) s",
            &[&env, &self.0],
        )?;
        Ok(())
    }
}

/// Whether `err` carries PostgreSQL SQLSTATE `40P01` (`deadlock_detected`).
pub fn is_deadlock(err: &anyhow::Error) -> bool {
    if let Some(pg) = err.downcast_ref::<postgres::Error>() {
        return pg.as_db_error().map(|d| d.code().code()) == Some("40P01");
    }
    if let Some(db) = err.downcast_ref::<crate::jobs::rpc::DbError>() {
        return db.sqlstate.as_deref() == Some("40P01");
    }
    false
}

/// Whether `err` is a foreign-key violation (`23503`) caused by a job's
/// admission, chain, or attempt having already been deleted by a concurrent
/// uncoordinated caller.
pub(crate) fn is_pruned_job_fk_violation(err: &postgres::Error) -> bool {
    let Some(db) = err.as_db_error() else {
        return false;
    };
    if db.code().code() != "23503" {
        return false;
    }
    matches!(
        db.constraint(),
        Some(
            "math_job_results_env_root_job_id_job_id_fkey"
                | "math_job_results_env_root_job_id_zid_chain_key_fkey"
                | "polis_queue_logs_env_attempt_id_fkey"
        )
    )
}

/// Short bounded jittered backoff between fresh-transaction retries after a
/// `40P01` rollback.
pub(crate) fn deadlock_backoff(attempt: usize) {
    let shift = attempt.saturating_sub(1).min(4);
    let base_ms = 15u64 << shift;
    let jitter_ms = u64::from(Uuid::new_v4().as_bytes()[0]) % 35;
    std::thread::sleep(Duration::from_millis(base_ms + jitter_ms));
}

/// Check live ownership and bind the lease to the run and both input digests
/// before `store::finish` writes anything. The config digest selects the frame
/// that supplies the admitted order.
pub fn lease_currently_owned(c: &mut impl GenericClient, lease: &Lease) -> Result<bool> {
    let owner = lease.owner_id.to_string();
    let attempt = lease.attempt_id.to_string();
    let owned: bool = c
        .query_one(
            "SELECT COALESCE(\
               (s->>'job_id') IS NOT NULL \
               AND (s->>'state') = 'running' \
               AND (s->>'owner_id') = $3::text \
               AND (s->>'attempt_id') = $4::text \
               AND (s->>'lease_epoch') = $5::text \
               AND (s->>'run_id')::uuid = $6 \
               AND (s->'input'->>'config_sha256') = $7::text \
               AND (s->'input'->>'sha256') = $8::text \
               AND (s->>'locked_until')::timestamptz > clock_timestamp(), \
               false\
             ) FROM public.pq_job_status($1::text, $2::uuid) s",
            &[
                &lease.env,
                &lease.job_id,
                &owner,
                &attempt,
                &lease.lease_epoch,
                &lease.run_id,
                &lease.config_sha256,
                &lease.input_sha256,
            ],
        )?
        .try_get(0)?;
    Ok(owned)
}

/// Result of one `math_job_delete` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// The job, its admission, and its queue records were deleted (splicing
    /// the chain when removing a middle job).
    Deleted,
    /// The job was already absent.
    Missing,
    /// `math_job_delete` refused deletion with this exact code.
    Refused(String),
}

impl DeleteOutcome {
    fn from_sql(code: String) -> Self {
        match code.as_str() {
            "deleted" => Self::Deleted,
            "missing" => Self::Missing,
            _ => Self::Refused(code),
        }
    }
}

/// One deletion unit inside a pruning pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneUnit {
    pub job_id: Uuid,
    /// When `Some`, requires deleting exactly one `math_job_results` row
    /// matching this `output_sha256` inside the same savepoint before calling
    /// `math_job_delete`. If the result row is absent or mismatched, or if
    /// `math_job_delete` refuses or reports missing, the savepoint rolls back
    /// so no row is lost and batch execution stops immediately.
    pub delete_result_sha256: Option<String>,
}

impl PruneUnit {
    /// Deletes a finished result-less job without touching `math_job_results`.
    pub fn whole_job(job_id: Uuid) -> Self {
        Self {
            job_id,
            delete_result_sha256: None,
        }
    }

    /// Deletes a finished job together with its verified result row inside one
    /// savepoint.
    pub fn with_result(job_id: Uuid, output_sha256: impl Into<String>) -> Self {
        Self {
            job_id,
            delete_result_sha256: Some(output_sha256.into()),
        }
    }
}

/// Outcome of [`prune_with_replan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunePass {
    /// Total transaction attempts executed (`1` when uncontended).
    pub attempts: usize,
    /// Number of `40P01` deadlocks rolled back and replanned before committing.
    pub deadlocks: usize,
    /// Outcomes for the units executed by the committed attempt, in plan order.
    pub outcomes: Vec<(Uuid, DeleteOutcome)>,
}

/// Executes one [`PruneUnit`] inside an open transaction whose caller already
/// holds [`lock_job`] for `unit.job_id`.
///
/// Wraps the optional verified result deletion and `math_job_delete` in one
/// savepoint so any refusal restores the result row atomically.
pub fn delete_job_locked_in_transaction(
    tx: &mut Transaction<'_>,
    env: &str,
    unit: &PruneUnit,
) -> Result<DeleteOutcome> {
    let mut sp = tx.savepoint("math_job_delete")?;
    if let Some(sha) = &unit.delete_result_sha256 {
        let deleted = sp.execute(
            "DELETE FROM public.math_job_results WHERE env=$1 AND job_id=$2 AND output_sha256=$3",
            &[&env, &unit.job_id, &sha],
        )?;
        if deleted != 1 {
            sp.rollback()?;
            return Ok(DeleteOutcome::Refused("result_mismatch".to_owned()));
        }
    }
    let code: String = sp
        .query_one(
            "SELECT public.math_job_delete($1::text, $2::uuid)",
            &[&env, &unit.job_id],
        )?
        .try_get(0)?;
    let outcome = DeleteOutcome::from_sql(code);
    match &outcome {
        DeleteOutcome::Deleted => sp.commit()?,
        DeleteOutcome::Missing | DeleteOutcome::Refused(_) => sp.rollback()?,
    }
    Ok(outcome)
}

/// Deletes one finished, result-less math job through `math_job_delete` under
/// its per-job advisory lock, with bounded rollback and fresh retry on `40P01`.
pub fn delete_job(db: &mut Client, env: &str, job: Uuid) -> Result<DeleteOutcome> {
    let pass = prune_with_replan(db, env, DEADLOCK_RETRIES, |_tx| {
        Ok(vec![PruneUnit::whole_job(job)])
    })?;
    pass.outcomes
        .into_iter()
        .next()
        .map(|(_, outcome)| outcome)
        .ok_or_else(|| anyhow!("math_prune_empty_outcome"))
}

/// Runs a bounded prune pass with fresh replanning on every attempt.
///
/// Each attempt opens a fresh `READ COMMITTED` transaction with [`BOUNDS`],
/// calls `plan` to read committed state, acquires all per-job advisory locks in
/// canonical sorted order before any write, deletes each unit inside its own
/// savepoint, and commits. If an uncoordinated caller triggers `40P01`, the
/// entire transaction rolls back, backs off briefly with jitter, and retries up
/// to `max_attempts` with a fresh replan from committed Postgres state.
pub fn prune_with_replan<F>(
    db: &mut Client,
    env: &str,
    max_attempts: usize,
    mut plan: F,
) -> Result<PrunePass>
where
    F: FnMut(&mut Transaction<'_>) -> Result<Vec<PruneUnit>>,
{
    let limit = max_attempts.max(1);
    let mut deadlocks = 0usize;
    for attempt in 1..=limit {
        match prune_once(db, env, &mut plan) {
            Ok(outcomes) => {
                return Ok(PrunePass {
                    attempts: attempt,
                    deadlocks,
                    outcomes,
                });
            }
            Err(err) if is_deadlock(&err) => {
                deadlocks += 1;
                if attempt < limit {
                    deadlock_backoff(attempt);
                    continue;
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

fn prune_once<F>(db: &mut Client, env: &str, plan: &mut F) -> Result<Vec<(Uuid, DeleteOutcome)>>
where
    F: FnMut(&mut Transaction<'_>) -> Result<Vec<PruneUnit>>,
{
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    let units = plan(&mut tx)?;
    if units.is_empty() {
        tx.rollback()?;
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = units.iter().map(|u| u.job_id).collect();
    lock_jobs(&mut tx, env, &ids)?;
    let mut outcomes = Vec::with_capacity(units.len());
    for unit in &units {
        let outcome = delete_job_locked_in_transaction(&mut tx, env, unit)?;
        let stop = !matches!(outcome, DeleteOutcome::Deleted);
        outcomes.push((unit.job_id, outcome));
        if stop {
            break;
        }
    }
    tx.commit()?;
    Ok(outcomes)
}

/// Outcome of one management-versioned cancel attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    Terminal(String),
    Conflict,
}

/// Cancels one job at an expected management version under [`lock_job`],
/// checking `pq_job_status` first so an already-terminal or stale-version call
/// takes no queue row locks, with bounded fresh retry on `40P01`.
pub fn cancel_job_version(
    db: &mut Client,
    env: &str,
    job: Uuid,
    expected_mgmt_version: i64,
) -> Result<CancelOutcome> {
    for attempt in 1..=DEADLOCK_RETRIES {
        match cancel_job_version_once(db, env, job, expected_mgmt_version) {
            Ok(outcome) => return Ok(outcome),
            Err(err) if is_deadlock(&err) && attempt < DEADLOCK_RETRIES => {
                deadlock_backoff(attempt);
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

fn cancel_job_version_once(
    db: &mut Client,
    env: &str,
    job: Uuid,
    expected_mgmt_version: i64,
) -> Result<CancelOutcome> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    lock_job(&mut tx, env, job)?;
    let status: Value = tx
        .query_one(
            "SELECT public.pq_job_status($1::text, $2::uuid)",
            &[&env, &job],
        )?
        .try_get(0)?;
    let mgmt = status["mgmt_version"]
        .as_str()
        .and_then(|s| s.parse::<i64>().ok());
    if status["job_id"].is_null() || mgmt != Some(expected_mgmt_version) {
        tx.rollback()?;
        return Ok(CancelOutcome::Conflict);
    }
    let state = status["state"].as_str().unwrap_or_default();
    if TERMINAL_STATES.contains(&state) {
        tx.rollback()?;
        return Ok(CancelOutcome::Terminal(state.to_owned()));
    }
    let reply: Value = tx
        .query_one(
            "SELECT public.pq_cancel($1::text, $2::uuid, $3::bigint)",
            &[&env, &job, &expected_mgmt_version],
        )?
        .try_get(0)?;
    match reply["outcome"].as_str() {
        Some("cancelled") => {
            tx.commit()?;
            Ok(CancelOutcome::Cancelled)
        }
        Some("terminal") => {
            let s = reply["state"].as_str().unwrap_or(state).to_owned();
            tx.rollback()?;
            Ok(CancelOutcome::Terminal(s))
        }
        Some("conflict") => {
            tx.rollback()?;
            Ok(CancelOutcome::Conflict)
        }
        other => {
            tx.rollback()?;
            bail!("math_cancel_outcome {}", other.unwrap_or("none"))
        }
    }
}

/// Cancels one job by reading its live `mgmt_version` under [`lock_job`],
/// retrying version movement and bounded `40P01` deadlocks.
///
/// Returns `true` when this call cancelled the job, `false` when the job was
/// already missing or terminal.
pub fn cancel_job(db: &mut Client, env: &str, job: Uuid) -> Result<bool> {
    let mut conflicts = 0usize;
    let mut deadlocks = 0usize;
    loop {
        match cancel_job_once(db, env, job) {
            Ok(CancelOutcome::Cancelled) => return Ok(true),
            Ok(CancelOutcome::Terminal(_)) => return Ok(false),
            Ok(CancelOutcome::Conflict) => {
                conflicts += 1;
                if conflicts >= 4 {
                    bail!("math_cancel_contended {job}");
                }
            }
            Err(err) if is_deadlock(&err) => {
                deadlocks += 1;
                if deadlocks >= DEADLOCK_RETRIES {
                    return Err(err);
                }
                deadlock_backoff(deadlocks);
            }
            Err(err) => return Err(err),
        }
    }
}

fn cancel_job_once(db: &mut Client, env: &str, job: Uuid) -> Result<CancelOutcome> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    lock_job(&mut tx, env, job)?;
    let status: Value = tx
        .query_one(
            "SELECT public.pq_job_status($1::text, $2::uuid)",
            &[&env, &job],
        )?
        .try_get(0)?;
    if status["job_id"].is_null() {
        tx.rollback()?;
        return Ok(CancelOutcome::Terminal("missing".into()));
    }
    let state = status["state"].as_str().unwrap_or_default();
    if TERMINAL_STATES.contains(&state) {
        tx.rollback()?;
        return Ok(CancelOutcome::Terminal(state.to_owned()));
    }
    let mgmt: i64 = status["mgmt_version"]
        .as_str()
        .ok_or_else(|| anyhow!("math_cancel_mgmt_version"))?
        .parse()?;
    let reply: Value = tx
        .query_one(
            "SELECT public.pq_cancel($1::text, $2::uuid, $3::bigint)",
            &[&env, &job, &mgmt],
        )?
        .try_get(0)?;
    match reply["outcome"].as_str() {
        Some("cancelled") => {
            tx.commit()?;
            Ok(CancelOutcome::Cancelled)
        }
        Some("terminal") => {
            let s = reply["state"].as_str().unwrap_or(state).to_owned();
            tx.rollback()?;
            Ok(CancelOutcome::Terminal(s))
        }
        Some("conflict") => {
            tx.rollback()?;
            Ok(CancelOutcome::Conflict)
        }
        other => {
            tx.rollback()?;
            bail!("math_cancel_outcome {}", other.unwrap_or("none"))
        }
    }
}

/// Ends one claimed attempt through `pq_end_attempt` under [`lock_job`],
/// short-circuiting already-pruned (missing) jobs without taking queue row
/// locks, and retrying bounded `40P01` deadlocks in fresh transactions.
///
/// Any surviving job (including terminal states such as `dead` after reaping)
/// forwards to `pq_end_attempt` under [`lock_job`] so the released routine
/// validates attempt identity and records `process_exit_confirmed_at` before
/// fencing ownership.
pub fn end_attempt(
    db: &mut Client,
    lease: &Lease,
    action: &str,
    code: &str,
    process_exit_confirmed: bool,
) -> Result<Value> {
    for attempt in 1..=DEADLOCK_RETRIES {
        match end_attempt_once(db, lease, action, code, process_exit_confirmed) {
            Ok(reply) => return Ok(reply),
            Err(err) if is_deadlock(&err) && attempt < DEADLOCK_RETRIES => {
                deadlock_backoff(attempt);
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

/// Executes a single transaction attempt of [`end_attempt`] without internal
/// deadlock retries. Callers that own their own bounded retry loop (such as
/// `Worker::end_attempt_locked`) call this directly so retries do not multiply.
pub fn end_attempt_once(
    db: &mut Client,
    lease: &Lease,
    action: &str,
    code: &str,
    process_exit_confirmed: bool,
) -> Result<Value> {
    let epoch = lease.epoch()?;
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    lock_job(&mut tx, &lease.env, lease.job_id)?;
    let status: Value = tx
        .query_one(
            "SELECT public.pq_job_status($1::text, $2::uuid)",
            &[&lease.env, &lease.job_id],
        )?
        .try_get(0)?;
    if status["job_id"].is_null() {
        tx.rollback()?;
        return Ok(json!({
            "outcome": "fenced",
            "state": Value::Null,
        }));
    }
    let reply: Value = tx
        .query_one(
            "SELECT public.pq_end_attempt(\
             $1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,$6::text,$7::text,$8::boolean,NULL::timestamptz)",
            &[
                &lease.env,
                &lease.job_id,
                &lease.owner_id,
                &lease.attempt_id,
                &epoch,
                &action,
                &code,
                &process_exit_confirmed,
            ],
        )?
        .try_get(0)?;
    tx.commit()?;
    Ok(reply)
}
