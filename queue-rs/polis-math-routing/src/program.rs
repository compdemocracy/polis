//! The routing weights program: the math worker's loop
//! (`polis_queue_adapter::jobs::math::run_program`) with the routing step and
//! routing's own admission, in a process of its own.
//!
//! It is a process of its own because `polis-jobs` cannot contain it (this
//! crate depends on that package), and so that a routing weights job never
//! waits behind a PCA job and a math step that hangs cannot stop it. Both
//! programs run class `math_compute`; each claims and admits only its own
//! kinds. The reaper and the two sweeps of ended chains are the class's, so
//! either program does them for both.
//!
//! Off by default: it starts only with its one switch
//! (`POLIS_JOBS_ROUTING_WORKER=1`), and without it ends before it reads any
//! other setting or opens any connection. The database, the transport, the
//! queue's environment, the lease and the poll interval are the settings of
//! `polis-jobs` under the same names; the class and the kind are not
//! settings here.
//!
//! After each job that committed as succeeded it sends one `NOTIFY` on the
//! draw crate's channel (`notify`), so that a program holding that chain's
//! scores reads the new ones at once.
use crate::admission::{self, Outcome, PassReport};
use crate::due::End;
use crate::read_pool::ReadPool;
use crate::settings::{ScoreSettings, rule_hex};
use crate::step::RoutingStep;
use crate::{CODE_DIGEST, KIND};
use anyhow::{Result, bail};
use polis_queue_adapter::jobs::config::{self, Config};
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::store::JobContext;
use polis_queue_adapter::jobs::math::{self, AfterCommit, Program, Said, Steps, Worker, line};
use polis_queue_adapter::jobs::transport::Connector;
use polis_queue_adapter::math::named;
use polis_routing_draw::chain::{ChainKey, NOTIFY_CHANNEL, Notice};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The one switch: only the exact string `1` turns the program on.
pub const ENV_SWITCH: &str = "POLIS_JOBS_ROUTING_WORKER";

/// What the environment says.
#[derive(Debug)]
pub enum Load {
    /// The switch is off: nothing is read or opened.
    Disabled,
    Ready(Box<Config>, ScoreSettings),
}

/// Reads the switch, then the worker's configuration and the routing
/// settings, from `get` (one variable). The configuration is `polis-jobs`'
/// own, for class `math_compute` and the one kind this program runs: the
/// variables that choose a class, its kinds and its stages are never read
/// from the environment here, so a value meant for another worker cannot
/// make this one claim another kind.
pub fn load(get: impl Fn(&str) -> Option<String>) -> Result<Load, String> {
    if get(ENV_SWITCH).as_deref() != Some("1") {
        return Ok(Load::Disabled);
    }
    let explicit_env = get("QUEUE_ENV")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "polis_jobs config refused: QUEUE_ENV is required for routing".to_owned())?;
    if let Some(math_env) = get("POLIS_MATH_QUEUE_ENV")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        && explicit_env == math_env
    {
        return Err(
            "polis_jobs config refused: QUEUE_ENV must differ from POLIS_MATH_QUEUE_ENV".to_owned(),
        );
    }
    let worker = config::load(|name| match name {
        "POLIS_JOBS_ENABLED" | "POLIS_JOBS_MATH_WORKER" => Some("1".into()),
        "POLIS_JOBS_WORKER_CLASS" => Some(config::WorkerClass::MathCompute.name().into()),
        "POLIS_JOBS_MATH_KINDS" => Some(KIND.name().into()),
        "POLIS_JOBS_STAGES" | "POLIS_JOBS_INPUT_BUNDLE" => None,
        "POLIS_JOBS_MATH_KEEP_RESULTS" => Some("all".into()),
        "QUEUE_ENV" => Some(explicit_env.clone()),
        _ => get(name),
    })
    .map_err(|e| e.to_string())?;
    let cfg = match worker {
        config::Load::Ready(cfg) => cfg,
        config::Load::Disabled => return Ok(Load::Disabled),
    };
    let settings = ScoreSettings::from_env(&cfg.env, get)
        .map_err(|e| format!("polis_jobs config refused: {e:#}"))?;
    Ok(Load::Ready(cfg, settings))
}

/// What became of the notices of this process's committed jobs. For its log
/// only: nothing reads them to decide anything.
#[derive(Debug, Default)]
pub struct Notices {
    pub sent: AtomicU64,
    /// Refused by the database, or its connection was lost.
    pub failed: AtomicU64,
    /// No payload a loader would read could be made, so none was sent.
    pub unmade: AtomicU64,
}

/// The notice of one job: the queue's environment, the conversation's
/// internal id and the chain key. No participant, no comment, no score. None
/// when no loader would read it (`Notice::payload`).
pub fn payload(job: &JobContext) -> Option<String> {
    Notice {
        env: job.env().to_owned(),
        zid: job.zid(),
        chain_key: ChainKey::parse_hex(job.chain_key().as_str())?,
    }
    .payload()
}

/// What runs after each committed success: one `NOTIFY`, a statement and a
/// transaction of its own on the worker's connection, whose session bounds
/// every statement and lock wait (`store::SESSION_OPTIONS`). The result is
/// already readable when it is sent, and it can fail without touching the
/// job: PostgreSQL refuses a notifying transaction when its notification
/// queue is full, which inside the finishing transaction would undo the
/// result. A notice that is not sent is one log line; the chain's next one,
/// or the read a loader makes whenever it connects, makes it good.
pub fn notify(counts: Arc<Notices>) -> AfterCommit {
    fn more(counter: &AtomicU64) -> u64 {
        counter.fetch_add(1, Ordering::Relaxed) + 1
    }
    Box::new(move |db, job| {
        let Some(payload) = payload(job) else {
            let n = more(&counts.unmade);
            line(&format!(
                "error: job {} notice not made: no loader would read it ({n} since start)",
                job.job_id()
            ));
            return;
        };
        match db.execute(
            "SELECT pg_catalog.pg_notify($1::text, $2::text)",
            &[&NOTIFY_CHANNEL, &payload],
        ) {
            Ok(_) => {
                more(&counts.sent);
                line(&format!("job {} notice sent", job.job_id()));
            }
            Err(e) => {
                let n = more(&counts.failed);
                line(&format!(
                    "job {} notice not sent ({n} since start): {}",
                    job.job_id(),
                    named(&e)
                ));
            }
        }
    })
}

/// The routing program on the worker's loop.
pub struct Routing {
    settings: ScoreSettings,
    pool: ReadPool,
    notices: Arc<Notices>,
    said: Said,
    unavailable: BTreeSet<String>,
    repairs: admission::Repairs,
    deferred: BTreeSet<(i32, math::store::ChainKey, uuid::Uuid)>,
}

impl Routing {
    pub fn new(settings: impl Into<ScoreSettings>, pool: ReadPool) -> Self {
        Self {
            settings: settings.into(),
            pool,
            notices: Arc::default(),
            said: Said::default(),
            unavailable: BTreeSet::new(),
            repairs: admission::Repairs::default(),
            deferred: BTreeSet::new(),
        }
    }

    /// The counts of this program's notices.
    pub fn notices(&self) -> Arc<Notices> {
        self.notices.clone()
    }

    /// The program as the process runs it: both read sessions on the worker's
    /// own database, with its transport.
    pub fn connected(cfg: &Config, settings: impl Into<ScoreSettings>) -> Result<Self> {
        let due = Arc::new(Connector::new(cfg)?);
        let capture = due.clone();
        Ok(Self::new(
            settings,
            ReadPool::new(move || due.connect(), move || capture.connect()),
        ))
    }
}

impl Program for Routing {
    fn steps(&self) -> Steps {
        Steps::routing(Box::new(RoutingStep::new(self.settings.source_limits)))
    }

    /// The settings were read before the worker started (`load`).
    fn configure(&mut self, _cfg: &Config) -> Result<()> {
        line(&format!(
            "admitting {} for {} listed conversation(s) under label {:?}, every {} update(s), code {CODE_DIGEST}",
            KIND.name(),
            self.settings.conversations.len(),
            self.settings.math_env,
            self.settings.every_updates,
        ));
        if !self.settings.pairs.is_empty() {
            line(&format!("{} paired rule(s)", self.settings.pairs.len()));
        }
        for rule in &self.settings.rules {
            line(&format!("rule {} {:?}", rule_hex(rule), rule.to_plain()));
        }
        Ok(())
    }

    fn admit(&mut self, worker: &mut Worker, pace: &mut Pace) -> Result<()> {
        let report = admission::pass_with_repairs(
            worker.db()?,
            &mut self.pool,
            &self.settings,
            pace,
            &mut self.repairs,
        );
        // What failed, also when the pass itself did.
        for (about, e) in self.said.new_ones(pace.failing()) {
            line(&format!("admission of {about} failed this pass: {e}"));
        }
        let report = report?;
        if self.repairs.observed.is_some() {
            let missing = report.unavailable.iter().map(|(zid, key, root)| {
                format!("dead job disposition unavailable in environment {} for conversation {zid} (chain key {}, root {root})",
                    self.settings.env, key.as_str())
            }).collect::<BTreeSet<_>>();
            for message in missing.difference(&self.unavailable) {
                line(message);
            }
            self.unavailable = missing;
        }
        if let Some(observed) = &self.repairs.observed
            && report.database.is_none()
        {
            self.deferred.retain(|key| observed.contains(key));
            for d in &self.repairs.pending {
                if let Some(chain) = &d.view.chain {
                    let zid = d.view.zid;
                    let key = &d.view.chain_key;
                    let root = chain.root_job_id;
                    if self.deferred.insert((zid, key.clone(), root)) {
                        line(&format!(
                            "terminal reason pending in environment {} for conversation {zid} (chain key {}, root {root})",
                            self.settings.env,
                            key.as_str()
                        ));
                    }
                }
            }
        }
        for text in lines(&report) {
            line(&text);
        }
        if let Some(why) = report.database {
            bail!("the database: {why}");
        }
        Ok(())
    }

    fn after_commit(&mut self) -> Option<AfterCommit> {
        Some(notify(self.notices()))
    }
}

/// What one admission pass did, a line each; nothing for a pass that did
/// nothing. What failed is said by `Program::admit`.
fn lines(report: &PassReport) -> Vec<String> {
    let mut out = Vec::new();
    for (reason, n) in &report.availability.0 {
        out.push(format!("capture availability {reason} {n}"));
    }
    for acted in &report.acted {
        match &acted.ended {
            Some(End::Stop {
                root_job_id,
                reason,
                ..
            }) => out.push(format!("chain {root_job_id} stopped: {reason}")),
            Some(End::Supersede {
                root_job_id,
                reason,
                ..
            }) => out.push(format!("chain {root_job_id} superseded: {reason}")),
            None => {}
        }
        match &acted.outcome {
            Outcome::Admitted(a) => out.push(format!(
                "admitted {} job {} for conversation {} tick {} ({} skipped{})",
                KIND.name(),
                a.job_id,
                a.zid,
                a.math_tick,
                a.skipped_updates,
                if a.after_a_lost_job {
                    ", again after a lost job"
                } else {
                    ""
                }
            )),
            Outcome::Refused(r) => out.push(format!(
                "refused {} for conversation {} tick {}: {}",
                KIND.name(),
                r.zid,
                r.math_tick,
                r.reason
            )),
            Outcome::Ended | Outcome::Skipped(_) => {}
        }
    }
    out
}

/// Runs the program until SIGTERM or SIGINT; returns the exit code: 0 also
/// when the switch is off, 2 for a refused configuration, 3 for a database
/// without the math tables, 4 when a step ran past its maximum.
pub fn run(get: impl Fn(&str) -> Option<String>) -> i32 {
    let (cfg, settings) = match load(get) {
        Ok(Load::Disabled) => return 0,
        Ok(Load::Ready(cfg, settings)) => (cfg, settings),
        Err(e) => {
            polis_queue_adapter::jobs::readiness::emit(&e);
            return math::EXIT_CONFIG;
        }
    };
    let mut program = match Routing::connected(&cfg, settings) {
        Ok(p) => p,
        Err(e) => {
            line(&format!("config refused: {e:#}"));
            return math::EXIT_CONFIG;
        }
    };
    math::run_program(*cfg, &mut program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{ENV_CONVERSATIONS, ENV_MATH_ENV, ENV_RULES};
    use polis_routing_plan::RuleConfig;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        let stored = RuleConfig::StoredWeights1.to_plain();
        let mut m: HashMap<String, String> = [
            ("QUEUE_DATABASE_URL", "postgresql://x@127.0.0.1:1/x"),
            ("QUEUE_ENV", "test"),
            ("POLIS_JOBS_TRANSPORT", "loopback"),
            (ENV_CONVERSATIONS, "3"),
            (ENV_RULES, stored.as_str()),
            (ENV_MATH_ENV, "prod"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        for (k, v) in pairs {
            m.insert((*k).to_owned(), (*v).to_owned());
        }
        m
    }

    #[test]
    fn the_program_is_off_unless_its_own_switch_is_exactly_1() {
        let off = [None, Some(""), Some("0"), Some("true"), Some(" 1")];
        for value in off {
            let mut m = env(&[("POLIS_JOBS_ENABLED", "1"), ("POLIS_JOBS_MATH_WORKER", "1")]);
            if let Some(v) = value {
                m.insert(ENV_SWITCH.into(), v.into());
            }
            assert!(
                matches!(load(|k| m.get(k).cloned()), Ok(Load::Disabled)),
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_program_claims_routing_weights_whatever_another_workers_settings_say() {
        for pairs in [
            vec![(ENV_SWITCH, "1")],
            vec![
                (ENV_SWITCH, "1"),
                ("POLIS_JOBS_WORKER_CLASS", "delphi"),
                ("POLIS_JOBS_STAGES", "delphi_full_pipeline"),
                ("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness"),
                ("POLIS_JOBS_ENABLED", "0"),
            ],
        ] {
            let m = env(&pairs);
            let (cfg, settings) = match load(|k| m.get(k).cloned()) {
                Ok(Load::Ready(cfg, settings)) => (cfg, settings),
                other => panic!("{other:?}"),
            };
            assert_eq!(cfg.worker_class, config::WorkerClass::MathCompute);
            assert_eq!(cfg.math_kinds.iter().copied().collect::<Vec<_>>(), [KIND]);
            assert_eq!(settings.conversations, [3].into_iter().collect());
            assert_eq!(settings.env, "test");
        }
    }

    #[test]
    fn a_switch_without_its_settings_is_a_refused_configuration() {
        for missing in [
            ENV_CONVERSATIONS,
            ENV_RULES,
            ENV_MATH_ENV,
            "QUEUE_ENV",
            "QUEUE_DATABASE_URL",
        ] {
            let mut m = env(&[(ENV_SWITCH, "1")]);
            m.remove(missing);
            let refused = load(|k| m.get(k).cloned());
            assert!(
                refused.as_ref().is_err_and(|e| e.contains(missing)),
                "{missing}: {refused:?}"
            );
            assert_eq!(run(|k| m.get(k).cloned()), math::EXIT_CONFIG);
        }
        // Collision with POLIS_MATH_QUEUE_ENV is refused; any distinct valid name is accepted.
        let same = env(&[
            (ENV_SWITCH, "1"),
            ("QUEUE_ENV", "math-1"),
            ("POLIS_MATH_QUEUE_ENV", "math-1"),
        ]);
        assert!(load(|k| same.get(k).cloned()).is_err());
        let distinct = env(&[
            (ENV_SWITCH, "1"),
            ("QUEUE_ENV", "scores-prod"),
            ("POLIS_MATH_QUEUE_ENV", "math-1"),
        ]);
        assert!(matches!(
            load(|k| distinct.get(k).cloned()),
            Ok(Load::Ready(_, _))
        ));
    }

    /// The boxes keep nothing: no file, no child process.
    #[test]
    fn the_program_opens_no_file_and_starts_no_process() {
        for (name, source) in [
            ("step.rs", include_str!("step.rs")),
            ("program.rs", include_str!("program.rs")),
            ("admission.rs", include_str!("admission.rs")),
            ("due.rs", include_str!("due.rs")),
            ("capture.rs", include_str!("capture.rs")),
            ("read_pool.rs", include_str!("read_pool.rs")),
        ] {
            let code = source.split("#[cfg(test)]").next().unwrap_or(source);
            for forbidden in [
                "std::fs",
                "File::",
                "process::Command",
                "Command::new",
                "journal",
            ] {
                assert!(!code.contains(forbidden), "{name} names {forbidden}");
            }
        }
    }
}
