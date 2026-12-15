//! The four tables of migration 000051 that the math worker writes, as typed
//! Rust: chain records (`math_job_chains`), admissions
//! (`math_job_admissions`), stored inputs (`math_job_inputs`) and results
//! (`math_job_results`); the admission of one job of a chain; the read of a
//! claimed job's context; and the finish, one transaction that writes the
//! result and calls the queue's finish.
//!
//! Postgres is the record. Nothing here keeps state anywhere else: what a
//! chain is, which job is its newest, what is running and what finished are
//! all read back from these tables and the queue's functions.
//!
//! Every transaction is short, on the math worker's own connection, with a
//! statement, lock and idle timeout. None is held across a step's
//! computation: the context is read and released before the step runs, and
//! the finish begins only after it returns. These tables are read by no
//! vote, comment or next-comment request.
use super::MathKind;
use super::observe::carried;
use crate::jobs::sha256_hex;
use anyhow::{Result, anyhow, bail, ensure};
use postgres::{Client, GenericClient, IsolationLevel, error::SqlState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

/// The queue stage and worker class of every math job (000051).
pub const STAGE: &str = "math_compute";
/// The actor scope every math admission is requested under.
pub const ACTOR: &str = "math";
/// The schema of the admission frame stored for each admitted job.
pub const ADMISSION_SCHEMA: &str = "polis-math.admission/1";
/// The output manifest the queue's finish reads (`pd_finalize`, 000051): a
/// math job has no writer run, so the first manifest schema; its outputs list
/// is empty because the output is the result row written in the same
/// transaction, which the manifest names under `math_result`.
pub const MANIFEST_SCHEMA: &str = "polis-jobs.output-manifest/1";

/// Bounds on every transaction of the math worker's connection.
pub const BOUNDS: &str = "SET LOCAL statement_timeout='30s'; SET LOCAL lock_timeout='5s'; \
     SET LOCAL idle_in_transaction_session_timeout='30s'; SET LOCAL TimeZone='UTC'";

/// Lock the routing job before its chain, as retention does. The executor
/// can call the heartbeat but cannot lock the jobs table directly. A null
/// owner cannot own any lease, so this takes the job lock without extending
/// a lease or changing the queue version. False means the job was pruned.
pub fn lock_routing_job(tx: &mut postgres::Transaction<'_>, env: &str, job: Uuid) -> Result<bool> {
    let row = tx.query_one(
        "SELECT (public.pq_heartbeat($1,$2,NULL::uuid,NULL::uuid,NULL::bigint)->>'job_id') IS NOT NULL",
        &[&env, &job],
    )?;
    Ok(row.try_get(0)?)
}

/// The same bounds for the whole session of the math worker's own
/// connection (the startup `options`), so a statement outside a transaction
/// is bounded too: ending a chain, recording a failure, the sweeps' reads.
/// No parallel query: one statement never takes more than one of the
/// database's CPUs (`pace`).
pub const SESSION_OPTIONS: &str = "-c statement_timeout=30s -c lock_timeout=5s \
     -c idle_in_transaction_session_timeout=30s -c TimeZone=UTC \
     -c max_parallel_workers_per_gather=0";

/// Checks that a connection carries `SESSION_OPTIONS` (a connection pooler
/// may drop startup options): the worker refuses a session without them.
pub fn check_session_bounds(db: &mut Client) -> Result<()> {
    let row = db.query_one(
        "SELECT current_setting('statement_timeout'),current_setting('lock_timeout'),\
         current_setting('idle_in_transaction_session_timeout')",
        &[],
    )?;
    let got: (String, String, String) = (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?);
    ensure!(
        got == ("30s".into(), "5s".into(), "30s".into()),
        "math_session_unbounded: the session's statement, lock and idle timeouts are {got:?}"
    );
    Ok(())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A chain's key: 64 lowercase hex, the SHA-256 the caller makes of the
/// chain's identity (conversation, served math label, kind and settings).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChainKey(String);

impl ChainKey {
    pub fn parse(hex: &str) -> Result<Self> {
        ensure!(hex.len() == 64 && is_lower_hex(hex), "math_chain_key");
        Ok(Self(hex.to_owned()))
    }

    /// The key of an identity given as exact bytes.
    pub fn of(identity: &[u8]) -> Self {
        Self(sha256_hex(identity))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a claimed job's stored context cannot be run: its admission frame or
/// manifest is missing, or they disagree with its admission row or chain.
/// No later attempt can read anything else, so the attempt ends for good
/// with this code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextRefused(pub &'static str);

impl std::fmt::Display for ContextRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ContextRefused {}

/// A source id names the input update a job was admitted for (1 to 256
/// characters, as 000051 checks).
fn check_source_id(source_id: &str) -> Result<()> {
    let n = source_id.chars().count();
    ensure!((1..=256).contains(&n), "math_source_id");
    Ok(())
}

/// A reason recorded on a chain (1 to 256 characters, as 000051 checks).
/// A longer one is cut at a character boundary, never refused.
fn reason_text(reason: &str) -> String {
    let cut: String = reason.chars().take(256).collect();
    if cut.is_empty() {
        "unspecified".into()
    } else {
        cut
    }
}

/// A code digest: 40 to 64 lowercase hex (`math_job_results.code_digest`).
pub fn check_code_digest(digest: &str) -> Result<()> {
    ensure!(
        (40..=64).contains(&digest.len()) && is_lower_hex(digest),
        "math_code_digest"
    );
    Ok(())
}

// ---------------------------------------------------------------- chains

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainState {
    Active,
    Stopped,
    Superseded,
}

impl ChainState {
    pub fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Stopped => "stopped",
            Self::Superseded => "superseded",
        }
    }

    fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "active" => Self::Active,
            "stopped" => Self::Stopped,
            "superseded" => Self::Superseded,
            _ => bail!("math_chain_state"),
        })
    }
}

/// How an active chain ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainEnd {
    /// A job of the chain failed for good.
    Stopped,
    /// A new chain of the same identity replaces it.
    Superseded,
}

/// One `math_job_chains` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    pub env: String,
    pub root_job_id: Uuid,
    pub zid: i32,
    pub kind: MathKind,
    pub chain_key: ChainKey,
    pub state: ChainState,
    pub state_reason: Option<String>,
    pub consecutive_failures: i32,
    pub last_failure_reason: Option<String>,
}

const CHAIN_COLUMNS: &str = "env,root_job_id,zid,kind,chain_key,state,state_reason,\
     consecutive_failures,last_failure_reason";

fn chain_of(row: &postgres::Row) -> Result<Chain> {
    let kind: String = row.try_get("kind")?;
    let state: String = row.try_get("state")?;
    Ok(Chain {
        env: row.try_get("env")?,
        root_job_id: row.try_get("root_job_id")?,
        zid: row.try_get("zid")?,
        kind: MathKind::parse(&kind).ok_or_else(|| anyhow!("math_unknown_kind"))?,
        chain_key: ChainKey::parse(&row.try_get::<_, String>("chain_key")?)?,
        state: ChainState::parse(&state)?,
        state_reason: row.try_get("state_reason")?,
        consecutive_failures: row.try_get("consecutive_failures")?,
        last_failure_reason: row.try_get("last_failure_reason")?,
    })
}

/// The active chain of (env, zid, kind, chain key), if there is one (000051
/// allows at most one).
pub fn active_chain(
    c: &mut impl GenericClient,
    env: &str,
    zid: i32,
    kind: MathKind,
    key: &ChainKey,
) -> Result<Option<Chain>> {
    let row = c.query_opt(
        &format!(
            "SELECT {CHAIN_COLUMNS} FROM public.math_job_chains \
             WHERE env=$1 AND zid=$2 AND kind=$3 AND chain_key=$4 AND state='active'"
        ),
        &[&env, &zid, &kind.name(), &key.as_str()],
    )?;
    row.as_ref().map(chain_of).transpose()
}

/// The chain whose root is `root`.
pub fn chain(c: &mut impl GenericClient, env: &str, root: Uuid) -> Result<Option<Chain>> {
    let row = c.query_opt(
        &format!(
            "SELECT {CHAIN_COLUMNS} FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2"
        ),
        &[&env, &root],
    )?;
    row.as_ref().map(chain_of).transpose()
}

fn insert_chain(
    c: &mut impl GenericClient,
    env: &str,
    root: Uuid,
    zid: i32,
    kind: MathKind,
    key: &ChainKey,
    refused: Option<&RefusedInput<'_>>,
) -> Result<()> {
    match refused {
        None => c.execute(
            "INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) \
             VALUES($1,$2,$3,$4,$5,'active')",
            &[&env, &root, &zid, &kind.name(), &key.as_str()],
        )?,
        Some(r) => {
            check_source_id(r.source_id)?;
            let reason = reason_text(r.reason);
            c.execute(
                "INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state,\
                 state_reason,refused_order_key,refused_source_id,refused_reason) \
                 VALUES($1,$2,$3,$4,$5,'stopped',$6,$7,$8,$9)",
                &[
                    &env,
                    &root,
                    &zid,
                    &kind.name(),
                    &key.as_str(),
                    &reason_text(&format!("input refused: {reason}")),
                    &r.order_key,
                    &r.source_id,
                    &reason,
                ],
            )?
        }
    };
    Ok(())
}

/// Ends an active chain with its reason. Returns false when the chain was not
/// active (already ended, or no such chain): an end is recorded once.
pub fn end_chain(
    c: &mut impl GenericClient,
    env: &str,
    root: Uuid,
    end: ChainEnd,
    reason: &str,
) -> Result<bool> {
    let state = match end {
        ChainEnd::Stopped => ChainState::Stopped,
        ChainEnd::Superseded => ChainState::Superseded,
    };
    let n = c.execute(
        "UPDATE public.math_job_chains SET state=$3,state_reason=$4,updated_at=clock_timestamp() \
         WHERE env=$1 AND root_job_id=$2 AND state='active'",
        &[&env, &root, &state.name(), &reason_text(reason)],
    )?;
    Ok(n == 1)
}

/// Records one failed attempt of a chain's job: the count of failures since
/// the chain's last success, and the newest reason. Nothing reads the count
/// to hold work back; it is a record.
pub fn record_failure(
    c: &mut impl GenericClient,
    env: &str,
    root: Uuid,
    reason: &str,
) -> Result<()> {
    c.execute(
        "UPDATE public.math_job_chains SET consecutive_failures=consecutive_failures+1,\
         last_failure_reason=$3,updated_at=clock_timestamp() WHERE env=$1 AND root_job_id=$2",
        &[&env, &root, &reason_text(reason)],
    )?;
    Ok(())
}

/// The jobs of a chain the queue has not finished and that are not running:
/// the ones a stopped or superseded chain cancels.
pub fn unstarted_jobs(c: &mut impl GenericClient, env: &str, root: Uuid) -> Result<Vec<Uuid>> {
    Ok(c
        .query(
            "SELECT a.job_id FROM public.math_job_admissions a JOIN public.polis_queue_jobs q \
             ON q.env=a.env AND q.job_id=a.job_id WHERE a.env=$1 AND a.root_job_id=$2 \
             AND q.state NOT IN ('succeeded','dead','cancelled','running') ORDER BY a.created_at,a.job_id",
            &[&env, &root],
        )?
        .iter()
        .map(|r| r.try_get(0))
        .collect::<Result<_, _>>()?)
}

/// Jobs of ended chains (stopped or superseded) that the queue has not
/// finished and that are not running, with their chain's root: what a chain's
/// end cancels. Read on every sweep, so a cancel that failed, or a process
/// that died after the chain's end committed and before its cancels, is
/// driven again from Postgres. At most 500 a sweep.
pub fn ended_chains_with_unstarted_jobs(
    c: &mut impl GenericClient,
    env: &str,
) -> Result<Vec<(Uuid, Uuid)>> {
    c.query(
        "SELECT c.root_job_id, a.job_id FROM public.math_job_chains c \
             JOIN public.math_job_admissions a ON a.env=c.env AND a.root_job_id=c.root_job_id \
             JOIN public.polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id \
             WHERE c.env=$1 AND c.state<>'active' \
             AND q.state NOT IN ('succeeded','dead','cancelled','running') \
             ORDER BY c.root_job_id, a.created_at, a.job_id LIMIT 500",
        &[&env],
    )?
    .iter()
    .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
    .collect::<Result<_>>()
}

/// Active chains with a dead job, and that job (the oldest dead one). Read
/// from the queue's state, so a chain is stopped even if the worker that saw
/// its job die stopped before it could record it.
pub fn active_chains_with_a_dead_job(
    c: &mut impl GenericClient,
    env: &str,
) -> Result<Vec<(Uuid, Uuid)>> {
    c.query(
        "SELECT DISTINCT ON (c.root_job_id) c.root_job_id, q.job_id \
             FROM public.math_job_chains c \
             JOIN public.math_job_admissions a ON a.env=c.env AND a.root_job_id=c.root_job_id \
             JOIN public.polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id \
             WHERE c.env=$1 AND c.state='active' AND q.state='dead' \
             ORDER BY c.root_job_id, q.updated_at, q.job_id",
        &[&env],
    )?
    .iter()
    .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
    .collect::<Result<_>>()
}

// ---------------------------------------------------------------- admissions

/// One `math_job_admissions` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    pub job_id: Uuid,
    pub zid: i32,
    pub root_job_id: Uuid,
    pub source_id: String,
    pub previous_job_id: Option<Uuid>,
}

fn admission_of(row: &postgres::Row) -> Result<Admission> {
    Ok(Admission {
        job_id: row.try_get("job_id")?,
        zid: row.try_get("zid")?,
        root_job_id: row.try_get("root_job_id")?,
        source_id: row.try_get("source_id")?,
        previous_job_id: row.try_get("previous_job_id")?,
    })
}

/// The admission of one job.
pub fn admission(c: &mut impl GenericClient, env: &str, job: Uuid) -> Result<Option<Admission>> {
    let row = c.query_opt(
        "SELECT job_id,zid,root_job_id,source_id,previous_job_id FROM public.math_job_admissions \
         WHERE env=$1 AND job_id=$2",
        &[&env, &job],
    )?;
    row.as_ref().map(admission_of).transpose()
}

/// The job a chain admitted for one source id, if any.
pub fn admission_for_source(
    c: &mut impl GenericClient,
    env: &str,
    root: Uuid,
    source_id: &str,
) -> Result<Option<Admission>> {
    let row = c.query_opt(
        "SELECT job_id,zid,root_job_id,source_id,previous_job_id FROM public.math_job_admissions \
         WHERE env=$1 AND root_job_id=$2 AND source_id=$3",
        &[&env, &root, &source_id],
    )?;
    row.as_ref().map(admission_of).transpose()
}

/// The newest job of a chain: the one no other job names as its previous.
pub fn chain_tail(c: &mut impl GenericClient, env: &str, root: Uuid) -> Result<Option<Uuid>> {
    let rows = c.query(
        "SELECT a.job_id FROM public.math_job_admissions a WHERE a.env=$1 AND a.root_job_id=$2 \
         AND NOT EXISTS(SELECT 1 FROM public.math_job_admissions b \
          WHERE b.env=a.env AND b.root_job_id=a.root_job_id AND b.previous_job_id=a.job_id) LIMIT 2",
        &[&env, &root],
    )?;
    ensure!(rows.len() <= 1, "math_chain_forked");
    rows.first().map(|r| Ok(r.try_get(0)?)).transpose()
}

/// Whether `job` is the newest job of the chain `root`: one of its jobs that
/// no job names as previous. Index lookups only.
pub fn is_tail(c: &mut impl GenericClient, env: &str, root: Uuid, job: Uuid) -> Result<bool> {
    Ok(c.query_one(
        "SELECT EXISTS(SELECT 1 FROM public.math_job_admissions a \
           WHERE a.env=$1 AND a.root_job_id=$2 AND a.job_id=$3) \
         AND NOT EXISTS(SELECT 1 FROM public.math_job_admissions b \
           WHERE b.env=$1 AND b.root_job_id=$2 AND b.previous_job_id=$3)",
        &[&env, &root, &job],
    )?
    .try_get(0)?)
}

/// What a caller asks to admit: one job of the chain (zid, kind, chain key),
/// for one source.
#[derive(Debug, Clone)]
pub struct AdmitRequest<'a> {
    pub zid: i32,
    pub kind: MathKind,
    pub chain_key: &'a ChainKey,
    /// Names the input update (for the math, the update's `math_tick`).
    pub source_id: &'a str,
    /// The source's position in its chain (for the math, `math_tick`).
    pub order_key: i64,
    /// The code image the job is admitted under (the run's image digest).
    pub code_digest: &'a str,
    /// The queue's priority lane, 0 to 2.
    pub priority: i16,
    /// The queue's attempt budget, 1 to 100.
    pub max_attempts: i32,
    /// The admission manifest: what the job is to read, as bytes the caller
    /// makes. Stored by content; its SHA-256 is the queue run's input digest,
    /// and the run hands exactly these bytes to the step.
    pub manifest: &'a [u8],
    /// The chain's newest job the manifest was built after (it names that
    /// job and its output), or none when the manifest starts a new chain.
    /// Admission refuses with `Admit::Stale` when the chain is not in that
    /// state any more, and the caller builds its manifest again.
    pub expected_previous: Option<Uuid>,
    /// Further inputs the manifest names by digest (a capture), stored by
    /// content in the admitting transaction, so they are kept exactly when
    /// the job is admitted.
    pub inputs: &'a [&'a [u8]],
    /// A refused input, recorded by admitting a new chain's root whose chain
    /// is stopped from the start with the refusal on its record: the claim
    /// never starts a stopped chain's job (the ended-chain sweep cancels
    /// it), and the refusal is a stored row any worker reads, so the same
    /// update is never read twice. Only for a new chain (`expected_previous`
    /// none); with a chain active the admission is stale.
    pub refused: Option<RefusedInput<'a>>,
}

/// An input update refused at admission: its order key, source id and the
/// refusal's name, as the chain record's `refused_*` columns hold them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedInput<'a> {
    pub order_key: i64,
    pub source_id: &'a str,
    pub reason: &'a str,
}

/// Default bounded wait (milliseconds) when an admission waits for a
/// contended conversation lock after consecutive try-lock skips.
pub const CONVERSATION_LOCK_WAIT_MS: u32 = 3_000;

/// Transaction-scoped advisory lock key shared by all admitting transactions
/// and retention passes for one `(env, zid)` conversation.
pub fn conversation_lock_key(env: &str, zid: i32) -> String {
    format!("polis-math.inputs|{env}|{zid}")
}

/// Non-blocking try-lock for one `(env, zid)` conversation, executed as a
/// standalone statement before any read or write in a `READ COMMITTED`
/// transaction.
pub fn try_lock_conversation(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    zid: i32,
) -> Result<bool> {
    let key = conversation_lock_key(env, zid);
    let granted: bool = tx
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&key],
        )?
        .try_get(0)?;
    Ok(granted)
}

/// Bounded blocking wait for one `(env, zid)` conversation advisory lock,
/// executed as a standalone statement. Returns `Ok(true)` with `BOUNDS`
/// restored on grant, or `Ok(false)` when `lock_timeout` / `statement_timeout`
/// expires (caller must roll back / drop the aborted transaction).
pub fn lock_conversation_wait(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    zid: i32,
    wait_ms: u32,
) -> Result<bool> {
    let wait_ms = wait_ms.max(1);
    let stmt_ms = wait_ms.saturating_add(500);
    tx.batch_execute(&format!(
        "SET LOCAL lock_timeout = '{wait_ms}ms'; SET LOCAL statement_timeout = '{stmt_ms}ms'"
    ))?;
    let key = conversation_lock_key(env, zid);
    match tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
        &[&key],
    ) {
        Ok(_) => {
            tx.batch_execute(BOUNDS)?;
            Ok(true)
        }
        Err(e)
            if matches!(
                e.code(),
                Some(&SqlState::LOCK_NOT_AVAILABLE | &SqlState::QUERY_CANCELED)
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e.into()),
    }
}

/// Verifies under the conversation lock that every `(job_id, output_sha256)`
/// result an admission is bound to is still stored with its exact digest.
pub fn verify_bound_results(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    bound: &[(Uuid, String)],
) -> Result<bool> {
    if bound.is_empty() {
        return Ok(true);
    }
    let mut ids: Vec<Uuid> = bound.iter().map(|(id, _)| *id).collect();
    ids.sort_unstable();
    ids.dedup();
    let rows = tx.query(
        "SELECT job_id, output_sha256 FROM public.math_job_results          WHERE env=$1 AND job_id = ANY($2::uuid[])",
        &[&env, &ids],
    )?;
    let mut by_id = std::collections::BTreeMap::<Uuid, String>::new();
    for r in rows {
        by_id.insert(r.try_get(0)?, r.try_get(1)?);
    }
    Ok(bound
        .iter()
        .all(|(id, sha)| by_id.get(id).is_some_and(|got| got == sha)))
}

/// Result of a conversation-locked admission (`admit_locked`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockedAdmit {
    Admitted(Admitted),
    Stale(Stale),
    /// Another transaction held the conversation advisory lock.
    LockHeld,
    /// A result this admission was bound to is no longer stored with its digest.
    BoundMissing,
}

/// What an admission did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admit {
    /// The job admitted now, or the one already admitted for the same chain
    /// and source.
    Admitted(Admitted),
    /// The chain is not in the state the caller's manifest was built from:
    /// its newest job is not `expected_previous`, or a chain exists where a
    /// new one was expected, or none is active where a continuation was.
    /// Nothing was written.
    Stale(Stale),
}

impl Admit {
    /// The admitted job, or none when the admission was stale.
    pub fn admitted(self) -> Option<Admitted> {
        match self {
            Self::Admitted(a) => Some(a),
            Self::Stale(_) => None,
        }
    }
}

/// The chain's state at a stale admission, for the caller to build from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stale {
    /// The active chain's root, or none when no chain is active.
    pub root_job_id: Option<Uuid>,
    /// The active chain's newest job, or none when no chain is active.
    pub tail_job_id: Option<Uuid>,
}

/// The admitted job: new, or the one already admitted for the same chain and
/// source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    pub job_id: Uuid,
    pub root_job_id: Uuid,
    pub previous_job_id: Option<Uuid>,
    pub new: bool,
}

/// The admission frame each job carries beside its manifest: the job's kind,
/// chain, source, order key, previous job and the manifest's digest. Stored in
/// `math_job_inputs` and named by the queue run's config digest, so a claimed
/// job's order key is read back from Postgres and checked against its
/// admission row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionFrame {
    pub schema: String,
    pub kind: String,
    pub chain_key: String,
    pub source_id: String,
    pub order_key: i64,
    /// The job before this one in its chain, as admission bound it (none for
    /// a root); checked against the admission row when the job runs.
    pub previous_job_id: Option<String>,
    pub manifest_sha256: String,
}

impl AdmissionFrame {
    fn of(req: &AdmitRequest<'_>) -> Self {
        Self {
            schema: ADMISSION_SCHEMA.into(),
            kind: req.kind.name().into(),
            chain_key: req.chain_key.as_str().into(),
            source_id: req.source_id.into(),
            order_key: req.order_key,
            previous_job_id: req.expected_previous.map(|u| u.to_string()),
            manifest_sha256: sha256_hex(req.manifest),
        }
    }
}

/// A non-root admission found its chain no longer active once it held the
/// chain's lock (a supersede committed in between): the admission reads again.
#[derive(Debug)]
struct ChainNotActive;

impl std::fmt::Display for ChainNotActive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "math_chain_not_active")
    }
}
impl std::error::Error for ChainNotActive {}

/// The request key `pd_enqueue` records: the SHA-256 of the chain key and the
/// source id.
pub fn request_key(key: &ChainKey, source_id: &str) -> String {
    sha256_hex(json!([key.as_str(), source_id]).to_string().as_bytes())
}

fn is_unique_violation(e: &anyhow::Error) -> bool {
    e.downcast_ref::<postgres::Error>()
        .and_then(postgres::Error::code)
        .is_some_and(|c| *c == SqlState::UNIQUE_VIOLATION)
}

/// Admits one job of a chain, in one transaction on this connection: the
/// queue's admission (`pd_enqueue`, stage `math_compute`, scope and product
/// key `math:<job id>`, request key `request_key`), the chain record when the
/// job is a new chain's root, and the admission row naming the chain's newest
/// job as its previous.
///
/// The admission binds what the caller's manifest was built from: the job's
/// previous is `expected_previous` exactly (or the job is a new chain's root
/// when that is none). When the chain has moved on (another job admitted
/// after the expected one, the chain ended, or a chain started where a root
/// was expected) the answer is `Admit::Stale` with what the chain is now,
/// nothing is written, and the caller builds its manifest again.
///
/// Two callers admitting the same (chain, source) make one job: 000051's
/// unique keys refuse the second insert, its transaction rolls back (the
/// queue's admission with it), and it reads and returns the first one's job
/// with `new: false`. Two callers admitting different sources after the same
/// job are ordered by the same keys: the first is admitted, the second reads
/// again and is stale.
/// Admits one job under the conversation advisory lock (`try_lock_conversation`
/// when `wait_ms` is `None`, bounded `lock_conversation_wait` when `Some`) and
/// checks all `bound` `(job_id, output_sha256)` result dependencies before
/// writing.
pub fn admit_locked(
    db: &mut Client,
    env: &str,
    req: &AdmitRequest<'_>,
    bound: &[(Uuid, String)],
    wait_ms: Option<u32>,
) -> Result<LockedAdmit> {
    check_request(req)?;
    for _ in 0..8 {
        let mut tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .start()?;
        tx.batch_execute(BOUNDS)?;
        let locked = match wait_ms {
            None => try_lock_conversation(&mut tx, env, req.zid)?,
            Some(ms) => lock_conversation_wait(&mut tx, env, req.zid, ms)?,
        };
        if !locked {
            drop(tx);
            return Ok(LockedAdmit::LockHeld);
        }
        if !verify_bound_results(&mut tx, env, bound)? {
            tx.rollback()?;
            return Ok(LockedAdmit::BoundMissing);
        }
        match admit_in_transaction(&mut tx, env, req) {
            Ok(Admit::Stale(stale)) => {
                tx.rollback()?;
                return Ok(LockedAdmit::Stale(stale));
            }
            Ok(Admit::Admitted(a)) => {
                tx.commit()?;
                return Ok(LockedAdmit::Admitted(a));
            }
            // Another caller admitted first, or the chain ended while this
            // one waited for its lock: read again what was committed.
            Err(e) if is_admission_retry(&e) => {
                drop(tx);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    bail!("math_admission_contended")
}

pub fn admit(db: &mut Client, env: &str, req: &AdmitRequest<'_>) -> Result<Admit> {
    match admit_locked(db, env, req, &[], Some(CONVERSATION_LOCK_WAIT_MS))? {
        LockedAdmit::Admitted(a) => Ok(Admit::Admitted(a)),
        LockedAdmit::Stale(s) => Ok(Admit::Stale(s)),
        LockedAdmit::LockHeld | LockedAdmit::BoundMissing => bail!("math_admission_contended"),
    }
}

fn check_request(req: &AdmitRequest<'_>) -> Result<()> {
    check_source_id(req.source_id)?;
    check_code_digest(req.code_digest)?;
    ensure!((0..=2).contains(&req.priority), "math_priority");
    ensure!((1..=100).contains(&req.max_attempts), "math_max_attempts");
    ensure!(
        req.refused.is_none() || req.expected_previous.is_none(),
        "math_refused_input_continues_a_chain"
    );
    Ok(())
}

/// Whether an admission's error means another caller admitted first, or the
/// chain ended while this one waited for its lock: the transaction is to be
/// rolled back whole and the admission made again from what was committed.
pub fn is_admission_retry(e: &anyhow::Error) -> bool {
    is_unique_violation(e) || e.downcast_ref::<ChainNotActive>().is_some()
}

/// `admit`'s work inside a transaction the caller opened (with `BOUNDS`)
/// and ends, so the caller can read what the job is bound to (a capture) in
/// the same transaction. On an error for which `is_admission_retry` holds,
/// the caller rolls the transaction back and admits again; on
/// `Admit::Stale` it rolls back; on `Admit::Admitted` it commits.
pub fn admit_in_transaction(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    req: &AdmitRequest<'_>,
) -> Result<Admit> {
    check_request(req)?;
    let frame = AdmissionFrame::of(req);
    let frame_bytes = serde_json::to_vec(&frame)?;
    let frame_value = serde_json::to_value(&frame)?;
    admit_once(tx, env, req, &frame_bytes, &frame_value)
}

fn admit_once(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    req: &AdmitRequest<'_>,
    frame_bytes: &[u8],
    frame_value: &Value,
) -> Result<Admit> {
    let (root, previous) = match active_chain(tx, env, req.zid, req.kind, req.chain_key)? {
        // A refusal is recorded as a new, stopped chain only where none is
        // active; the caller records it on the active chain otherwise.
        Some(chain) if req.refused.is_some() => {
            return Ok(Admit::Stale(Stale {
                root_job_id: Some(chain.root_job_id),
                tail_job_id: chain_tail(tx, env, chain.root_job_id)?,
            }));
        }
        Some(chain) => {
            if let Some(a) = admission_for_source(tx, env, chain.root_job_id, req.source_id)? {
                return Ok(Admit::Admitted(Admitted {
                    job_id: a.job_id,
                    root_job_id: a.root_job_id,
                    previous_job_id: a.previous_job_id,
                    new: false,
                }));
            }
            // Hold the chain record (FOR SHARE) until this transaction ends,
            // and admit into it only if it is still active: a supersede or a
            // stop waits for this admission, or this admission sees it.
            let state: String = tx
                .query_one(
                    "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
                    &[&env, &chain.root_job_id],
                )?
                .try_get(0)?;
            if state != ChainState::Active.name() {
                return Err(ChainNotActive.into());
            }
            // The job named as previous is the chain's newest exactly when it
            // is one of the chain's jobs and no job names it as previous (each
            // job has at most one successor: UNIQUE(env, root_job_id,
            // previous_job_id)). Two index lookups, never a scan of the chain.
            let previous = match req.expected_previous {
                Some(p) if is_tail(tx, env, chain.root_job_id, p)? => p,
                _ => {
                    let tail = chain_tail(tx, env, chain.root_job_id)?
                        .ok_or_else(|| anyhow!("math_chain_without_root"))?;
                    return Ok(Admit::Stale(Stale {
                        root_job_id: Some(chain.root_job_id),
                        tail_job_id: Some(tail),
                    }));
                }
            };
            (Some(chain.root_job_id), Some(previous))
        }
        None if req.expected_previous.is_some() => {
            return Ok(Admit::Stale(Stale {
                root_job_id: None,
                tail_job_id: None,
            }));
        }
        None => (None, None),
    };
    let job = Uuid::new_v4();
    let run = Uuid::new_v4();
    for body in req.inputs {
        put_input(tx, env, req.zid, body)?;
    }
    let manifest_digest = put_input(tx, env, req.zid, req.manifest)?;
    let frame_digest = put_input(tx, env, req.zid, frame_bytes)?;
    let product = format!("math:{job}");
    let reply: Value = tx
        .query_one(
            "SELECT public.pd_enqueue($1::text,$2::integer,$3::text,$4::text,$5::text,$6::text,\
             $7::uuid,$8::uuid,$9::text,$10::text,$11::text,$12::text,$13::smallint,$14::integer,\
             $15::text,NULL::text,$16::text,$17::jsonb)",
            &[
                &env,
                &req.zid,
                &product,
                &ACTOR,
                &request_key(req.chain_key, req.source_id),
                &frame_digest,
                &run,
                &job,
                &format!("math-input:{manifest_digest}"),
                &manifest_digest,
                &frame_digest,
                &req.code_digest,
                &req.priority,
                &req.max_attempts,
                &STAGE,
                &product,
                frame_value,
            ],
        )?
        .try_get(0)?;
    ensure!(
        reply["outcome"] == "enqueued",
        "math_admission_outcome {}",
        reply["outcome"]
    );
    let root = root.unwrap_or(job);
    if previous.is_none() {
        insert_chain(
            tx,
            env,
            job,
            req.zid,
            req.kind,
            req.chain_key,
            req.refused.as_ref(),
        )?;
    }
    tx.execute(
        "INSERT INTO public.math_job_admissions(env,job_id,zid,root_job_id,source_id,previous_job_id) \
         VALUES($1,$2,$3,$4,$5,$6)",
        &[&env, &job, &req.zid, &root, &req.source_id, &previous],
    )?;
    Ok(Admit::Admitted(Admitted {
        job_id: job,
        root_job_id: root,
        previous_job_id: previous,
        new: true,
    }))
}

// ---------------------------------------------------------------- inputs

/// Stores bytes once per (env, zid, SHA-256): an insert that does nothing
/// when the same bytes are already stored. Returns the digest.
pub fn put_input(c: &mut impl GenericClient, env: &str, zid: i32, body: &[u8]) -> Result<String> {
    let digest = sha256_hex(body);
    c.execute(
        "INSERT INTO public.math_job_inputs(env,zid,digest,body) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        &[&env, &zid, &digest, &body],
    )?;
    Ok(digest)
}

/// The stored bytes of one digest.
pub fn input(
    c: &mut impl GenericClient,
    env: &str,
    zid: i32,
    digest: &str,
) -> Result<Option<Vec<u8>>> {
    Ok(c.query_opt(
        "SELECT body FROM public.math_job_inputs WHERE env=$1 AND zid=$2 AND digest=$3",
        &[&env, &zid, &digest],
    )?
    .map(|r| r.try_get(0))
    .transpose()?)
}

// ---------------------------------------------------------------- results

/// One `math_job_results` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRow {
    pub job_id: Uuid,
    pub zid: i32,
    pub root_job_id: Uuid,
    pub chain_key: ChainKey,
    pub order_key: i64,
    pub code_digest: String,
    pub input_digest: Option<String>,
    pub output: Vec<u8>,
    pub output_sha256: String,
    pub facts: Value,
}

/// The result of one job.
pub fn result(c: &mut impl GenericClient, env: &str, job: Uuid) -> Result<Option<ResultRow>> {
    let row = c.query_opt(
        "SELECT job_id,zid,root_job_id,chain_key,order_key,code_digest,input_digest,output,output_sha256,facts \
         FROM public.math_job_results WHERE env=$1 AND job_id=$2",
        &[&env, &job],
    )?;
    row.map(|r| {
        Ok(ResultRow {
            job_id: r.try_get(0)?,
            zid: r.try_get(1)?,
            root_job_id: r.try_get(2)?,
            chain_key: ChainKey::parse(&r.try_get::<_, String>(3)?)?,
            order_key: r.try_get(4)?,
            code_digest: r.try_get(5)?,
            input_digest: r.try_get(6)?,
            output: r.try_get(7)?,
            output_sha256: r.try_get(8)?,
            facts: r.try_get(9)?,
        })
    })
    .transpose()
    .inspect(|row| {
        if let Some(row) = row {
            keep(row);
        }
    })
}

/// The newest result of a chain key (the index `math_job_results_newest`).
pub fn newest_result(
    c: &mut impl GenericClient,
    env: &str,
    key: &ChainKey,
) -> Result<Option<Uuid>> {
    Ok(c.query_opt(
        "SELECT job_id FROM public.math_job_results WHERE env=$1 AND chain_key=$2 \
             ORDER BY order_key DESC, job_id LIMIT 1",
        &[&env, &key.as_str()],
    )?
    .map(|r| r.try_get(0))
    .transpose()?)
}

// ---------------------------------------------------------------- a claimed job

/// The queue's identity of one claimed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub env: String,
    pub job_id: Uuid,
    pub run_id: Uuid,
    pub owner_id: Uuid,
    pub attempt_id: Uuid,
    /// Decimal, as the queue sends it.
    pub lease_epoch: String,
    /// The digest of the job's admission manifest (the run's input digest).
    pub input_sha256: String,
    /// The digest of the job's admission frame (the run's config digest).
    pub config_sha256: String,
}

impl Lease {
    /// From a `pq_claim` reply of outcome `owned`.
    pub fn of_claim(reply: &Value, owner: Uuid) -> Result<Self> {
        let s = |k: &str| {
            reply[k]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("math_claim_reply {k}"))
        };
        let lease_epoch = s("lease_epoch")?;
        ensure!(
            !lease_epoch.is_empty() && lease_epoch.bytes().all(|b| b.is_ascii_digit()),
            "math_claim_reply lease_epoch"
        );
        ensure!(reply["stage"] == STAGE, "math_claim_reply stage");
        let input = |k: &str| {
            reply["input"][k]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("math_claim_reply input {k}"))
        };
        let input_sha256 = input("sha256")?;
        let config_sha256 = input("config_sha256")?;
        Ok(Self {
            env: s("env")?,
            job_id: Uuid::parse_str(&s("job_id")?)?,
            run_id: Uuid::parse_str(&s("run_id")?)?,
            owner_id: owner,
            attempt_id: Uuid::parse_str(&s("attempt_id")?)?,
            lease_epoch,
            input_sha256,
            config_sha256,
        })
    }

    /// `[env, job, owner, attempt, epoch]`, the head of every fenced call.
    pub fn identity(&self) -> Vec<Value> {
        vec![
            json!(self.env),
            json!(self.job_id.to_string()),
            json!(self.owner_id.to_string()),
            json!(self.attempt_id.to_string()),
            json!(self.lease_epoch),
        ]
    }

    fn epoch(&self) -> Result<i64> {
        Ok(self.lease_epoch.parse()?)
    }
}

/// Everything a step is told about the job it runs, read from Postgres.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobContext {
    pub env: String,
    pub job_id: Uuid,
    pub zid: i32,
    pub kind: MathKind,
    pub root_job_id: Uuid,
    pub chain_key: ChainKey,
    pub source_id: String,
    pub order_key: i64,
    pub previous_job_id: Option<Uuid>,
    /// The admission manifest, exactly as the admitter stored it. A step
    /// decides what it reads from these bytes and nothing else.
    pub manifest: Vec<u8>,
}

/// Reads a claimed job's admission, chain, admission frame and manifest, in one
/// read-only transaction, and checks that they agree, the previous job
/// included. `None` when the job has no admission or chain (it was not
/// admitted as a math job); a `ContextRefused` error when the stored frame
/// or manifest is missing or disagrees.
pub fn job_context(db: &mut Client, lease: &Lease) -> Result<Option<JobContext>> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .read_only(true)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    let env = lease.env.as_str();
    let Some(a) = admission(&mut tx, env, lease.job_id)? else {
        return Ok(None);
    };
    let Some(c) = chain(&mut tx, env, a.root_job_id)? else {
        return Ok(None);
    };
    let frame = input(&mut tx, env, a.zid, &lease.config_sha256)?
        .ok_or(ContextRefused("math_admission_frame_missing"))?;
    let manifest = input(&mut tx, env, a.zid, &lease.input_sha256)?
        .ok_or(ContextRefused("math_admission_manifest_missing"))?;
    tx.commit()?;
    let frame: AdmissionFrame = serde_json::from_slice(&frame)
        .map_err(|_| ContextRefused("math_admission_frame_unreadable"))?;
    if !(frame.schema == ADMISSION_SCHEMA
        && frame.kind == c.kind.name()
        && frame.chain_key == c.chain_key.as_str()
        && frame.source_id == a.source_id
        && frame.previous_job_id == a.previous_job_id.map(|u| u.to_string())
        && frame.manifest_sha256 == lease.input_sha256
        && sha256_hex(&manifest) == lease.input_sha256)
    {
        return Err(ContextRefused("math_admission_frame_mismatch").into());
    }
    Ok(Some(JobContext {
        env: env.to_owned(),
        job_id: a.job_id,
        zid: a.zid,
        kind: c.kind,
        root_job_id: a.root_job_id,
        chain_key: c.chain_key,
        source_id: a.source_id,
        order_key: frame.order_key,
        previous_job_id: a.previous_job_id,
        manifest,
    }))
}

// ---------------------------------------------------------------- the finish

/// What a step hands back to be stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// The output bytes (`math_job_results.output`).
    pub output: Vec<u8>,
    /// What the step read, as bytes to store by content (the result's
    /// `input_digest`), or none.
    pub input: Option<Vec<u8>>,
    /// Small facts about the run (`math_job_results.facts`, a JSON object).
    pub facts: Value,
    /// The digest of the code that computed it (40 to 64 lowercase hex).
    pub code_digest: String,
}

/// How a finish ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    /// The result row and the queue's success committed together.
    Succeeded { output_sha256: String },
    /// The attempt no longer holds the job: nothing was written.
    Fenced,
    /// The queue refused the finish with this outcome: nothing was written.
    Refused(String),
    /// The COMMIT went unanswered: it may have happened, not have happened, or
    /// be happening still (`settle`).
    Uncertain,
}

/// The URI the queue records as the run's output: the result row's address.
pub fn output_uri(lease: &Lease) -> String {
    format!("file://math_job_results/{}/{}", lease.env, lease.job_id)
}

/// The finish, ONE transaction on the worker's connection, in this order:
/// store the step's input (if any; the result row names it), insert the
/// `math_job_results` row, insert the output manifest line the queue's
/// finish reads (`polis_queue_logs`, stream `manifest`), and call
/// `pq_finalize` with that line's SHA-256 (it runs `pd_finalize` in this
/// same transaction). Only when the finish reports exactly `succeeded` is
/// the chain's failure count reset and the transaction committed; on any
/// other answer it rolls back, so an attempt that lost its lease writes no
/// row. A COMMIT without an answer is `Uncertain`: the caller asks `settle`
/// which way it went.
///
/// The facts are stored as given: for a PCA or k-means result the worker has
/// already added the chain's history for the comparison ([`carried_facts`]),
/// in memory, with no statement.
pub fn finish(db: &mut Client, lease: &Lease, ctx: &JobContext, out: &Output) -> Result<Finish> {
    check_code_digest(&out.code_digest)?;
    ensure!(out.facts.is_object(), "math_facts_not_an_object");
    ensure!(
        lease.env == ctx.env && lease.job_id == ctx.job_id,
        "math_finish_identity"
    );
    let env = ctx.env.as_str();
    let output_sha256 = sha256_hex(&out.output);
    let epoch = lease.epoch()?;
    for attempt in 1..=prune::DEADLOCK_RETRIES {
        match finish_once(db, lease, ctx, out, env, &output_sha256, epoch) {
            Ok(done) => return Ok(done),
            Err(err) if prune::is_deadlock(&err) && attempt < prune::DEADLOCK_RETRIES => {
                prune::deadlock_backoff(attempt);
                continue;
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!()
}

fn finish_once(
    db: &mut Client,
    lease: &Lease,
    ctx: &JobContext,
    out: &Output,
    env: &str,
    output_sha256: &str,
    epoch: i64,
) -> Result<Finish> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    prune::lock_job(&mut tx, env, lease.job_id)?;
    if !prune::lease_currently_owned(&mut tx, lease)? {
        tx.rollback()?;
        return Ok(Finish::Fenced);
    }
    let input_digest = match &out.input {
        Some(body) => Some(put_input(&mut tx, env, ctx.zid, body)?),
        None => None,
    };
    let inserted = tx.execute(
        "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,\
         code_digest,input_digest,output,output_sha256,facts) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        &[
            &env,
            &ctx.job_id,
            &ctx.zid,
            &ctx.root_job_id,
            &ctx.chain_key.as_str(),
            &ctx.order_key,
            &out.code_digest,
            &input_digest,
            &out.output,
            &output_sha256,
            &out.facts,
        ],
    );
    if let Err(err) = inserted {
        if prune::is_pruned_job_fk_violation(&err) {
            let _ = tx.rollback();
            if !prune::lease_currently_owned(db, lease)? {
                return Ok(Finish::Fenced);
            }
        }
        return Err(err.into());
    }
    let manifest = output_manifest(
        lease,
        ctx,
        output_sha256,
        input_digest.as_deref(),
        &out.code_digest,
    );
    let manifest_sha = sha256_hex(manifest.as_bytes());
    let logged = tx.execute(
        "INSERT INTO public.polis_queue_logs(env,attempt_id,seq,stream,line) \
         VALUES($1,$2,0,'manifest',$3) ON CONFLICT DO NOTHING",
        &[&env, &lease.attempt_id, &manifest],
    );
    if let Err(err) = logged {
        if prune::is_pruned_job_fk_violation(&err) {
            let _ = tx.rollback();
            if !prune::lease_currently_owned(db, lease)? {
                return Ok(Finish::Fenced);
            }
        }
        return Err(err.into());
    }
    let reply: Value = tx
        .query_one(
            "SELECT public.pq_finalize($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,$6::text,$7::text)",
            &[
                &env,
                &lease.job_id,
                &lease.owner_id,
                &lease.attempt_id,
                &epoch,
                &output_uri(lease),
                &manifest_sha,
            ],
        )?
        .try_get(0)?;
    match reply["outcome"].as_str() {
        Some("succeeded") => {
            tx.execute(
                "UPDATE public.math_job_chains SET consecutive_failures=0,updated_at=clock_timestamp() \
                 WHERE env=$1 AND root_job_id=$2 AND consecutive_failures<>0",
                &[&env, &ctx.root_job_id],
            )?;
            match tx.commit() {
                Ok(()) => Ok(Finish::Succeeded {
                    output_sha256: output_sha256.to_owned(),
                }),
                Err(_) => Ok(Finish::Uncertain),
            }
        }
        Some("fenced") => {
            tx.rollback()?;
            Ok(Finish::Fenced)
        }
        other => {
            let outcome = other.unwrap_or("none").to_owned();
            tx.rollback()?;
            Ok(Finish::Refused(outcome))
        }
    }
}

/// Whether a kind's results carry their chain's history for the comparison.
pub fn carries(kind: MathKind) -> bool {
    matches!(kind, MathKind::Pca | MathKind::Kmeans)
}

/// A PCA or k-means step's facts with the chain's history for the comparison
/// with Python added under its key (`observe::carried`), and the mark it
/// carries when that mark is new; any other kind's as they are. `previous` is
/// the facts of the result the job continued from, as its step bound them
/// ([`keeping_the_bound`]); none for a chain's first job. In memory: no
/// statement, never a failure. The steps' facts themselves are kept as they
/// were given.
pub fn carried_facts(ctx: &JobContext, previous: Option<&Value>, facts: Value) -> CarriedFacts {
    if !carries(ctx.kind) || !facts.is_object() {
        return CarriedFacts {
            facts,
            new_mark: None,
        };
    }
    let (history, new_mark) = carried::build(ctx, previous, &facts);
    let mut facts = facts;
    if let (Some(object), Ok(value)) = (facts.as_object_mut(), serde_json::to_value(&history)) {
        object.insert(carried::KEY.to_owned(), value);
    }
    CarriedFacts { facts, new_mark }
}

/// A step's facts as they are stored ([`carried_facts`]).
#[derive(Debug, Clone, PartialEq)]
pub struct CarriedFacts {
    pub facts: Value,
    /// The mark the chain's history newly carries here: what the worker
    /// reports once the result is stored.
    pub new_mark: Option<carried::Incomplete>,
}

/// A result a step read, as [`result`] returned it: what the finish needs of
/// the one a job continued from.
#[derive(Debug, Clone, PartialEq)]
pub struct Kept {
    pub job_id: Uuid,
    pub root_job_id: Uuid,
    pub order_key: i64,
    pub facts: Value,
}

thread_local! {
    /// While a step binds its inputs on this thread ([`keeping_the_bound`]):
    /// the job whose result [`result`] keeps, and that result once read.
    static KEEPING: std::cell::RefCell<Option<(Uuid, Option<Kept>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs `bind` (a step reading what its admission bound, on this thread)
/// while every result [`result`] returns for the job `wanted` is kept, and
/// hands back what `bind` returned with that result. Nothing is read for
/// it: it is the row the step itself read. The caller keeps it only when the
/// bind succeeded, so only after the step checked it (the job its manifest
/// names, its output's digest as stored and as computed again). With no
/// `wanted`, nothing is kept.
pub fn keeping_the_bound<T>(wanted: Option<Uuid>, bind: impl FnOnce() -> T) -> (T, Option<Kept>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            KEEPING.with(|k| k.borrow_mut().take());
        }
    }
    let Some(job) = wanted else {
        return (bind(), None);
    };
    KEEPING.with(|k| *k.borrow_mut() = Some((job, None)));
    let reset = Reset;
    let got = bind();
    let kept = KEEPING
        .with(|k| k.borrow_mut().take())
        .and_then(|(_, kept)| kept);
    drop(reset);
    (got, kept)
}

fn keep(row: &ResultRow) {
    KEEPING.with(|k| {
        if let Some((job, kept)) = k.borrow_mut().as_mut()
            && *job == row.job_id
        {
            *kept = Some(Kept {
                job_id: row.job_id,
                root_job_id: row.root_job_id,
                order_key: row.order_key,
                facts: row.facts.clone(),
            });
        }
    });
}

/// How the transaction of a finish whose COMMIT went unanswered ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// It committed: this attempt's result and success are stored.
    Committed,
    /// It is over and did not commit: this attempt stored nothing.
    NotCommitted,
    /// It had not ended within the wait, so it may still go either way.
    Open,
}

/// How long `settle` waits for the lock of a transaction that has not ended.
/// The finishing transaction's own bounds (`BOUNDS`) end it within 30 s, as a
/// session left idle in it or as a statement that takes too long; this is
/// longer, so only a COMMIT held up past its point of no return (its write to
/// a stalled disk) can outlast it.
pub const SETTLE_WAIT: Duration = Duration::from_secs(35);

/// Which way a finish whose COMMIT went unanswered went, decided only once its
/// transaction is over. Reading the result at once is not enough: the server
/// may still be committing, and shows nothing until it has.
///
/// The finishing transaction updated the job's row in `pq_finalize` before its
/// COMMIT was sent, so it holds that row's lock until it has ended: committed,
/// aborted, or ended by the server with its session. `pq_heartbeat` takes the
/// lock of that one row and no other, so it answers only after that, with the
/// row as it then is: `succeeded` by this attempt if it committed, and anything
/// else if it did not. (The row names the attempt; a row in
/// `math_job_results` would not.)
///
/// The call is made for its lock and its answer and is always rolled back, so
/// it renews no lease and changes no row. It waits at most `wait` for the lock,
/// and the statement ends 5 s after that whatever it waits for; then the answer
/// is `Open`.
pub fn settle(db: &mut Client, lease: &Lease, wait: Duration) -> Result<Settled> {
    settle_attempt(db, lease, wait, "succeeded", None)
}

/// Both failure and success commit while holding the queue row. The queue's
/// terminal attempt ID identifies the accepted owner and epoch. For a
/// failure, also require the accepted queue state and its recorded error.
pub(super) fn settle_attempt(
    db: &mut Client,
    lease: &Lease,
    wait: Duration,
    state: &str,
    error: Option<&str>,
) -> Result<Settled> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(BOUNDS)?;
    let wait = wait.max(Duration::from_millis(1));
    tx.batch_execute(&format!(
        "SET LOCAL lock_timeout={}; SET LOCAL statement_timeout={}",
        wait.as_millis(),
        (wait + Duration::from_secs(5)).as_millis()
    ))?;
    let asked = tx.query_one(
        "SELECT public.pq_heartbeat($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint)",
        &[
            &lease.env,
            &lease.job_id,
            &lease.owner_id,
            &lease.attempt_id,
            &lease.epoch()?,
        ],
    );
    let reply: Value = match asked {
        Ok(row) => row.try_get(0)?,
        Err(e)
            if matches!(
                e.code(),
                Some(&SqlState::LOCK_NOT_AVAILABLE | &SqlState::QUERY_CANCELED)
            ) =>
        {
            return Ok(Settled::Open);
        }
        Err(e) => return Err(e.into()),
    };
    // The answer stands whether or not this is answered: without a COMMIT the
    // server undoes the call.
    let _ = tx.rollback();
    let mine = reply["attempt_id"].as_str() == Some(lease.attempt_id.to_string().as_str());
    let matches_error = error.is_none_or(|code| reply["last_error_code"].as_str() == Some(code));
    Ok(if mine && reply["state"] == state && matches_error {
        Settled::Committed
    } else {
        Settled::NotCommitted
    })
}

/// The manifest line `pd_finalize` (000051) reads for a job with no writer
/// run: schema `polis-jobs.output-manifest/1`; this job, attempt and stage;
/// outcome `succeeded`; phase `run`; `outputs` an empty list (no DynamoDB
/// output, which is what a listed output of that schema must be);
/// `inputs`, `models` and `cost` objects; no `artifacts`. The result row
/// it stands beside is named under `math_result`.
pub fn output_manifest(
    lease: &Lease,
    ctx: &JobContext,
    output_sha256: &str,
    input_digest: Option<&str>,
    code_digest: &str,
) -> String {
    json!({
        "schema": MANIFEST_SCHEMA,
        "job_id": lease.job_id.to_string(),
        "attempt_id": lease.attempt_id.to_string(),
        "stage": STAGE,
        "outcome": "succeeded",
        "phase": "run",
        "outputs": [],
        "inputs": {"manifest": lease.input_sha256, "admission": lease.config_sha256, "input": input_digest},
        "models": {},
        "cost": {},
        "math_result": {
            "table": "math_job_results",
            "kind": ctx.kind.name(),
            "chain_key": ctx.chain_key.as_str(),
            "order_key": ctx.order_key,
            "output_sha256": output_sha256,
            "code_digest": code_digest,
        },
    })
    .to_string()
}

// ---------------------------------------------------------------- the database

/// The roles 000051 says the worker's one login holds: a plain member of
/// `polis_queue_executor` and `polis_math_worker`, not of the queue's owner,
/// with no table privilege on the queue's tables and, of their columns, only
/// the five of `polis_queue_jobs` that `polis_math_worker` reads; and the
/// objects of 000051 present. An error names what is wrong.
pub fn check_database(db: &mut Client) -> Result<String> {
    const QUEUE: [&str; 5] = [
        "public.polis_queue_runs",
        "public.polis_queue_heads",
        "public.polis_queue_jobs",
        "public.polis_queue_attempts",
        "public.polis_queue_requests",
    ];
    const OTHERS: [&str; 4] = [
        "public.polis_queue_runs",
        "public.polis_queue_heads",
        "public.polis_queue_attempts",
        "public.polis_queue_requests",
    ];
    let row = db.query_one(
        "SELECT pg_has_role(current_user,'polis_queue_executor','MEMBER'),
          pg_has_role(current_user,'polis_math_worker','MEMBER'),
          pg_has_role(current_user,'polis_queue_owner','USAGE') OR pg_has_role(current_user,'polis_queue_owner','MEMBER'),
          (SELECT bool_or(has_table_privilege(current_user,t,'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
            OR has_any_column_privilege(current_user,t,'INSERT,UPDATE,REFERENCES')) FROM unnest($1::text[]) t),
          (SELECT bool_or(has_any_column_privilege(current_user,t,'SELECT')) FROM unnest($2::text[]) t),
          (SELECT COALESCE(string_agg(attname::text,',' ORDER BY attname),'') FROM pg_catalog.pg_attribute
            WHERE attrelid='public.polis_queue_jobs'::regclass AND attnum>0 AND NOT attisdropped
            AND has_column_privilege(current_user,attrelid,attnum,'SELECT')),
          to_regprocedure('public.pq_claim(text,smallint,uuid,uuid,integer,text,text[])') IS NOT NULL
            AND to_regclass('public.math_job_results') IS NOT NULL",
        &[&&QUEUE[..], &&OTHERS[..]],
    )?;
    ensure!(
        row.try_get::<_, bool>(0)? && row.try_get::<_, bool>(1)? && !row.try_get::<_, bool>(2)?,
        "math_login_boundary: the login must be a plain member of polis_queue_executor and polis_math_worker"
    );
    ensure!(
        !row.try_get::<_, Option<bool>>(3)?.unwrap_or(false)
            && !row.try_get::<_, Option<bool>>(4)?.unwrap_or(false),
        "math_login_boundary: the login holds a privilege on the queue's tables beyond polis_math_worker's"
    );
    let columns: String = row.try_get(5)?;
    ensure!(
        columns.split(',').filter(|c| !c.is_empty()).all(|c| [
            "env",
            "job_id",
            "stage",
            "state",
            "updated_at"
        ]
        .contains(&c)),
        "math_login_boundary: the login reads queue job columns beyond polis_math_worker's"
    );
    ensure!(
        row.try_get::<_, bool>(6)?,
        "math_contract_missing: the database lacks migration 000051"
    );
    let contract: Option<String> = db
        .query_opt(
            "SELECT contract_version FROM public.polis_queue_install",
            &[],
        )?
        .map(|r| r.try_get(0))
        .transpose()?;
    contract.ok_or_else(|| anyhow!("math_contract_missing: no installed queue contract"))
}

pub mod prune;
