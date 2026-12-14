//! The math worker: a mode of `polis-jobs` for worker class `math_compute`
//! (migration 000051). It claims only that class, through the seven-argument
//! `pq_claim` with the kinds it was given, and runs each job's step in this
//! process: no child process, no file, no journal, no volume. The restart
//! journal of the Delphi mode is never opened here; what is running is the
//! queue's own record, and a job whose worker vanished is reaped by its
//! lease, as every queue job is.
//!
//! Off by default: the class is never a default, it is chosen only by
//! naming it (`POLIS_JOBS_WORKER_CLASS=math_compute`) with its kinds
//! (`POLIS_JOBS_MATH_KINDS`), and it starts only with its one switch
//! (`POLIS_JOBS_MATH_WORKER=1`).
//!
//! The built-in program applies its conversation list before computation:
//! an unlisted claim is parked in the claiming transaction, preserving the
//! job and its attempt budget until a later list includes it.
//!
//! One job at a time: claim, read the job's context, run its step with the
//! lease renewed by the existing heartbeat, then finish in one transaction
//! (`store::finish`). A failed attempt ends through `pq_end_attempt`; once
//! the queue reports the job dead, its chain is stopped with the reason and
//! the chain's queued jobs are cancelled; a chain that ended is swept on
//! every reap tick until none of its jobs is left queued, so a cancel that
//! failed, or a process that died in between, is driven again from Postgres.
//! A step runs on its own thread under its kind's maximum
//! (`POLIS_JOBS_MATH_STEP_MAX_SECONDS`); past it the attempt ends as failed
//! and the step is left behind. The worker's database work is on its own
//! connections, each statement bounded by statement and lock timeouts (the
//! math connection's for its whole session), no transaction held across a
//! step; a connection the server ended is replaced, never a reason to stop.
//!
//! After each representativeness job that succeeded, the update's results are
//! compared with the Python engine's document and one line is logged
//! (`observe`): reads only, whenever the worker runs, and nothing that goes
//! wrong in it reaches the job, its chain or the loop.
//!
//! The loop is light on the database it shares with the votes (`pace`): after
//! everything it does there it waits a multiple of the time that took
//! (`POLIS_JOBS_DATABASE_PACE`), and with nothing to do it asks again after its
//! poll interval.
//!
//! The loop (`run_program`) is shared by the programs that run math jobs: a
//! `Program` says which steps it runs, how it admits, and what it does on the
//! worker's connection once a job has committed. `polis-jobs` runs `Built`
//! (the PCA, k-means and representativeness steps and their admission,
//! through `run`); the routing weights job runs the same loop in a program
//! of its own crate (`polis-math-routing`), which `polis-jobs` cannot
//! contain because that crate depends on this one.
pub mod admission;
pub mod due;
pub mod observe;
pub mod pace;
pub mod phase;
pub mod retention;
pub mod routing_policy;
pub mod steps;
pub mod store;

use super::{
    config::{Config, KeepResults, RoutingHeadsConfig, WorkerClass},
    lease::Heartbeat,
    readiness::{self, Counters, Transition},
    reaper::Reaper,
    rpc::Rpc,
    scope, shutdown,
    transport::Connector,
};
use crate::Completion;
use crate::math::{described, of_the_database};
use anyhow::{Result, anyhow, bail};
use pace::{Pace, Trouble};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use store::{
    ChainEnd, ContextRefused, Finish, JobContext, Lease, Output, RoutingFinish, RoutingSchemaMode,
    RoutingSettleParams, Settled,
};
use uuid::Uuid;

/// The kinds of math job, checked here: a new kind is a new variant, never a
/// migration (000051 leaves the kind a name the worker checks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MathKind {
    Pca,
    Kmeans,
    Repness,
    RoutingWeights,
}

impl MathKind {
    pub const ALL: [MathKind; 4] = [Self::Pca, Self::Kmeans, Self::Repness, Self::RoutingWeights];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == name)
    }

    /// The name stored in `math_job_chains.kind` and passed to the claim.
    pub fn name(self) -> &'static str {
        match self {
            Self::Pca => "math_pca",
            Self::Kmeans => "math_kmeans",
            Self::Repness => "math_repness",
            Self::RoutingWeights => "routing_weights",
        }
    }

    /// Every name, for messages.
    pub fn names() -> String {
        Self::ALL.map(Self::name).join(", ")
    }
}

/// Why a step did not produce an output. `code` is a short name
/// (`[a-z][a-z0-9_]*`, at most 63 characters) recorded as the attempt's
/// error and, once the job is dead, as the chain's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepFailure {
    pub code: String,
    /// True when no further attempt can succeed: the job is dead at once.
    pub permanent: bool,
}

impl StepFailure {
    pub fn retry(code: &str) -> Self {
        Self {
            code: code.into(),
            permanent: false,
        }
    }

    pub fn permanent(code: &str) -> Self {
        Self {
            code: code.into(),
            permanent: true,
        }
    }

    fn checked_code(&self) -> String {
        let ok = !self.code.is_empty()
            && self.code.len() <= 63
            && self.code.as_bytes()[0].is_ascii_lowercase()
            && self
                .code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if ok {
            self.code.clone()
        } else {
            "math_step_failed".into()
        }
    }
}

/// What a step read before its computation, handed to its run.
pub struct Read(Box<dyn std::any::Any + Send>);

impl Read {
    /// Nothing read.
    pub fn nothing() -> Self {
        Self(Box::new(()))
    }

    pub fn of<T: Send + 'static>(value: T) -> Self {
        Self(Box::new(value))
    }

    /// The value read, if it is a `T`.
    pub fn take<T: 'static>(self) -> Option<T> {
        self.0.downcast::<T>().ok().map(|b| *b)
    }
}

/// One kind's computation (`steps`: the PCA, k-means and
/// representativeness steps). A step is told its job's context, including
/// the admission manifest, and decides what it reads from that manifest
/// alone. `read` runs on the worker's own connection, each read in a
/// bounded read-only transaction committed before `run` starts; `run`
/// computes on the step's own thread under its kind's maximum, with no
/// connection. A step writes nothing itself: the worker stores what `run`
/// returns.
pub trait Step: Send + Sync {
    fn kind(&self) -> MathKind;
    fn read(
        &self,
        _db: &mut postgres::Client,
        _job: &JobContext,
    ) -> std::result::Result<Read, StepFailure> {
        Ok(Read::nothing())
    }
    fn run(&self, job: &JobContext, read: Read) -> std::result::Result<Output, StepFailure>;
}

/// The steps a worker can run, one per kind.
#[derive(Default)]
pub struct Steps {
    by_kind: BTreeMap<MathKind, Arc<dyn Step>>,
    routing_failures: bool,
}

impl Steps {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, step: Box<dyn Step>) -> Self {
        self.by_kind.insert(step.kind(), Arc::from(step));
        self
    }

    /// The routing program owns the queue disposition and its chain update
    /// in one transaction, including when no job context could be decoded.
    pub fn routing(step: Box<dyn Step>) -> Self {
        assert_eq!(step.kind(), MathKind::RoutingWeights);
        Self {
            routing_failures: true,
            ..Self::new()
        }
        .with(step)
    }

    /// The steps built into `polis-jobs`: the PCA, k-means and
    /// representativeness steps (`steps::built`). A worker given a kind with
    /// no step refuses to start: routing weights here, whose step is in its
    /// own program.
    pub fn built() -> Self {
        steps::built()
    }

    fn get(&self, kind: MathKind) -> Option<Arc<dyn Step>> {
        self.by_kind.get(&kind).cloned()
    }
}

/// How a step's run on its own thread ended.
enum StepRun {
    Done(std::result::Result<Output, StepFailure>),
    /// It ran past its kind's maximum and was left behind; whatever it
    /// returns later is dropped.
    TimedOut,
}

/// Runs a step on its own thread and waits at most `max` for it. A thread
/// cannot be stopped from outside, so one that runs past `max` is left
/// running and its answer is never read.
fn run_step(step: Arc<dyn Step>, ctx: &JobContext, read: Read, max: Duration) -> StepRun {
    let (tx, rx) = mpsc::sync_channel(1);
    let job = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("math-step".into())
        .spawn(move || {
            let ran =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.run(&job, read)))
                    .unwrap_or_else(|_| Err(StepFailure::retry("math_step_panicked")));
            let _ = tx.send(ran);
        });
    let Ok(handle) = spawned else {
        return StepRun::Done(Err(StepFailure::retry("math_step_not_started")));
    };
    match rx.recv_timeout(max) {
        Ok(ran) => {
            let _ = handle.join();
            StepRun::Done(ran)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => StepRun::TimedOut,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            StepRun::Done(Err(StepFailure::retry("math_step_panicked")))
        }
    }
}

/// The math worker's own connection: every statement on it, in a
/// transaction or not, is bounded by the session's statement, lock and idle
/// timeouts (`store::SESSION_OPTIONS`), checked on every connect.
fn connect_math(connector: &Connector) -> Result<postgres::Client> {
    let mut db = connector.connect_with_options(store::SESSION_OPTIONS)?;
    store::check_session_bounds(&mut db)?;
    Ok(db)
}

/// One line of the math worker's log, on standard error.
pub fn line(message: &str) {
    readiness::emit(&format!("polis_jobs math {message}"));
}

/// Why a worker did not start.
#[derive(Debug)]
pub enum StartError {
    /// The configuration cannot run (exit 2).
    Config(String),
    /// The database lacks what the mode needs (exit 3).
    Contract(String),
    /// The database could not be reached.
    Unreachable(String),
}

/// What one pass did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pass {
    /// Nothing of the listed kinds was ready.
    Idle,
    Ran {
        job_id: Uuid,
        outcome: Outcome,
    },
}

/// How one claimed attempt ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The result row and the job's success committed together.
    Succeeded,
    /// The attempt lost its lease; nothing was written.
    Fenced,
    /// The attempt failed (its step failed or ran past its maximum, its
    /// stored context was refused, or the queue refused its finish): nothing
    /// was written, the attempt ended at once, and the queue put the job in
    /// this state (`retry_wait`, `dead`, ...).
    Failed { code: String, state: String },
    /// The finishing COMMIT went unanswered and its transaction had not ended
    /// when the wait for it was over: the result may be stored or may not.
    /// Nothing is done that follows a success. If it commits the job has
    /// succeeded and the next admission pass finds it so; if not, the job's
    /// lease ends it.
    Uncertain,
}

/// What a program runs once a job's finishing transaction has committed as
/// succeeded (the result row and the queue's success are then readable by
/// every session), and only then: never for a failed, fenced, refused or
/// uncertain attempt. It is given the worker's own connection, outside any transaction,
/// with the session's statement and lock timeouts, and the job that finished
/// (its environment, conversation, kind and chain key). One statement on it
/// is its own autocommit transaction, as a `NOTIFY` sent after the commit
/// must be. The job has ended: nothing it does, a panic included, changes the
/// job's outcome, its chain or the loop. It may be skipped (a connection that
/// cannot be had, a process that stopped in between), so whatever it sends
/// can only be a hint to read what is stored.
pub type AfterCommit = Box<dyn FnMut(&mut postgres::Client, &JobContext) + Send>;

/// Unlisted jobs parked in one claim pass before yielding to the loop's pace
/// and shutdown check.
const UNLISTED_PARK_PASS_LIMIT: usize = 64;

/// A running math worker: its configuration, its two connections (the queue
/// calls through `Rpc`, the math tables on `db`), its owner id and steps.
pub struct Worker {
    cfg: Config,
    connector: Arc<Connector>,
    rpc: Rpc,
    db: postgres::Client,
    owner: Uuid,
    kinds: Vec<MathKind>,
    conversations: Option<Vec<i32>>,
    more_to_park: bool,
    steps: Steps,
    counters: Counters,
    reaper: Reaper,
    /// Steps left running past their maximum by this process.
    abandoned_steps: usize,
    /// Time this process has spent computing steps, with no database work.
    computing: Duration,
    /// Where the comparison's lines go: standard error, as every line does.
    observations: Box<dyn FnMut(&str) + Send>,
    after_commit: Option<AfterCommit>,
    /// How long an unanswered COMMIT is waited for (`store::SETTLE_WAIT`).
    settle_wait: Duration,
    /// Opt-in routing weights head scope (`None` for legacy schema or other workers).
    routing_heads: Option<RoutingHeadsConfig>,
    /// Conversation of the most recent confirmed math job success in `pass()`.
    last_succeeded_math: Option<i32>,
}

/// Connects, checks the database and the login, and checks that every
/// configured kind has a step. Opens no file and no directory.
pub fn start(cfg: &Config, steps: Steps) -> std::result::Result<Worker, StartError> {
    if cfg.worker_class != WorkerClass::MathCompute {
        return Err(StartError::Config(
            "the math mode runs only class math_compute".into(),
        ));
    }
    if cfg.math_kinds.is_empty() {
        return Err(StartError::Config("no math kind configured".into()));
    }
    let missing: Vec<&str> = cfg
        .math_kinds
        .iter()
        .filter(|k| steps.get(**k).is_none())
        .map(|k| k.name())
        .collect();
    if !missing.is_empty() {
        return Err(StartError::Config(format!(
            "no step is built for the math kinds {}",
            missing.join(", ")
        )));
    }
    let connector = Arc::new(Connector::new(cfg).map_err(|e| StartError::Config(e.to_string()))?);
    let mut db = connect_math(&connector).map_err(|e| {
        let text = e.to_string();
        if text.starts_with("math_session_unbounded") {
            StartError::Config(text)
        } else {
            StartError::Unreachable(text)
        }
    })?;
    let contract = store::check_database(&mut db).map_err(|e| {
        let text = e.to_string();
        if text.starts_with("math_login_boundary") {
            StartError::Config(text)
        } else if text.starts_with("math_contract_missing") {
            StartError::Contract(text)
        } else {
            StartError::Unreachable(text)
        }
    })?;
    if !cfg.worker_class.admits_contract(&contract) {
        return Err(StartError::Contract(format!(
            "polis_queue_install.contract_version is {contract}; class math_compute needs {}",
            cfg.worker_class.contracts().join(" or ")
        )));
    }
    let schema_mode = store::detect_routing_schema_mode(&mut db)
        .map_err(|e| StartError::Config(e.to_string()))?;
    // Class-wide recovery can run before either producer writes a row. Partition
    // names independently of startup order and keep checking historical rows.
    let routing = cfg.math_kinds.contains(&MathKind::RoutingWeights);
    if routing
        && (cfg.math_kinds.len() != 1
            || !cfg.env.starts_with("routing-")
            || cfg.env == "routing-"
            || (schema_mode == RoutingSchemaMode::ComputedHeads && cfg.routing_heads.is_none())
            || store::has_non_routing_chains(&mut db, &cfg.env)
                .map_err(|e| StartError::Unreachable(e.to_string()))?)
    {
        return Err(StartError::Config(
            "routing_weights_shared_env: use a dedicated routing- environment and routing program"
                .into(),
        ));
    }
    if !routing
        && (cfg.env.starts_with("routing-")
            || cfg.routing_heads.is_some()
            || store::has_routing_weights_chains_or_heads(&mut db, &cfg.env, schema_mode)
                .map_err(|e| StartError::Unreachable(e.to_string()))?)
    {
        return Err(StartError::Config(
            "math_worker_routing_env_conflict: ordinary math requires an environment without routing state or the routing- prefix".into()));
    }
    if let Some(heads) = &cfg.routing_heads {
        // A fresh namespace must not silently abandon a previous publication,
        // refusal or stop under the old shared queue name.
        if store::has_legacy_routing_scope(
            &mut db,
            &heads.allowed_zids,
            &heads.allowed_chain_keys,
            schema_mode,
        )
        .map_err(|e| StartError::Unreachable(e.to_string()))?
        {
            return Err(StartError::Config(
                "routing_weights_legacy_scope: configured scope exists outside routing- queues, reconcile it before startup".into()));
        }
    }
    let routing_heads = cfg
        .routing_heads
        .clone()
        .filter(|_| schema_mode == RoutingSchemaMode::ComputedHeads);
    Ok(Worker {
        rpc: Rpc::new(connector.clone(), &cfg.env),
        connector,
        db,
        owner: Uuid::new_v4(),
        kinds: cfg.math_kinds.iter().copied().collect(),
        conversations: None,
        more_to_park: false,
        steps,
        counters: Counters::default(),
        reaper: Reaper::new(cfg.lease_seconds, cfg.reap_interval),
        abandoned_steps: 0,
        computing: Duration::ZERO,
        observations: Box::new(readiness::emit),
        after_commit: None,
        settle_wait: store::SETTLE_WAIT,
        routing_heads,
        last_succeeded_math: None,
        cfg: cfg.clone(),
    })
}

impl Worker {
    pub fn owner(&self) -> Uuid {
        self.owner
    }

    pub fn routing_schema_mode(&self) -> RoutingSchemaMode {
        if self.routing_heads.is_some() {
            RoutingSchemaMode::ComputedHeads
        } else {
            RoutingSchemaMode::Legacy
        }
    }

    fn env(&self) -> &str {
        &self.cfg.env
    }

    /// Steps this process left running past their maximum.
    pub fn abandoned_steps(&self) -> usize {
        self.abandoned_steps
    }

    /// Time spent computing steps so far, when the database does nothing for
    /// this worker: what a pass took beyond it is counted as database time.
    pub fn computing(&self) -> Duration {
        self.computing
    }

    /// Sends the comparison's lines (`observe`) to `to` in place of standard
    /// error, for the tests that read them.
    pub fn observations_to(&mut self, to: Box<dyn FnMut(&str) + Send>) {
        self.observations = to;
    }

    /// Sets what runs after each job's committed success (`AfterCommit`).
    pub fn after_commit(&mut self, hook: AfterCommit) {
        self.after_commit = Some(hook);
    }

    /// Another wait than `store::SETTLE_WAIT`, for the tests.
    pub fn settle_within(&mut self, wait: Duration) {
        self.settle_wait = wait;
    }

    /// The worker's own connection to the math tables. A connection the
    /// server ended (an idle or idle-in-transaction timeout, a restart, a
    /// failover) is found by a round trip before use and replaced, so it
    /// costs no attempt and never stops the worker.
    pub fn db(&mut self) -> Result<&mut postgres::Client> {
        if self.db.is_closed() || self.db.is_valid(Duration::from_secs(5)).is_err() {
            self.db = connect_math(&self.connector)?;
        }
        Ok(&mut self.db)
    }

    /// One claim over the priority lanes with the seven-argument `pq_claim`
    /// (class `math_compute`, the configured kinds). An uncertain claim is
    /// never reissued: its exact token is renewed, and if that fails it is
    /// left for its lease to end.
    pub fn claim(&mut self) -> Result<Option<Lease>> {
        self.more_to_park = false;
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.name()).collect();
        let conversations = self.conversations.clone();
        let started = Instant::now();
        let mut parked = 0usize;
        for priority in 0..=2i16 {
            loop {
                let attempt = Uuid::new_v4();
                let claimed = if let Some(rh) = &self.routing_heads {
                    if rh.allowed_zids.is_empty() {
                        break;
                    }
                    let args = [
                        json!(self.cfg.env),
                        json!(priority),
                        json!(self.owner.to_string()),
                        json!(attempt.to_string()),
                        json!(self.cfg.lease_seconds),
                        json!(rh.allowed_zids),
                        json!(rh.allowed_chain_keys),
                        json!(rh.build_rank.to_string()),
                        json!(rh.code_digest),
                    ];
                    self.rpc
                        .call_typed("routing_claim", &crate::ROUTING_CLAIM_ARGS, &args)?
                } else if let Some(conversations) = conversations.as_deref() {
                    self.claim_listed(priority, attempt, conversations)?
                } else {
                    let args = [
                        json!(self.cfg.env),
                        json!(priority),
                        json!(self.owner.to_string()),
                        json!(attempt.to_string()),
                        json!(self.cfg.lease_seconds),
                        json!(WorkerClass::MathCompute.name()),
                        json!(kinds),
                    ];
                    self.rpc
                        .call_typed("pq_claim", &crate::PQ_CLAIM_KINDS, &args)?
                };
                let reply = match claimed {
                    Completion::Committed(r) => r,
                    Completion::Unknown(r) => {
                        if r["outcome"] != "owned" {
                            break;
                        }
                        let hb = self.rpc.call(
                            "pq_heartbeat",
                            &[
                                json!(self.cfg.env),
                                r["job_id"].clone(),
                                json!(self.owner.to_string()),
                                json!(attempt.to_string()),
                                r["lease_epoch"].clone(),
                                json!(self.cfg.lease_seconds),
                            ],
                        );
                        match hb {
                            Ok(Completion::Committed(h)) if h["outcome"] == "owned" => r,
                            _ => {
                                line(&format!(
                                    "uncertain claim of job {} not renewed; its lease will end it",
                                    r["job_id"].as_str().unwrap_or("?")
                                ));
                                break;
                            }
                        }
                    }
                };
                match reply["outcome"].as_str() {
                    Some("owned") => {
                        let lease = Lease::of_claim(&reply, self.owner)?;
                        anyhow::ensure!(
                            lease.attempt_id == attempt,
                            "claim reply attempt mismatch"
                        );
                        Counters::bump(&self.counters.claimed);
                        return Ok(Some(lease));
                    }
                    Some("none") => break,
                    Some("parked") => {
                        parked += 1;
                        if parked >= UNLISTED_PARK_PASS_LIMIT
                            || started.elapsed() >= pace::PASS_LIMIT
                        {
                            self.more_to_park = true;
                            return Ok(None);
                        }
                    }
                    other => anyhow::bail!("unexpected claim outcome {other:?}"),
                }
            }
        }
        Ok(None)
    }

    /// Claim and defer an unlisted job in one transaction. No capture,
    /// manifest or vote is read for it, and parking preserves its attempt
    /// budget. A crash cannot leave the intermediate claim committed alone.
    /// The queue's reaper makes it eligible again after fifteen minutes;
    /// widening the list then runs the original job at its original update.
    fn claim_listed(
        &mut self,
        priority: i16,
        attempt: Uuid,
        conversations: &[i32],
    ) -> Result<Completion> {
        let (env, owner, seconds) = (
            self.cfg.env.clone(),
            self.owner,
            i32::try_from(self.cfg.lease_seconds)?,
        );
        let kinds: Vec<String> = self.kinds.iter().map(|k| k.name().to_owned()).collect();
        let mut tx = self.db()?.transaction()?;
        tx.batch_execute(store::BOUNDS)?;
        let mut reply: Value = tx
            .query_one(
                "SELECT public.pq_claim($1,$2,$3,$4,$5,'math_compute',$6)",
                &[&env, &priority, &owner, &attempt, &seconds, &kinds],
            )?
            .try_get(0)?;
        if reply["outcome"] == "owned" {
            let lease = Lease::of_claim(&reply, owner)?;
            let zid: i32 = tx
                .query_one(
                    "SELECT zid FROM public.math_job_admissions WHERE env=$1 AND job_id=$2",
                    &[&env, &lease.job_id],
                )?
                .try_get(0)?;
            if !conversations.contains(&zid) {
                let epoch: i64 = lease.lease_epoch.parse()?;
                reply = tx
                    .query_one(
                        "SELECT public.pq_park($1,$2,$3,$4,$5,'math_conversation_not_listed',true, \
                     clock_timestamp() + interval '15 minutes')",
                        &[&env, &lease.job_id, &owner, &attempt, &epoch],
                    )?
                    .try_get(0)?;
                anyhow::ensure!(reply["outcome"] == "parked", "math_unlisted_park_failed");
            }
        }
        Ok(match tx.commit() {
            Ok(()) => Completion::Committed(reply),
            Err(_) => Completion::Unknown(reply),
        })
    }

    /// Claim one job and run it.
    pub fn pass(&mut self) -> Result<Pass> {
        self.last_succeeded_math = None;
        let Some(lease) = self.claim()? else {
            return Ok(Pass::Idle);
        };
        let job_id = lease.job_id;
        let outcome = self.run_claimed(&lease)?;
        Ok(Pass::Ran { job_id, outcome })
    }

    /// Returns and clears the conversation ID of the most recent confirmed
    /// math job success (`math_pca`, `math_kmeans`, or `math_repness`).
    pub fn take_succeeded_math_zid(&mut self) -> Option<i32> {
        self.last_succeeded_math.take()
    }

    fn transition(&self, lease: &Lease, from: &str, to: &str, reason: Option<String>) {
        Transition {
            env: lease.env.clone(),
            job_id: lease.job_id.to_string(),
            run_id: Some(lease.run_id.to_string()),
            attempt_id: Some(lease.attempt_id.to_string()),
            stage: Some(store::STAGE.into()),
            from: from.into(),
            to: to.into(),
            reason,
            owner: self.owner.to_string(),
            ..Default::default()
        }
        .emit();
    }

    /// Runs one claimed attempt to its end.
    pub fn run_claimed(&mut self, lease: &Lease) -> Result<Outcome> {
        let _phase = phase::enter(phase::Phase::Capture);
        self.transition(lease, "queued", "running", None);
        let context = store::job_context(self.db()?, lease);
        let ctx = match context {
            Ok(Some(ctx)) => ctx,
            Ok(None) => {
                return self.fail(
                    lease,
                    None,
                    &StepFailure::permanent("math_admission_missing"),
                );
            }
            Err(e) if e.downcast_ref::<ContextRefused>().is_some() => {
                let code = e
                    .downcast_ref::<ContextRefused>()
                    .map_or("math_context_refused", |r| r.0);
                line(&format!("job {} context refused: {code}", lease.job_id));
                if self.steps.routing_failures {
                    return self.fail_routing(lease, None, &StepFailure::permanent(code));
                }
                let env = lease.env.clone();
                let root = self
                    .db()
                    .and_then(|db| store::admission(db, &env, lease.job_id))
                    .ok()
                    .flatten()
                    .map(|a| a.root_job_id);
                return self.fail_in_chain(lease, root, &StepFailure::permanent(code));
            }
            Err(e) => {
                line(&format!(
                    "job {} context unreadable: {}",
                    lease.job_id,
                    described(&e)
                ));
                return self.fail(lease, None, &StepFailure::retry("math_context_unreadable"));
            }
        };
        if !self.kinds.contains(&ctx.kind) {
            return self.fail(
                lease,
                Some(&ctx),
                &StepFailure::permanent("math_kind_not_listed"),
            );
        }
        let heartbeat = Heartbeat::start(
            self.connector.clone(),
            lease.env.clone(),
            lease.job_id.to_string(),
            self.owner.to_string(),
            lease.attempt_id.to_string(),
            lease.lease_epoch.clone(),
            self.cfg.lease_seconds,
            Duration::from_secs(u64::from(self.cfg.heartbeat_seconds)),
        );
        let max = self.cfg.math_step_max(ctx.kind);
        // The result this job continued from, as its step bound it: the
        // history the finish carries on for the comparison.
        let mut previous = None;
        let ran = match self.steps.get(ctx.kind) {
            // Read what admission bound, release, then compute.
            Some(step) => match self.read_for(&step, &ctx) {
                Ok((read, bound)) => {
                    previous = bound;
                    let _phase = phase::enter(phase::Phase::Step);
                    let started = Instant::now();
                    let ran = run_step(step, &ctx, read, max);
                    self.computing += started.elapsed();
                    ran
                }
                Err(failure) => StepRun::Done(Err(failure)),
            },
            None => StepRun::Done(Err(StepFailure::permanent("math_kind_without_step"))),
        };
        let write_phase = phase::enter(phase::Phase::Write);
        let ran = match ran {
            StepRun::Done(ran) => ran,
            StepRun::TimedOut => {
                // Nothing the step returns later is read; its lease is no
                // longer renewed, and the attempt ends now as failed.
                heartbeat.stop();
                self.abandoned_steps += 1;
                line(&format!(
                    "job {} step {} ran past its maximum of {}s; its attempt ends as failed",
                    lease.job_id,
                    ctx.kind.name(),
                    max.as_secs()
                ));
                return self.fail(
                    lease,
                    Some(&ctx),
                    &StepFailure::retry("math_step_timed_out"),
                );
            }
        };
        if heartbeat.fenced() {
            heartbeat.stop();
            Counters::bump(&self.counters.fenced);
            self.transition(lease, "running", "fenced", Some("lease_lost".into()));
            return Ok(Outcome::Fenced);
        }
        // A mark newly carried by this result's history for the comparison.
        let became;
        let outcome = match ran {
            Ok(out) => {
                // The comparison's history, in memory, from the predecessor
                // the step bound: no statement, and never a failure.
                let carried = store::carried_facts(&ctx, previous.as_ref(), out.facts);
                became = carried.new_mark;
                let out = Output {
                    facts: carried.facts,
                    ..out
                };
                if let Some(rh) = self.routing_heads.clone() {
                    let lease_deadline = Instant::now()
                        + Duration::from_secs(u64::from(self.cfg.lease_seconds).max(10));
                    let finished = store::finish_routing_head(
                        self.db()?,
                        lease,
                        &ctx,
                        &out,
                        rh.build_rank,
                        &rh.code_digest,
                        lease_deadline,
                    );
                    heartbeat.stop();
                    match finished {
                        Ok(RoutingFinish::Succeeded { .. }) => self.succeeded(lease),
                        Ok(RoutingFinish::Uncertain) => self.resolve_uncertain(lease)?,
                        Ok(RoutingFinish::Fenced) => {
                            Counters::bump(&self.counters.fenced);
                            self.transition(
                                lease,
                                "running",
                                "fenced",
                                Some("finish_fenced".into()),
                            );
                            Outcome::Fenced
                        }
                        Ok(RoutingFinish::SourceSuperseded) => {
                            return self.fail(
                                lease,
                                Some(&ctx),
                                &StepFailure::permanent(routing_policy::SOURCE_SUPERSEDED),
                            );
                        }
                        Ok(RoutingFinish::Refused(o)) => {
                            line(&format!("job {} routing finish refused: {o}", lease.job_id));
                            return self.fail(
                                lease,
                                Some(&ctx),
                                &StepFailure::permanent("math_finish_refused"),
                            );
                        }
                        Err(e) => {
                            line(&format!(
                                "job {} routing finish failed: {}",
                                lease.job_id,
                                described(&e)
                            ));
                            return self.fail(
                                lease,
                                Some(&ctx),
                                &StepFailure::retry("math_finish_failed"),
                            );
                        }
                    }
                } else {
                    let finished = store::finish(self.db()?, lease, &ctx, &out);
                    heartbeat.stop();
                    match finished {
                        Ok(Finish::Succeeded { .. }) => self.succeeded(lease),
                        Ok(Finish::Uncertain) => self.resolve_uncertain(lease)?,
                        Ok(Finish::Fenced) => {
                            Counters::bump(&self.counters.fenced);
                            self.transition(
                                lease,
                                "running",
                                "fenced",
                                Some("finish_fenced".into()),
                            );
                            Outcome::Fenced
                        }
                        Ok(Finish::Refused(o)) => {
                            // The attempt still holds its lease: end it now
                            // rather than at the lease's end. A refusal is the
                            // queue's answer to this output, so it ends for good.
                            line(&format!(
                                "job {} finish refused by the queue: {o}",
                                lease.job_id
                            ));
                            return self.fail(
                                lease,
                                Some(&ctx),
                                &StepFailure::permanent("math_finish_refused"),
                            );
                        }
                        Err(e) => {
                            line(&format!(
                                "job {} finish failed: {}",
                                lease.job_id,
                                described(&e)
                            ));
                            return self.fail(
                                lease,
                                Some(&ctx),
                                &StepFailure::retry("math_finish_failed"),
                            );
                        }
                    }
                }
            }
            Err(failure) => {
                heartbeat.stop();
                return self.fail(lease, Some(&ctx), &failure);
            }
        };
        drop(write_phase);
        let _phase = phase::enter(phase::Phase::Idle);
        if outcome == Outcome::Succeeded
            && let Some(why) = became
        {
            // Said once the result is known to be stored, and only where this
            // finish newly introduced the mark (for example a successful PCA or
            // k-means continuation whose bound predecessor lacked `chain_past`),
            // never again for a mark carried on from the predecessor.
            line(&format!(
                "job {} {} result stored with its history for the comparison incomplete: {}",
                lease.job_id,
                ctx.kind.name(),
                why.name()
            ));
        }
        if outcome == Outcome::Succeeded {
            if due::KINDS.contains(&ctx.kind) {
                line(&format!(
                    "completed {} job {} for conversation {} tick {}",
                    ctx.kind.name(),
                    lease.job_id,
                    ctx.zid,
                    ctx.order_key
                ));
            }
            if ctx.kind == MathKind::Repness {
                self.observe(&ctx);
            }
            self.committed(&ctx);
            if due::KINDS.contains(&ctx.kind) {
                self.last_succeeded_math = Some(ctx.zid);
            }
        }
        Ok(outcome)
    }

    /// The program's own work after a committed success, if it has any.
    fn committed(&mut self, ctx: &JobContext) {
        let Some(mut hook) = self.after_commit.take() else {
            return;
        };
        let ran = self.db().map(|db| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(db, ctx))).is_ok()
        });
        match ran {
            Ok(true) => {}
            Ok(false) => line(&format!("job {} after its commit: panicked", ctx.job_id)),
            Err(e) => line(&format!(
                "job {} after its commit: no connection: {}",
                ctx.job_id,
                described(&e)
            )),
        }
        self.after_commit = Some(hook);
    }

    /// The comparison of the update a representativeness job just finished
    /// with Python's document, and its one line (`observe`). The job has
    /// committed: nothing here changes its outcome.
    fn observe(&mut self, ctx: &JobContext) {
        let line = observe::observation(self.db().ok(), ctx);
        (self.observations)(&line);
    }

    /// A step's reads on the worker's connection; a connection that cannot
    /// be had, or a read that panics, is a failed attempt to retry.
    ///
    /// What the step read, and for a PCA or k-means job that continues its
    /// chain the facts of the result it continued from, exactly as the step
    /// read and checked it (`store::keeping_the_bound`): kept only when the
    /// step bound its inputs, and only when that result is of the job's own
    /// chain, at an earlier tick, and the one its admission names. Nothing is
    /// read for it.
    fn read_for(
        &mut self,
        step: &Arc<dyn Step>,
        ctx: &JobContext,
    ) -> std::result::Result<(Read, Option<Value>), StepFailure> {
        let db = self.db().map_err(|e| {
            line(&format!(
                "job {} reads: no connection: {}",
                ctx.job_id,
                described(&e)
            ));
            StepFailure::retry("math_reads_failed")
        })?;
        let wanted = ctx.previous_job_id.filter(|_| store::carries(ctx.kind));
        let (read, kept) = store::keeping_the_bound(wanted, || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.read(db, ctx)))
                .unwrap_or_else(|_| Err(StepFailure::retry("math_step_panicked")))
        });
        let previous = kept
            .filter(|k| {
                Some(k.job_id) == ctx.previous_job_id
                    && k.root_job_id == ctx.root_job_id
                    && k.order_key < ctx.order_key
            })
            .map(|k| k.facts);
        Ok((read?, previous))
    }

    /// One admission pass (`admission::pass`: the due query, then each due
    /// chain ended, admitted or refused) on the worker's connection.
    pub fn admit(&mut self, settings: &due::MathSettings) -> Result<admission::PassReport> {
        self.admit_paced(settings, &mut Pace::none())
    }

    /// `admit`, waiting between its pieces as `pace` says
    /// (`admission::pass_paced`).
    pub fn admit_paced(
        &mut self,
        settings: &due::MathSettings,
        pace: &mut Pace,
    ) -> Result<admission::PassReport> {
        let mut contention = admission::Contention::default();
        self.admit_paced_with_contention(settings, pace, &mut contention)
    }

    /// `admit_paced`, carrying per-conversation lock-skip counts across passes.
    pub fn admit_paced_with_contention(
        &mut self,
        settings: &due::MathSettings,
        pace: &mut Pace,
        contention: &mut admission::Contention,
    ) -> Result<admission::PassReport> {
        self.conversations = Some(settings.conversations.iter().copied().collect());
        admission::pass_paced_with_contention(self.db()?, settings, pace, contention)
    }

    /// Runs one bounded, paced retention pass for one conversation on this
    /// worker's isolated connection.
    pub fn retain_pass(
        &mut self,
        env: &str,
        label: &str,
        zid: i32,
        policy: retention::exec::PassPolicy,
        state: &mut retention::exec::RetentionState,
        pace: &mut Pace,
    ) -> Result<(retention::exec::PassReport, bool)> {
        retention::exec::run_pass_paced(self.db()?, env, label, zid, policy, state, pace)
    }

    fn succeeded(&mut self, lease: &Lease) -> Outcome {
        Counters::bump(&self.counters.finalized);
        self.transition(lease, "running", "succeeded", None);
        let (env, job, owner) = (
            lease.env.clone(),
            lease.job_id.to_string(),
            self.owner.to_string(),
        );
        scope::after_terminal(
            &mut self.rpc,
            &self.counters,
            &owner,
            &env,
            &job,
            "succeeded",
        );
        Outcome::Succeeded
    }

    /// A finish whose COMMIT went unanswered: decided once its transaction is
    /// over (`store::settle`), and said to be uncertain if it has not ended
    /// within the wait.
    fn resolve_uncertain(&mut self, lease: &Lease) -> Result<Outcome> {
        let wait = self.settle_wait;
        Ok(match store::settle(self.db()?, lease, wait)? {
            Settled::Committed => self.succeeded(lease),
            Settled::Open => {
                self.transition(
                    lease,
                    "running",
                    "uncertain",
                    Some("finish_still_open".into()),
                );
                Outcome::Uncertain
            }
            Settled::NotCommitted => {
                self.transition(
                    lease,
                    "running",
                    "fenced",
                    Some("finish_not_committed".into()),
                );
                Outcome::Fenced
            }
        })
    }

    /// Ends a failed attempt (`pq_end_attempt`, `retry` or `permanent`;
    /// the worker started no process, so its exit is confirmed), records the
    /// failure on the chain, and when the queue reports the job dead stops
    /// the chain and cancels its queued jobs.
    fn fail(
        &mut self,
        lease: &Lease,
        ctx: Option<&JobContext>,
        failure: &StepFailure,
    ) -> Result<Outcome> {
        if self.routing_heads.is_some() || self.steps.routing_failures {
            return self.fail_routing(lease, ctx, failure);
        }
        self.fail_in_chain(lease, ctx.map(|c| c.root_job_id), failure)
    }

    /// `fail`, given the job's chain root (if known) rather than its context.
    fn fail_in_chain(
        &mut self,
        lease: &Lease,
        root: Option<Uuid>,
        failure: &StepFailure,
    ) -> Result<Outcome> {
        let _phase = phase::enter(phase::Phase::Write);
        let code = failure.checked_code();
        let action = if failure.permanent {
            "permanent"
        } else {
            "retry"
        };
        let reply = self.end_attempt_locked(lease, action, &code)?;
        let state = reply["state"]
            .as_str()
            .or(reply["outcome"].as_str())
            .unwrap_or("unknown")
            .to_owned();
        Counters::bump(&self.counters.failed);
        self.transition(lease, "running", &state, Some(code.clone()));
        if let Some(root) = root {
            let env = lease.env.clone();
            let recorded = self
                .db()
                .and_then(|db| store::record_failure(db, &env, root, &code));
            if let Err(e) = recorded {
                line(&format!(
                    "chain {root} failure not recorded: {}",
                    described(&e)
                ));
            }
        }
        if state == "dead"
            && let Err(e) = self.sweep_dead_chains()
        {
            line(&format!(
                "dead-chain sweep failed; the next reap tick sweeps again: {}",
                described(&e)
            ));
        }
        Ok(Outcome::Failed { code, state })
    }

    /// Ends one attempt under the per-job advisory lock with a single bounded
    /// retry ceiling (`END_ATTEMPT_TRIES`, matching `task::terminal`) for
    /// transient connection, timeout, or deadlock errors.
    fn end_attempt_locked(&mut self, lease: &Lease, action: &str, code: &str) -> Result<Value> {
        const END_ATTEMPT_TRIES: u32 = 8;
        let mut uncertain = false;
        let mut last_err = None;
        for attempt in 0..END_ATTEMPT_TRIES {
            let ended = self
                .db()
                .and_then(|db| store::prune::end_attempt_once(db, lease, action, code, true));
            match ended {
                Ok(reply) => {
                    if uncertain && reply["outcome"] == "fenced" {
                        let view = self
                            .rpc
                            .committed(
                                "pd_job_view",
                                &[json!(lease.env), json!(lease.job_id.to_string())],
                            )
                            .unwrap_or(Value::Null);
                        return Ok(json!({
                            "outcome": "resolved_after_uncertain_commit",
                            "state": view["state"],
                            "last_error_code": view["last_error_code"],
                            "attempt_count": view["attempt_count"],
                            "max_attempts": view["max_attempts"],
                        }));
                    }
                    return Ok(reply);
                }
                Err(err) => {
                    let is_pg_db = err
                        .downcast_ref::<postgres::Error>()
                        .and_then(postgres::Error::as_db_error);
                    let transient = match is_pg_db {
                        None => {
                            uncertain = true;
                            true
                        }
                        Some(db) => {
                            let s = db.code().code();
                            s.starts_with("08")
                                || s.starts_with("40")
                                || s.starts_with("53")
                                || s.starts_with("57P0")
                                || s == "55P03"
                                || s == "57014"
                        }
                    };
                    if !transient {
                        return Err(err);
                    }
                    last_err = Some(err);
                }
            }
            std::thread::sleep(Duration::from_millis(250 << attempt.min(4)));
        }
        Err(last_err.unwrap_or_else(|| anyhow!("uncertain commit for pq_end_attempt")))
    }

    fn fail_routing(
        &mut self,
        lease: &Lease,
        ctx: Option<&JobContext>,
        failure: &StepFailure,
    ) -> Result<Outcome> {
        // One initial decision and two fresh transactions let a competing
        // queue operation finish without tying the worker to a busy run.
        const TRIES: usize = 3;
        for attempt in 1..=TRIES {
            let err = match self.try_routing_failure(lease, ctx, failure) {
                Ok(outcome) => return Ok(outcome),
                Err(err) => err,
            };
            let state = err
                .downcast_ref::<postgres::Error>()
                .and_then(crate::math::sql_state);
            if !matches!(state, Some("40P01" | "55P03")) {
                return Err(err);
            }
            // The synchronous transaction has rolled back before this point.
            if attempt < TRIES {
                let jitter = u64::from(Uuid::new_v4().as_bytes()[0]) % 61;
                std::thread::sleep(Duration::from_millis(20 + jitter));
            }
        }
        let key = match ctx {
            Some(c) => Some((c.zid, c.chain_key.as_str().to_owned())),
            None => self
                .db()
                .ok()
                .and_then(|db| {
                    db.query_opt(
                        "SELECT c.zid,c.chain_key FROM public.math_job_admissions a
                 JOIN public.math_job_chains c USING (env,root_job_id)
                 WHERE a.env=$1 AND a.job_id=$2",
                        &[&lease.env, &lease.job_id],
                    )
                    .ok()
                    .flatten()
                })
                .map(|row| (row.get(0), row.get(1))),
        };
        let location = key.map_or_else(
            || "conversation and chain key unavailable".to_owned(),
            |(zid, key)| format!("conversation {zid} (chain key {key})"),
        );
        line(&format!(
            "routing failure undecided after {TRIES} attempts in environment {} for {location}, job {}; leaving lease for reaping",
            lease.env, lease.job_id
        ));
        Ok(Outcome::Uncertain)
    }

    fn try_routing_failure(
        &mut self,
        lease: &Lease,
        ctx: Option<&JobContext>,
        failure: &StepFailure,
    ) -> Result<Outcome> {
        if let Some(rh) = self.routing_heads.clone() {
            return self.try_routing_head_failure(lease, ctx, failure, &rh);
        }
        let _phase = phase::enter(phase::Phase::Write);
        let code = failure.checked_code();
        let action = if failure.permanent {
            "permanent"
        } else {
            "retry"
        };
        let mut tx = self.db()?.transaction()?;
        tx.batch_execute(store::BOUNDS)?;
        // Give the released cancel RPC, which takes run before job, the
        // chance to finish even when its deadlock detector has not fired.
        tx.batch_execute("SET LOCAL lock_timeout='400ms'")?;
        // Routing jobs share the computed-job tables and worker loop with math
        // jobs, so failing a routing attempt takes the same per-job advisory
        // lock first to stay serialized against cooperating pruners.
        store::prune::lock_job(&mut tx, &lease.env, lease.job_id)?;
        // Retention locks the job, its chain, then the queue run. Take the
        // job before either of the other rows: end_attempt takes the run
        // before it revisits the job. A pruned job still gets a queue fence.
        let root = if store::lock_routing_job(&mut tx, &lease.env, lease.job_id)? {
            match ctx {
                Some(ctx) => Some(ctx.root_job_id),
                None => store::admission(&mut tx, &lease.env, lease.job_id)?.map(|a| a.root_job_id),
            }
        } else {
            None
        };
        if let Some(root) = root {
            tx.query_one(
                "SELECT root_job_id FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR NO KEY UPDATE",
                &[&lease.env, &root],
            )?;
        }
        let epoch: i64 = lease.lease_epoch.parse()?;
        let reply: Value = tx
            .query_one(
                "SELECT public.pq_end_attempt($1,$2,$3,$4,$5,$6,$7,true)",
                &[
                    &lease.env,
                    &lease.job_id,
                    &lease.owner_id,
                    &lease.attempt_id,
                    &epoch,
                    &action,
                    &code,
                ],
            )?
            .try_get(0)?;
        if reply["outcome"] == "fenced" {
            // The queue may still acknowledge exit for this old attempt.
            // Commit that acknowledgement without touching the chain.
            tx.commit()?;
            Counters::bump(&self.counters.fenced);
            self.transition(lease, "running", "fenced", Some("failure_fenced".into()));
            return Ok(Outcome::Fenced);
        }
        let state = reply["outcome"]
            .as_str()
            .ok_or_else(|| anyhow!("math_failure_reply"))?
            .to_owned();
        anyhow::ensure!(
            matches!(state.as_str(), "dead" | "retry_wait" | "parked") && reply["state"] == state,
            "math_failure_reply"
        );
        let code = reply["last_error_code"]
            .as_str()
            .ok_or_else(|| anyhow!("math_failure_without_reason"))?
            .to_owned();
        if let Some(root) = root {
            store::record_failure(&mut tx, &lease.env, root, &code)?;
            if state == "dead" {
                // Retention can delete a resultless successor as soon as the
                // queue commit is visible. Keep its identity on the chain.
                store::end_chain(
                    &mut tx,
                    &lease.env,
                    root,
                    ChainEnd::Stopped,
                    &format!("job {} is dead: {code}", lease.job_id),
                )?;
            }
        }
        if let Err(err) = tx.commit() {
            if err.as_db_error().is_some() {
                return Err(err.into());
            }
            // Read after the committing transaction releases its queue row.
            // Its reason committed with the attempt or neither write landed.
            let wait = self.settle_wait;
            let settled = self
                .db()
                .and_then(|db| store::settle_attempt(db, lease, wait, &state, Some(&code)));
            if !matches!(settled, Ok(Settled::Committed)) {
                self.transition(
                    lease,
                    "running",
                    "uncertain",
                    Some("failure_commit_unconfirmed".into()),
                );
                return Ok(Outcome::Uncertain);
            }
        }
        Counters::bump(&self.counters.failed);
        self.transition(lease, "running", &state, Some(code.clone()));
        if state == "dead"
            && let Err(e) = self.sweep_ended_chains()
        {
            line(&format!(
                "ended-chain sweep failed; the next reap tick sweeps again: {}",
                described(&e)
            ));
        }
        Ok(Outcome::Failed { code, state })
    }

    /// Atomic `routing_settle('fail_attempt_and_chain')` failure handler for
    /// migration 000061 (`math_routing_heads`). Classifies the error purely in
    /// Rust (`routing_policy::classify_failure`) and ends the attempt + updates
    /// the chain + bumps head revision in one transaction.
    fn try_routing_head_failure(
        &mut self,
        lease: &Lease,
        ctx: Option<&JobContext>,
        failure: &StepFailure,
        rh: &RoutingHeadsConfig,
    ) -> Result<Outcome> {
        let _phase = phase::enter(phase::Phase::Write);
        let code = failure.checked_code();
        let class = routing_policy::classify_failure(&code);
        let end_action = if failure.permanent
            || matches!(class, routing_policy::FailureClass::SourceSuperseded)
        {
            "permanent"
        } else {
            "retry"
        };
        let (zid, chain_key, root) = if let Some(c) = ctx {
            (c.zid, c.chain_key.as_str().to_owned(), c.root_job_id)
        } else {
            let row = self.db()?.query_opt(
                "SELECT c.zid, c.chain_key, c.root_job_id \
                 FROM public.math_job_admissions a \
                 JOIN public.math_job_chains c ON c.env = a.env AND c.root_job_id = a.root_job_id \
                 WHERE a.env = $1 AND a.job_id = $2",
                &[&lease.env, &lease.job_id],
            )?;
            let Some(row) = row else {
                return self.fail_in_chain(lease, None, failure);
            };
            (row.try_get(0)?, row.try_get(1)?, row.try_get(2)?)
        };
        let epoch = lease.epoch()?;
        let Some(head) = store::read_routing_head(self.db()?, &lease.env, zid, &chain_key)? else {
            return Ok(Outcome::Fenced);
        };
        let chain_row = self.db()?.query_opt(
            "SELECT state, last_failure_reason FROM public.math_job_chains \
             WHERE env = $1 AND root_job_id = $2",
            &[&lease.env, &root],
        )?;
        let Some(chain_row) = chain_row else {
            return Ok(Outcome::Fenced);
        };
        let chain_state: String = chain_row.try_get(0)?;
        let chain_failure: Option<String> = chain_row.try_get(1)?;
        let (target_state, target_state_reason, target_failure_reason) = if chain_state == "active"
        {
            match class {
                routing_policy::FailureClass::SourceSuperseded => (
                    Some("superseded"),
                    Some(routing_policy::SOURCE_SUPERSEDED.to_owned()),
                    None,
                ),
                routing_policy::FailureClass::Lost { record_reason } => (
                    Some("stopped"),
                    Some(format!("job {} is dead: {code}", lease.job_id)),
                    record_reason.then(|| code.clone()),
                ),
                routing_policy::FailureClass::Permanent => (
                    Some("stopped"),
                    Some(format!("job {} is dead: {code}", lease.job_id)),
                    Some(code.clone()),
                ),
            }
        } else {
            (None, None, None)
        };
        let mut tx = self
            .db()?
            .build_transaction()
            .isolation_level(postgres::IsolationLevel::ReadCommitted)
            .start()?;
        tx.batch_execute(store::BOUNDS)?;
        tx.batch_execute("SET LOCAL lock_timeout='400ms'")?;
        let reply = store::call_routing_settle(
            &mut tx,
            &RoutingSettleParams {
                env: &lease.env,
                zid,
                chain_key: &chain_key,
                expected_revision: head.revision,
                build_rank: rh.build_rank,
                build_digest: &rh.code_digest,
                action: "fail_attempt_and_chain",
                root_job_id: Some(root),
                job_id: Some(lease.job_id),
                expected_chain_state: Some(&chain_state),
                expected_chain_failure: chain_failure.as_deref(),
                expected_job_state: None,
                expected_job_version: None,
                expected_mgmt_version: None,
                expected_attempt_id: None,
                expected_error_code: None,
                expected_has_attempts: None,
                owner: Some(lease.owner_id),
                attempt: Some(lease.attempt_id),
                lease_epoch: Some(epoch),
                end_action: Some(end_action),
                end_error: Some(&code),
                target_chain_state: target_state,
                target_state_reason: target_state_reason.as_deref(),
                target_failure_reason: target_failure_reason.as_deref(),
                advance_fence: false,
            },
        )?;
        match reply["outcome"].as_str() {
            Some("ok") => {
                let qstate = reply["queue"]["state"]
                    .as_str()
                    .or(reply["queue"]["outcome"].as_str())
                    .unwrap_or("dead")
                    .to_owned();
                if let Err(err) = tx.commit() {
                    if err.as_db_error().is_some() {
                        return Err(err.into());
                    }
                    let wait = self.settle_wait;
                    let settled = self.db().and_then(|db| {
                        store::settle_attempt(db, lease, wait, &qstate, Some(&code))
                    });
                    if !matches!(settled, Ok(Settled::Committed)) {
                        self.transition(
                            lease,
                            "running",
                            "uncertain",
                            Some("failure_commit_unconfirmed".into()),
                        );
                        return Ok(Outcome::Uncertain);
                    }
                }
                Counters::bump(&self.counters.failed);
                self.transition(lease, "running", &qstate, Some(code.clone()));
                Ok(Outcome::Failed {
                    code,
                    state: qstate,
                })
            }
            Some("fenced") => {
                // Commit so pq_end_attempt's process_exit_confirmed_at persists!
                let _ = tx.commit();
                Counters::bump(&self.counters.fenced);
                self.transition(lease, "running", "fenced", Some("failure_fenced".into()));
                Ok(Outcome::Fenced)
            }
            Some("build_fenced" | "same_rank_digest_conflict" | "job_missing") => {
                tx.rollback()?;
                Counters::bump(&self.counters.fenced);
                self.transition(lease, "running", "fenced", Some("failure_fenced".into()));
                Ok(Outcome::Fenced)
            }
            other => {
                let label = other.unwrap_or("conflict").to_owned();
                tx.rollback()?;
                Err(anyhow!("routing_settle_retryable {label}"))
            }
        }
    }

    /// Stops every active chain that has a dead job, with the reason, and
    /// cancels its queued jobs. Read from the queue's state each time, so a
    /// chain is stopped even when the worker that saw its job die is gone.
    pub fn sweep_dead_chains(&mut self) -> Result<usize> {
        if let Some(rh) = self.routing_heads.clone() {
            return self.sweep_dead_routing_chains(&rh);
        }
        let env = self.env().to_owned();
        let dead = store::active_chains_with_a_dead_job(self.db()?, &env)?;
        let mut stopped = 0;
        for (root, job) in dead {
            let view = self
                .rpc
                .committed("pd_job_view", &[json!(env), json!(job.to_string())])
                .unwrap_or(Value::Null);
            let code = view["last_error_code"].as_str().unwrap_or("dead");
            let reason = format!("job {job} is dead: {code}");
            if self.end_chain(root, ChainEnd::Stopped, &reason)? {
                stopped += 1;
            }
        }
        Ok(stopped)
    }

    /// Ends an active chain (stopped or superseded) with its reason, then
    /// cancels its jobs that have not started. The chain's state changes
    /// first, so the claim (which takes only an active chain's job) never
    /// starts one of them even if a cancel fails. Returns whether this call
    /// ended it.
    pub fn end_chain(&mut self, root: Uuid, end: ChainEnd, reason: &str) -> Result<bool> {
        let env = self.env().to_owned();
        let ended = store::end_chain(self.db()?, &env, root, end, reason)?;
        // A cancel that fails here is not retried here: the ended-chain sweep
        // of every reap tick finds the job again. Nor are the others tried
        // when it is the database that failed.
        let jobs = store::unstarted_jobs(self.db()?, &env, root)?;
        let mut failed = None;
        for job in jobs {
            if let Err(e) = self.cancel(&env, job) {
                let why = described(&e);
                line(&format!(
                    "job {job} of chain {root} not cancelled yet: {why}"
                ));
                if of_the_database(&e).is_some() {
                    failed = Some(e);
                    break;
                }
            }
        }
        if ended {
            line(&format!(
                "chain {root} {}: {reason}",
                match end {
                    ChainEnd::Stopped => "stopped",
                    ChainEnd::Superseded => "superseded",
                }
            ));
        }
        failed.map_or(Ok(ended), Err)
    }

    /// Every job of an ended chain (stopped or superseded) still queued or
    /// waiting to retry is cancelled, read from Postgres each time: so a
    /// chain's end is completed even when a cancel failed or the process
    /// that ended it stopped before its cancels. One cancel that fails is
    /// logged and the sweep goes on, unless it is the database that failed:
    /// then the sweep ends with that error. Returns how many it cancelled.
    pub fn sweep_ended_chains(&mut self) -> Result<usize> {
        if let Some(rh) = self.routing_heads.clone() {
            return self.sweep_ended_routing_chains(&rh);
        }
        let env = self.env().to_owned();
        let jobs = store::ended_chains_with_unstarted_jobs(self.db()?, &env)?;
        let mut cancelled = 0;
        for (root, job) in jobs {
            match self.cancel(&env, job) {
                Ok(true) => cancelled += 1,
                Ok(false) => {}
                Err(e) => {
                    let why = described(&e);
                    line(&format!(
                        "job {job} of ended chain {root} not cancelled yet: {why}"
                    ));
                    if of_the_database(&e).is_some() {
                        return Err(e);
                    }
                }
            }
        }
        Ok(cancelled)
    }

    fn reap_routing_weights(&mut self, rh: &RoutingHeadsConfig) -> Result<usize> {
        let env = self.env().to_owned();
        let reaped = store::reap_routing_weights_jobs(self.db()?, &env, 100)?;
        for (what, swept) in [
            ("dead-chain", self.sweep_dead_routing_chains(rh)),
            ("ended-chain", self.sweep_ended_routing_chains(rh)),
        ] {
            if let Err(e) = swept {
                if of_the_database(&e).is_some() {
                    return Err(e);
                }
                line(&format!("{what} sweep failed: {}", described(&e)));
            }
        }
        Ok(reaped)
    }

    fn sweep_dead_routing_chains(&mut self, rh: &RoutingHeadsConfig) -> Result<usize> {
        let env = self.env().to_owned();
        let active_dead = store::active_routing_chains_with_terminal_tail(self.db()?, &env)?;
        let mut settled = 0usize;
        for (zid, chain_key, root, job_id) in active_dead {
            let Some(head) = store::read_routing_head(self.db()?, &env, zid, &chain_key)? else {
                continue;
            };
            let Some(obs) = store::observe_job_via_pd_view(self.db()?, &env, job_id)? else {
                continue;
            };
            if obs.state != "dead" && obs.state != "cancelled" {
                continue;
            }
            let code = obs.error_code.as_deref().unwrap_or("dead");
            let (target_state, target_state_reason, target_failure_reason): (
                &str,
                String,
                Option<String>,
            ) = if obs.state == "cancelled" {
                ("stopped", format!("job {job_id} is cancelled"), None)
            } else if matches!(
                routing_policy::classify_failure(code),
                routing_policy::FailureClass::SourceSuperseded
            ) {
                (
                    "superseded",
                    routing_policy::SOURCE_SUPERSEDED.to_owned(),
                    None,
                )
            } else {
                ("stopped", format!("job {job_id} is dead: {code}"), None)
            };
            let mut tx = self
                .db()?
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::ReadCommitted)
                .start()?;
            tx.batch_execute(store::BOUNDS)?;
            let reply = store::call_routing_settle(
                &mut tx,
                &RoutingSettleParams {
                    env: &env,
                    zid,
                    chain_key: &chain_key,
                    expected_revision: head.revision,
                    build_rank: rh.build_rank,
                    build_digest: &rh.code_digest,
                    action: "settle_chain",
                    root_job_id: Some(root),
                    job_id: Some(job_id),
                    expected_chain_state: Some("active"),
                    expected_chain_failure: None,
                    expected_job_state: Some(&obs.state),
                    expected_job_version: Some(obs.version),
                    expected_mgmt_version: Some(obs.mgmt_version),
                    expected_attempt_id: obs.attempt_id,
                    expected_error_code: obs.error_code.as_deref(),
                    expected_has_attempts: Some(obs.has_attempts),
                    owner: None,
                    attempt: None,
                    lease_epoch: None,
                    end_action: None,
                    end_error: None,
                    target_chain_state: Some(target_state),
                    target_state_reason: Some(&target_state_reason),
                    target_failure_reason: target_failure_reason.as_deref(),
                    advance_fence: false,
                },
            )?;
            if reply["outcome"] == "ok" {
                tx.commit()?;
                settled += 1;
            } else {
                tx.rollback()?;
            }
        }
        Ok(settled)
    }

    fn sweep_ended_routing_chains(&mut self, rh: &RoutingHeadsConfig) -> Result<usize> {
        let env = self.env().to_owned();
        let queued = store::ended_routing_chains_queued_jobs(self.db()?, &env)?;
        let mut cancelled = 0usize;
        for store::EndedQueuedJob {
            zid,
            chain_key,
            root_job_id: root,
            job_id,
            chain_state,
            chain_failure,
        } in queued
        {
            let Some(head) = store::read_routing_head(self.db()?, &env, zid, &chain_key)? else {
                continue;
            };
            let Some(obs) = store::observe_job_via_pd_view(self.db()?, &env, job_id)? else {
                continue;
            };
            if (obs.state != "queued" && obs.state != "retry_wait") || obs.has_attempts {
                continue;
            }
            let mut tx = self
                .db()?
                .build_transaction()
                .isolation_level(postgres::IsolationLevel::ReadCommitted)
                .start()?;
            tx.batch_execute(store::BOUNDS)?;
            let reply = store::call_routing_settle(
                &mut tx,
                &RoutingSettleParams {
                    env: &env,
                    zid,
                    chain_key: &chain_key,
                    expected_revision: head.revision,
                    build_rank: rh.build_rank,
                    build_digest: &rh.code_digest,
                    action: "cancel_unstarted_and_supersede",
                    root_job_id: Some(root),
                    job_id: Some(job_id),
                    expected_chain_state: Some(&chain_state),
                    expected_chain_failure: chain_failure.as_deref(),
                    expected_job_state: Some(&obs.state),
                    expected_job_version: Some(obs.version),
                    expected_mgmt_version: Some(obs.mgmt_version),
                    expected_attempt_id: obs.attempt_id,
                    expected_error_code: obs.error_code.as_deref(),
                    expected_has_attempts: Some(obs.has_attempts),
                    owner: None,
                    attempt: None,
                    lease_epoch: None,
                    end_action: None,
                    end_error: None,
                    target_chain_state: None,
                    target_state_reason: None,
                    target_failure_reason: None,
                    advance_fence: false,
                },
            )?;
            if reply["outcome"] == "ok" {
                tx.commit()?;
                cancelled += 1;
            } else {
                tx.rollback()?;
            }
        }
        Ok(cancelled)
    }

    /// Cancels one job through the queue (`pq_cancel` with the job's current
    /// management version), retrying a version that moved. True when this
    /// call cancelled it.
    fn cancel(&mut self, env: &str, job: Uuid) -> Result<bool> {
        if !store::prune::cancel_job(self.db()?, env, job)? {
            return Ok(false);
        }
        let owner = self.owner.to_string();
        scope::after_terminal(
            &mut self.rpc,
            &self.counters,
            &owner,
            env,
            &job.to_string(),
            "cancelled",
        );
        Ok(true)
    }

    /// One reaper pass over class `math_compute`, then the dead-chain sweep
    /// and the ended-chain sweep. Each runs even when one before it failed
    /// (its failure is logged), unless it is the database that failed: then
    /// the tick ends there with that error. Else the reaper's count or error is
    /// returned.
    pub fn reap(&mut self) -> Result<usize> {
        if let Some(rh) = self.routing_heads.clone() {
            return self.reap_routing_weights(&rh);
        }
        let owner = self.owner.to_string();
        let reaped = self.reaper.tick(
            &mut self.rpc,
            WorkerClass::MathCompute.name(),
            &owner,
            &self.counters,
        );
        // The database's own failure ends the tick: the next one sweeps.
        if let Err(e) = &reaped
            && of_the_database(e).is_some()
        {
            return reaped;
        }
        for (what, swept) in [
            ("dead-chain", Self::sweep_dead_chains as fn(&mut Self) -> _),
            ("ended-chain", Self::sweep_ended_chains),
        ] {
            let swept: Result<usize> = swept(self);
            if let Err(e) = swept {
                if of_the_database(&e).is_some() {
                    return Err(e.context(format!("{what} sweep")));
                }
                line(&format!("{what} sweep failed: {}", described(&e)));
            }
        }
        reaped
    }
}

pub const EXIT_CONFIG: i32 = 2;
pub const EXIT_CONTRACT: i32 = 3;
/// A step ran past its maximum and its thread could not be stopped: its
/// attempt was ended, and the process exits so the thread ends with it; the
/// supervisor starts a fresh worker.
pub const EXIT_STEP_ABANDONED: i32 = 4;

/// What one program runs on the worker's loop.
pub trait Program {
    /// Its steps, one per kind it runs (built again after a start that could
    /// not reach the database). A configured kind without one is refused.
    fn steps(&self) -> Steps;
    /// Reads the settings of its admission, once, after the worker started;
    /// an error ends the process as a refused configuration.
    fn configure(&mut self, cfg: &Config) -> Result<()>;
    /// One admission pass, run before every claim: so a chain whose job has
    /// just finished is looked at again before the loop sleeps. It waits
    /// after each piece of its database work through `pace`, those that failed
    /// included. An error is the database's: the loop logs it once and waits
    /// longer each time.
    fn admit(&mut self, worker: &mut Worker, pace: &mut Pace) -> Result<()>;
    /// What runs after each job's committed success, if anything.
    fn after_commit(&mut self) -> Option<AfterCommit> {
        None
    }
    /// Bounded post-commit or idle-turn retention work on the worker's own
    /// connection, using an independent `Pace`. Returns `true` when more
    /// retention work remains immediately on an idle turn (so the loop paces
    /// via `retain_pace` rather than sleeping the full poll interval). Never
    /// alters the outcome of any completed job.
    fn retain(
        &mut self,
        _worker: &mut Worker,
        _pace: &mut Pace,
        _just_succeeded: Option<i32>,
    ) -> bool {
        false
    }
}

/// What an admission pass could not do, by what it was about, so that a
/// failure that lasts is one line in the log and not one per pass. It is for
/// the log only: every pass tries what is due.
#[derive(Debug, Default)]
pub struct Said(BTreeMap<String, String>);

impl Said {
    /// The failures of this pass that were not the same in the last one, as
    /// (about, why). One that is gone is forgotten.
    pub fn new_ones(&mut self, failed: Vec<(String, String)>) -> Vec<(String, String)> {
        let now: BTreeMap<String, String> = failed.into_iter().collect();
        let new = now
            .iter()
            .filter(|(about, why)| self.0.get(*about) != Some(why))
            .map(|(about, why)| (about.clone(), why.clone()))
            .collect();
        self.0 = now;
        new
    }
}

/// Quiet-conversation recheck interval once every listed conversation has
/// reported clean on idle passes.
const QUIET_RECHECK_INTERVAL: Duration = Duration::from_secs(600);

/// `polis-jobs`' program: the steps given, admitted by `admission::pass` for
/// the listed conversations, with bounded post-commit and quiet-conversation
/// retention governed by `POLIS_JOBS_MATH_KEEP_RESULTS`.
pub struct Built {
    steps: fn() -> Steps,
    settings: Option<due::MathSettings>,
    keep: KeepResults,
    contention: admission::Contention,
    retention: retention::exec::RetentionState,
    said: Said,
}

impl Built {
    /// The program with its settings given, for a caller that does not read
    /// them from the environment (`Program::configure`); retention defaults to
    /// `KeepResults::All` unless set via [`Self::with_keep`] or `configure`.
    pub fn with(steps: fn() -> Steps, settings: Option<due::MathSettings>) -> Self {
        Self::with_keep(steps, settings, KeepResults::All)
    }

    /// Like [`Self::with`], specifying the `KeepResults` retention policy.
    pub fn with_keep(
        steps: fn() -> Steps,
        settings: Option<due::MathSettings>,
        keep: KeepResults,
    ) -> Self {
        Self {
            steps,
            settings,
            keep,
            contention: admission::Contention::default(),
            retention: retention::exec::RetentionState::default(),
            said: Said::default(),
        }
    }

    /// Current process-local retention scheduler state (for tests).
    pub fn retention_state(&self) -> &retention::exec::RetentionState {
        &self.retention
    }

    /// Runs one bounded retention turn (either post-commit for `Some(zid)` or
    /// one quiet idle turn for `None`), returning whether the caller should
    /// bypass the ordinary poll delay on the next turn.
    pub fn retain_turn(
        &mut self,
        worker: &mut Worker,
        pace: &mut Pace,
        just_succeeded: Option<i32>,
    ) -> bool {
        <Self as Program>::retain(self, worker, pace, just_succeeded)
    }

    fn run_one_retain(
        &mut self,
        worker: &mut Worker,
        pace: &mut Pace,
        env: &str,
        label: &str,
        zid: i32,
        policy: retention::exec::PassPolicy,
    ) -> (Option<retention::exec::PassReport>, bool) {
        match worker.retain_pass(env, label, zid, policy, &mut self.retention, pace) {
            Ok((rep, go_on)) => {
                if let Some((job_id, ref code)) = rep.stopped_on_refusal
                    && self.retention.said_refused_jobs.insert(job_id)
                {
                    line(&format!(
                        "retention conv={zid} stopped on job {job_id}: {code}"
                    ));
                }
                for digest in &self.retention.refused_digests {
                    if self.retention.said_refused_digests.insert(digest.clone()) {
                        line(&format!(
                            "retention conv={zid} skipped refused input {digest}"
                        ));
                    }
                }
                if !matches!(
                    rep.outcome,
                    retention::exec::PassOutcome::Disabled | retention::exec::PassOutcome::NoChains
                ) {
                    line(&rep.summary_line());
                }
                (Some(rep), go_on)
            }
            Err(e) => {
                line(&format!(
                    "retention conv={zid} pass failed (job outcome unaffected): {}",
                    described(&e)
                ));
                (None, true)
            }
        }
    }
}

impl Program for Built {
    fn steps(&self) -> Steps {
        (self.steps)()
    }

    /// The listed conversations, served math label, and retention policy: an
    /// unset or empty conversation list admits nothing.
    fn configure(&mut self, cfg: &Config) -> Result<()> {
        let settings = due::MathSettings::from_env(&cfg.env, |k| std::env::var(k).ok())?;
        self.keep = cfg.math_keep_results;
        line(&format!(
            "admitting {} listed conversation(s) under label {:?} (keep_results={})",
            settings.conversations.len(),
            settings.math_env,
            self.keep
        ));
        self.settings = Some(settings);
        Ok(())
    }

    fn admit(&mut self, worker: &mut Worker, pace: &mut Pace) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .ok_or_else(|| anyhow!("math_settings_missing"))?;
        let report = worker.admit_paced_with_contention(settings, pace, &mut self.contention);
        // What failed, also when the pass itself did.
        for (about, e) in self.said.new_ones(pace.failing()) {
            line(&format!("admission of {about} failed this pass: {e}"));
        }
        let report = report?;
        for a in report.admitted() {
            line(&format!(
                "admitted {} job {} for conversation {} tick {}",
                a.kind.name(),
                a.job_id,
                a.zid,
                a.math_tick
            ));
        }
        for acted in &report.acted {
            if let admission::Outcome::Deferred(r) = &acted.outcome {
                line(&format!(
                    "deferred {} for conversation {} tick {}: {}",
                    acted.kind.name(),
                    r.zid,
                    r.math_tick,
                    r.reason
                ));
            }
        }
        for (kind, r) in report.refused() {
            line(&format!(
                "refused {} for conversation {} tick {}: {}",
                kind.name(),
                r.zid,
                r.math_tick,
                r.reason
            ));
        }
        if let Some(why) = report.database {
            bail!("the database: {why}");
        }
        Ok(())
    }

    fn retain(
        &mut self,
        worker: &mut Worker,
        pace: &mut Pace,
        just_succeeded: Option<i32>,
    ) -> bool {
        if self.keep == KeepResults::All {
            return false;
        }
        let Some(settings) = self.settings.clone() else {
            return false;
        };
        if settings.conversations.is_empty() {
            return false;
        }
        let listed: BTreeSet<i32> = settings.conversations.iter().copied().collect();
        let policy = retention::exec::PassPolicy::new(self.keep);

        if let Some(zid) = just_succeeded {
            if listed.contains(&zid) {
                self.retention.quiet_clean.remove(&zid);
                self.retention.quiet_checked_at = None;
                self.retention.busy_skipped.remove(&zid);
                let (_, go_on) = self.run_one_retain(
                    worker,
                    pace,
                    &settings.env,
                    &settings.math_env,
                    zid,
                    policy,
                );
                if !go_on {
                    self.retention.arm_recheck_if_all_clean(&listed);
                    return false;
                }
            }
            if let Some(owed_zid) = self.retention.pop_owed(&listed, Some(zid)) {
                let _ = self.run_one_retain(
                    worker,
                    pace,
                    &settings.env,
                    &settings.math_env,
                    owed_zid,
                    policy,
                );
            }
            // Arm quiet recheck timer when success passes leave all listed
            // conversations clean so future rechecks are never disabled.
            self.retention.arm_recheck_if_all_clean(&listed);
            return false;
        }

        // Idle turn: give quiet listed conversations bounded recovery passes
        // without requiring another math job success, rotating past any busy
        // conversation before backing off to the ordinary poll interval.
        let Some(zid) = self.retention.next_quiet(&listed, QUIET_RECHECK_INTERVAL) else {
            self.retention.arm_recheck_if_all_clean(&listed);
            return false;
        };
        let (rep, go_on) =
            self.run_one_retain(worker, pace, &settings.env, &settings.math_env, zid, policy);
        if !go_on {
            return false;
        }
        if rep
            .as_ref()
            .is_none_or(|r| matches!(r.outcome, retention::exec::PassOutcome::NoPlan(_)))
        {
            return false;
        }
        if self.retention.arm_recheck_if_all_clean(&listed) {
            return false;
        }
        if rep
            .as_ref()
            .is_some_and(|r| matches!(r.outcome, retention::exec::PassOutcome::LockHeld { .. }))
        {
            if self.retention.has_non_busy_quiet_work(&listed) {
                return true;
            }
            self.retention.busy_skipped.clear();
            return false;
        }
        if rep.as_ref().is_some_and(|r| r.more_work()) {
            return true;
        }
        if self.retention.has_non_busy_quiet_work(&listed) {
            return true;
        }
        self.retention.busy_skipped.clear();
        false
    }
}

/// Runs the math mode of `polis-jobs` until SIGTERM or SIGINT; returns the
/// exit code.
pub fn run(cfg: Config, steps: fn() -> Steps) -> i32 {
    run_program(cfg, &mut Built::with(steps, None))
}

/// What the loop asks before each turn and each quarter second of a wait:
/// whether the process is to stop.
pub type Stop = Arc<dyn Fn() -> bool + Send + Sync>;

/// Waits `wait`, or until `stop`. Whether to go on.
fn sleep_unless(stop: &Stop, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    while !stop() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(250)));
    }
    false
}

/// Runs one program's loop (`drive`) until SIGTERM or SIGINT; returns the
/// exit code.
pub fn run_program(cfg: Config, program: &mut dyn Program) -> i32 {
    shutdown::install();
    line(&format!(
        "starting env={} class={} kinds={} keep_results={} transport={} dsn={}",
        cfg.env,
        cfg.worker_class.name(),
        cfg.math_kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(","),
        cfg.math_keep_results,
        cfg.transport.name(),
        cfg.redacted_dsn()
    ));
    let stop: Stop = Arc::new(shutdown::requested);
    let mut trouble = Trouble::new(cfg.poll);
    let mut worker = loop {
        if stop() {
            return 0;
        }
        match start(&cfg, program.steps()) {
            Ok(w) => break w,
            Err(StartError::Config(e)) => {
                line(&format!("config refused: {e}"));
                return EXIT_CONFIG;
            }
            Err(StartError::Contract(e)) => {
                line(&format!("contract missing: {e}"));
                return EXIT_CONTRACT;
            }
            Err(StartError::Unreachable(e)) => {
                let (wait, lines) =
                    trouble.more(vec![format!("database unreachable at start: {e}")]);
                for text in lines {
                    line(&text);
                }
                sleep_unless(&stop, wait);
            }
        }
    };
    line(&format!("started owner={}", worker.owner()));
    if let Err(e) = program.configure(&cfg) {
        line(&format!("config refused: {e:#}"));
        return EXIT_CONFIG;
    }
    if let Some(hook) = program.after_commit() {
        worker.after_commit(hook);
    }
    drive(&cfg, &mut worker, program, &stop)
}

/// How long to wait after the database failed once more; logs what is new.
fn longer(trouble: &mut Trouble, errors: Vec<String>) -> Duration {
    let (wait, lines) = trouble.more(errors);
    for text in lines {
        line(&text);
    }
    wait
}

/// The loop over a started worker and a configured program, until `stop`;
/// returns the exit code. Each turn: the reaper and the sweeps when due, one
/// admission pass, one claimed job. After each piece of database work it waits
/// as the pace says (`pace`), and then, with nothing to run, the rest of the
/// poll interval. After each failure of the database, the admission's before a
/// job is claimed, it waits longer each time.
pub fn drive(cfg: &Config, worker: &mut Worker, program: &mut dyn Program, stop: &Stop) -> i32 {
    let sleeper = stop.clone();
    let mut pace = Pace::new(
        cfg.math_pace,
        Box::new(move |wait| sleep_unless(&sleeper, wait)),
    );
    let retain_sleeper = stop.clone();
    let mut retain_pace = Pace::new(
        cfg.math_pace,
        Box::new(move |wait| sleep_unless(&retain_sleeper, wait)),
    )
    .with_bounds(retention::exec::RETAIN_PASS_LIMIT, pace::FIRST_ASIDE);
    let mut trouble = Trouble::new(cfg.poll);
    let mut next_reap = Instant::now();
    while !stop() {
        let mut errors = vec![];
        if Instant::now() >= next_reap {
            next_reap = Instant::now() + cfg.reap_interval;
            let started = Instant::now();
            if let Err(e) = worker.reap() {
                errors.push(format!("reap failed: {}", described(&e)));
            }
            if !pace.after(started.elapsed()) {
                break;
            }
        }
        if let Err(e) = program.admit(worker, &mut pace) {
            errors.push(format!("admission pass failed: {}", described(&e)));
        }
        if stop() {
            break;
        }
        let failed = !errors.is_empty();
        if failed && !pace.wait(longer(&mut trouble, std::mem::take(&mut errors))) {
            break;
        }
        let (started, computed) = (Instant::now(), worker.computing());
        let passed = worker.pass();
        if worker.abandoned_steps() > 0 {
            line("a step was left running past its maximum; exiting so its thread ends");
            return EXIT_STEP_ABANDONED;
        }
        let spent = started
            .elapsed()
            .saturating_sub(worker.computing() - computed);
        let mut wait = pace.wait_for(spent);
        let just_succeeded = worker.take_succeeded_math_zid();
        let mut idle_needs_retain = false;
        match passed {
            Ok(Pass::Ran { .. }) => {}
            Ok(Pass::Idle) if worker.more_to_park => {}
            Ok(Pass::Idle) => idle_needs_retain = errors.is_empty(),
            Err(e) => errors.push(format!("pass failed: {}", described(&e))),
        }
        let mut more_retain = false;
        if idle_needs_retain && !stop() {
            more_retain = program.retain(worker, &mut retain_pace, None);
        }
        if idle_needs_retain && !more_retain {
            wait = wait.max(cfg.poll);
        }
        if !errors.is_empty() {
            wait = wait.max(longer(&mut trouble, errors));
        } else if !failed && let Some(text) = trouble.over() {
            line(&text);
        }
        if !pace.wait(wait) {
            break;
        }
        if let Some(zid) = just_succeeded
            && !stop()
        {
            program.retain(worker, &mut retain_pace, Some(zid));
        }
    }
    line("stopped");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_a_closed_list_of_names() {
        for kind in MathKind::ALL {
            assert_eq!(MathKind::parse(kind.name()), Some(kind));
        }
        for name in [
            "",
            "math",
            "math_compute",
            "MATH_PCA",
            "math_pca ",
            "routing",
            "pca",
        ] {
            assert_eq!(MathKind::parse(name), None, "{name:?}");
        }
        assert_eq!(
            MathKind::names(),
            "math_pca, math_kmeans, math_repness, routing_weights"
        );
    }

    #[test]
    fn a_failure_code_outside_the_closed_form_is_recorded_as_a_plain_failure() {
        assert_eq!(
            StepFailure::retry("math_votes_unreadable").checked_code(),
            "math_votes_unreadable"
        );
        for bad in ["", "Bad", "has space", "9x", &"x".repeat(64)] {
            assert_eq!(
                StepFailure::retry(bad).checked_code(),
                "math_step_failed",
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_failure_that_lasts_is_said_once() {
        let failed = |why: &str| vec![("math_pca for conversation 3".to_owned(), why.to_owned())];
        let mut said = Said::default();
        assert_eq!(said.new_ones(failed("a")).len(), 1);
        assert_eq!(said.new_ones(failed("a")).len(), 0);
        assert_eq!(said.new_ones(failed("b")).len(), 1);
        assert_eq!(said.new_ones(vec![]).len(), 0);
        assert_eq!(said.new_ones(failed("b")).len(), 1);
    }

    /// The math mode's source: no child process, no journal, no file.
    #[test]
    fn the_math_worker_module_starts_no_process_and_opens_no_file_or_journal() {
        for (name, source) in [
            ("mod.rs", include_str!("mod.rs")),
            ("store.rs", include_str!("store.rs")),
            ("due.rs", include_str!("due.rs")),
            ("admission.rs", include_str!("admission.rs")),
            ("steps.rs", include_str!("steps.rs")),
            ("observe.rs", include_str!("observe.rs")),
            ("pace.rs", include_str!("pace.rs")),
            ("compare.rs", include_str!("../../math/compare.rs")),
        ] {
            // The test itself names what it forbids; read only the code above it.
            let code = source.split("#[cfg(test)]").next().unwrap_or(source);
            for forbidden in [
                concat!("std::", "process::Command"),
                concat!("process::", "Command"),
                concat!("Command", "::new"),
                concat!("journal", "::"),
                concat!("Jour", "nal"),
                concat!("std::", "fs"),
                concat!("File", "::"),
                concat!("child", "::"),
                concat!("work", "_dir"),
                concat!("journal", "_dir"),
            ] {
                assert!(!code.contains(forbidden), "{name} names {forbidden}");
            }
        }
    }
}
