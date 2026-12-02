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
//! One job at a time: claim, read the job's context, run its step with the
//! lease renewed by the existing heartbeat, then finish in one transaction
//! (`store::finish`). A failed attempt ends through `pq_end_attempt`; once
//! the queue reports the job dead, its chain is stopped with the reason and
//! the chain's queued jobs are cancelled. The worker's database work is on
//! its own connections, each transaction short and bounded, none held
//! across a step.
pub mod store;

use super::{
    config::{Config, WorkerClass},
    lease::Heartbeat,
    readiness::{self, Counters, Transition},
    reaper::Reaper,
    rpc::Rpc,
    scope, shutdown, task,
    transport::Connector,
};
use crate::Completion;
use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use store::{ChainEnd, Finish, JobContext, Lease, Output};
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

/// One kind's computation. Later pieces implement it (the PCA, k-means,
/// representativeness and routing-weight steps). A step is told its job's
/// context, including the admission manifest, and decides what it reads
/// from that manifest alone; it writes nothing itself: the worker stores
/// what it returns.
pub trait Step: Send + Sync {
    fn kind(&self) -> MathKind;
    fn run(&self, job: &JobContext) -> std::result::Result<Output, StepFailure>;
}

/// The steps a worker can run, one per kind.
#[derive(Default)]
pub struct Steps(BTreeMap<MathKind, Box<dyn Step>>);

impl Steps {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, step: Box<dyn Step>) -> Self {
        self.0.insert(step.kind(), step);
        self
    }

    /// The steps built into this binary. None yet: with the switch on, a
    /// worker refuses to start until the kinds it is given have steps.
    pub fn built() -> Self {
        Self::new()
    }

    fn get(&self, kind: MathKind) -> Option<&dyn Step> {
        self.0.get(&kind).map(|s| s.as_ref())
    }
}

fn line(message: &str) {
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
    /// The queue refused the finish (its outcome); nothing was written.
    Refused(String),
    /// The step failed; the attempt ended and the queue put the job in this
    /// state (`retry_wait`, `dead`, ...).
    Failed { code: String, state: String },
}

/// A running math worker: its configuration, its two connections (the queue
/// calls through `Rpc`, the math tables on `db`), its owner id and steps.
pub struct Worker {
    cfg: Config,
    connector: Arc<Connector>,
    rpc: Rpc,
    db: postgres::Client,
    owner: Uuid,
    kinds: Vec<MathKind>,
    steps: Steps,
    counters: Counters,
    reaper: Reaper,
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
    let mut db = connector
        .connect()
        .map_err(|e| StartError::Unreachable(e.to_string()))?;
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
    Ok(Worker {
        rpc: Rpc::new(connector.clone(), &cfg.env),
        connector,
        db,
        owner: Uuid::new_v4(),
        kinds: cfg.math_kinds.iter().copied().collect(),
        steps,
        counters: Counters::default(),
        reaper: Reaper::new(cfg.lease_seconds, cfg.reap_interval),
        cfg: cfg.clone(),
    })
}

impl Worker {
    pub fn owner(&self) -> Uuid {
        self.owner
    }

    fn env(&self) -> &str {
        &self.cfg.env
    }

    /// The worker's own connection to the math tables, reconnected after a
    /// connection error.
    fn db(&mut self) -> Result<&mut postgres::Client> {
        if self.db.is_closed() {
            self.db = self.connector.connect()?;
        }
        Ok(&mut self.db)
    }

    /// One claim over the priority lanes with the seven-argument `pq_claim`
    /// (class `math_compute`, the configured kinds). An uncertain claim is
    /// never reissued: its exact token is renewed, and if that fails it is
    /// left for its lease to end.
    pub fn claim(&mut self) -> Result<Option<Lease>> {
        let kinds: Vec<&str> = self.kinds.iter().map(|k| k.name()).collect();
        for priority in 0..=2i16 {
            let attempt = Uuid::new_v4();
            let args = [
                json!(self.cfg.env),
                json!(priority),
                json!(self.owner.to_string()),
                json!(attempt.to_string()),
                json!(self.cfg.lease_seconds),
                json!(WorkerClass::MathCompute.name()),
                json!(kinds),
            ];
            let reply = match self
                .rpc
                .call_typed("pq_claim", &crate::PQ_CLAIM_KINDS, &args)?
            {
                Completion::Committed(r) => r,
                Completion::Unknown(r) => {
                    if r["outcome"] != "owned" {
                        continue;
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
                            continue;
                        }
                    }
                }
            };
            match reply["outcome"].as_str() {
                Some("owned") => {
                    let lease = Lease::of_claim(&reply, self.owner)?;
                    anyhow::ensure!(lease.attempt_id == attempt, "claim reply attempt mismatch");
                    Counters::bump(&self.counters.claimed);
                    return Ok(Some(lease));
                }
                Some("none") => continue,
                other => anyhow::bail!("unexpected claim outcome {other:?}"),
            }
        }
        Ok(None)
    }

    /// Claim one job and run it.
    pub fn pass(&mut self) -> Result<Pass> {
        let Some(lease) = self.claim()? else {
            return Ok(Pass::Idle);
        };
        let job_id = lease.job_id;
        let outcome = self.run_claimed(&lease)?;
        Ok(Pass::Ran { job_id, outcome })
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
            Err(e) => {
                line(&format!("job {} context unreadable: {e}", lease.job_id));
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
        let ran = match self.steps.get(ctx.kind) {
            Some(step) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step.run(&ctx)))
                .unwrap_or_else(|_| Err(StepFailure::retry("math_step_panicked"))),
            None => Err(StepFailure::permanent("math_kind_without_step")),
        };
        if heartbeat.fenced() {
            heartbeat.stop();
            Counters::bump(&self.counters.fenced);
            self.transition(lease, "running", "fenced", Some("lease_lost".into()));
            return Ok(Outcome::Fenced);
        }
        let outcome = match ran {
            Ok(out) => {
                let finished = store::finish(self.db()?, lease, &ctx, &out);
                heartbeat.stop();
                match finished {
                    Ok(Finish::Succeeded { .. }) => self.succeeded(lease),
                    Ok(Finish::Uncertain) => self.resolve_uncertain(lease)?,
                    Ok(Finish::Fenced) => {
                        Counters::bump(&self.counters.fenced);
                        self.transition(lease, "running", "fenced", Some("finish_fenced".into()));
                        Outcome::Fenced
                    }
                    Ok(Finish::Refused(o)) => {
                        self.transition(lease, "running", "refused", Some(o.clone()));
                        Outcome::Refused(o)
                    }
                    Err(e) => {
                        line(&format!("job {} finish failed: {e}", lease.job_id));
                        return self.fail(
                            lease,
                            Some(&ctx),
                            &StepFailure::retry("math_finish_failed"),
                        );
                    }
                }
            }
            Err(failure) => {
                heartbeat.stop();
                return self.fail(lease, Some(&ctx), &failure);
            }
        };
        Ok(outcome)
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

    /// A finish whose COMMIT went unanswered: the result row is there if
    /// and only if it committed.
    fn resolve_uncertain(&mut self, lease: &Lease) -> Result<Outcome> {
        let env = lease.env.clone();
        let found = store::result(self.db()?, &env, lease.job_id)?;
        Ok(match found {
            Some(_) => self.succeeded(lease),
            None => {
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
        let code = failure.checked_code();
        let mut args = lease.identity();
        args.extend([
            json!(if failure.permanent {
                "permanent"
            } else {
                "retry"
            }),
            json!(code),
            json!(true),
        ]);
        let reply = task::terminal(&mut self.rpc, "pq_end_attempt", &args)?;
        let state = reply["state"]
            .as_str()
            .or(reply["outcome"].as_str())
            .unwrap_or("unknown")
            .to_owned();
        Counters::bump(&self.counters.failed);
        self.transition(lease, "running", &state, Some(code.clone()));
        if let Some(ctx) = ctx {
            let (env, root) = (ctx.env.clone(), ctx.root_job_id);
            if let Err(e) = store::record_failure(self.db()?, &env, root, &code) {
                line(&format!("chain {root} failure not recorded: {e}"));
            }
        }
        if state == "dead" {
            self.sweep_dead_chains()?;
        }
        Ok(Outcome::Failed { code, state })
    }

    /// Stops every active chain that has a dead job, with the reason, and
    /// cancels its queued jobs. Read from the queue's state each time, so a
    /// chain is stopped even when the worker that saw its job die is gone.
    pub fn sweep_dead_chains(&mut self) -> Result<usize> {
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
        let jobs = store::unstarted_jobs(self.db()?, &env, root)?;
        for job in jobs {
            self.cancel(&env, job)?;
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
        Ok(ended)
    }

    /// Cancels one job through the queue (`pq_cancel` with the job's current
    /// management version), retrying a version that moved.
    fn cancel(&mut self, env: &str, job: Uuid) -> Result<()> {
        for _ in 0..4 {
            let view = self
                .rpc
                .committed("pd_job_view", &[json!(env), json!(job.to_string())])?;
            if scope::TERMINAL.contains(&view["state"].as_str().unwrap_or_default()) {
                return Ok(());
            }
            let reply = self.rpc.committed(
                "pq_cancel",
                &[
                    json!(env),
                    json!(job.to_string()),
                    view["mgmt_version"].clone(),
                ],
            )?;
            match reply["outcome"].as_str() {
                Some("cancelled") => {
                    let owner = self.owner.to_string();
                    scope::after_terminal(
                        &mut self.rpc,
                        &self.counters,
                        &owner,
                        env,
                        &job.to_string(),
                        "cancelled",
                    );
                    return Ok(());
                }
                Some("terminal") => return Ok(()),
                _ => continue,
            }
        }
        Err(anyhow!("math_cancel_contended {job}"))
    }

    /// One reaper pass over class `math_compute`, then the dead-chain sweep.
    pub fn reap(&mut self) -> Result<usize> {
        let owner = self.owner.to_string();
        let n = self.reaper.tick(
            &mut self.rpc,
            WorkerClass::MathCompute.name(),
            &owner,
            &self.counters,
        )?;
        self.sweep_dead_chains()?;
        Ok(n)
    }
}

pub const EXIT_CONFIG: i32 = 2;
pub const EXIT_CONTRACT: i32 = 3;

/// Runs the math mode until SIGTERM or SIGINT; returns the exit code.
/// `steps` builds the worker's steps (again after a start that could not
/// reach the database).
pub fn run(cfg: Config, steps: fn() -> Steps) -> i32 {
    shutdown::install();
    line(&format!(
        "starting env={} class={} kinds={} transport={} dsn={}",
        cfg.env,
        cfg.worker_class.name(),
        cfg.math_kinds
            .iter()
            .map(|k| k.name())
            .collect::<Vec<_>>()
            .join(","),
        cfg.transport.name(),
        cfg.redacted_dsn()
    ));
    let mut worker = loop {
        if shutdown::requested() {
            return 0;
        }
        match start(&cfg, steps()) {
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
                line(&format!("database unreachable at start: {e}"));
                std::thread::sleep(cfg.poll);
            }
        }
    };
    line(&format!("started owner={}", worker.owner()));
    let mut next_reap = Instant::now();
    while !shutdown::requested() {
        if Instant::now() >= next_reap {
            next_reap = Instant::now() + cfg.reap_interval;
            if let Err(e) = worker.reap() {
                line(&format!("reap failed: {e}"));
            }
        }
        match worker.pass() {
            Ok(Pass::Ran { .. }) => continue,
            Ok(Pass::Idle) => {}
            Err(e) => line(&format!("pass failed: {e}")),
        }
        let until = Instant::now() + cfg.poll;
        while Instant::now() < until && !shutdown::requested() {
            std::thread::sleep(Duration::from_millis(250));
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

    /// The math mode's source: no child process, no journal, no file.
    #[test]
    fn the_math_worker_module_starts_no_process_and_opens_no_file_or_journal() {
        for (name, source) in [
            ("mod.rs", include_str!("mod.rs")),
            ("store.rs", include_str!("store.rs")),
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
