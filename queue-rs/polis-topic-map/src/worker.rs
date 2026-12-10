//! The worker of the derived stage (`delphi_derived`, worker class `derived`):
//! it claims one derived job, reads its source run's three stored families
//! through a checked reader, makes the run's topic map exactly as `from-run`
//! does, and stores only the map family in a result batch of the derived
//! job's own, through the queue's fenced put, seal and finalize.
//!
//! It keeps nothing on the box. Its inputs are stored and digest-checked and
//! its only writes are fenced by owner, attempt, epoch and live lease, so the
//! database is the whole record: an attempt whose worker vanished (process,
//! container or box) expires with its lease, the reaper makes the job
//! claimable again as an ordinary retry, any worker runs it again, and a late
//! write by the old attempt is refused (`result writer fenced` at put and
//! seal, `fenced` at finalize). There is no journal, no state file and no
//! exit proof for this stage; the migration that adds the stage exempts it,
//! and only it, from the exit-proof checks of claim, reap, end and finalize.
//! The manifest lives in memory and in the queue's log table.
//!
//! What it can reach, by construction: this module and the daemon loop in
//! `polis-topic-map derived-worker` are Rust reading stored rows. They link no
//! embedding model, UMAP, EVoC or pipeline and spawn no process. Optional
//! report text uses the typed naming HTTP client only after dropping the
//! reader, with its own key and switch. The
//! only SQL they send is the queue's own functions (`pq_claim`,
//! `pq_heartbeat`, `pq_reap`, `pq_fail`, `pq_finalize`,
//! `pd_result_put_family`, `pd_result_seal`) and the two stored-run readers
//! (`pd_run_record`, `pd_result_artifact_wire`). A source whose families
//! are missing, changed or unreadable ends the job; nothing is ever
//! recomputed in its place.
//!
//! The source's batch is never written: every put names the derived job's own
//! attempt as its batch, and the database refuses a put by any job other than
//! the batch's own (`pd_result_insert_family`, `result run binding`).
//!
//! It is off unless [`SWITCH`] is exactly `1`; without it the daemon claims
//! nothing. Admission has its own switch ([`crate::derived::SWITCH`]): with
//! admission off no derived job is made; with the worker off one that was made
//! waits queued, and no other daemon claims it (its class is `derived`).
use crate::derived::{Operation, SPEC_SCHEMA};
use crate::from_run;
use crate::stored::{self, Outcome, RunIdentity, Wires};
use polis_queue_adapter::Completion;
use polis_queue_adapter::jobs::lease::Heartbeat;
use polis_queue_adapter::jobs::reaper::{Reaper, Selection};
use polis_queue_adapter::jobs::rpc::Rpc;
use polis_queue_adapter::jobs::transport::Connector;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The worker's switch: only `1` is on.
pub const SWITCH: &str = "POLIS_JOBS_DERIVED_WORKER";
pub const REPORT_ONLY: &str = "POLIS_JOBS_DERIVED_REPORT_ONLY";
// The report-only setting includes blocs preview numbers jobs.
const REPORT_OPERATIONS: &[&str] = &[
    crate::report_numbers::OPERATION,
    crate::report_text::OPERATION,
    crate::blocs_storage::OPERATION,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    All,
    Reports,
}

impl Scope {
    pub fn load(get: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        match get(REPORT_ONLY).as_deref() {
            None | Some("0") => Ok(Self::All),
            Some("1") => Ok(Self::Reports),
            _ => Err(format!("{REPORT_ONLY} must be 0 or 1")),
        }
    }
}

pub const CLASS: &str = "derived";
pub const STAGE: &str = "delphi_derived";

/// The bounds of one source read.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    /// Each statement of the read (`statement_timeout`).
    pub statement: Duration,
    /// Each lock wait (`lock_timeout`); the read takes ACCESS SHARE only.
    pub lock: Duration,
    /// The whole source read, including connection setup and transport.
    /// Expiry closes the source connection.
    pub deadline: Duration,
    /// The largest family accepted (the store's own cap is 64 MiB).
    pub family_bytes: usize,
    /// The three families together, and the source's own map when it has one.
    pub total_bytes: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            statement: Duration::from_secs(30),
            lock: Duration::from_secs(5),
            deadline: Duration::from_secs(120),
            family_bytes: 32 << 20,
            total_bytes: 64 << 20,
        }
    }
}

/// How an attempt ends when it does not store a map.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// The source cannot be made into this job's map, now or later: the job
    /// ends dead with this one word, and is never retried.
    Permanent(&'static str),
    /// An immutable blocs input was refused, with a bounded category/reason.
    BlocsRefusal(String),
    /// The database or the transport failed: a retry within the queue's
    /// attempt budget (`max_attempts` 3, then dead).
    Transient(String),
}

impl Fail {
    pub fn code(&self) -> &str {
        match self {
            Self::Permanent(w) => w,
            Self::BlocsRefusal(code) => code,
            Self::Transient(_) => "derived_transient",
        }
    }
}

/// What the derived job's record says it reads (`config_effective.derived`).
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub key: String,
    pub job_id: String,
    pub run_id: String,
    pub batch_id: String,
    pub conversation_id: i64,
    pub scope: String,
    pub selection: Option<String>,
    /// `(family, artifact_id, batch_id, sha256)`, in [`stored::INPUTS`] order.
    pub families: Vec<(String, String, String, String)>,
}

/// The derived job's specification, as admission stored it, checked.
pub fn source_of(env: &str, job: &str, config: &Value) -> Result<Source, Fail> {
    let bad = Fail::Permanent("spec_invalid");
    let spec = &config["derived"];
    let s = |v: &Value| v.as_str().map(str::to_owned);
    if spec["schema"] != SPEC_SCHEMA
        || spec["operation"] != Operation::TopicMap.name()
        || !spec["version"]
            .as_u64()
            .is_some_and(|v| Operation::TopicMap.versions().contains(&(v as u32)))
        || spec["env"] != env
    {
        return Err(bad);
    }
    let key = s(&spec["key"]).ok_or(bad.clone())?;
    if config["result_scope"] != format!("derived:{key}").as_str() {
        return Err(bad);
    }
    let src = &spec["source"];
    let job_id = s(&src["job_id"]).ok_or(bad.clone())?;
    if job_id == job {
        return Err(bad);
    }
    let families = src["families"].as_array().ok_or(bad.clone())?;
    if families.len() != stored::INPUTS.len() {
        return Err(bad);
    }
    let mut out = Vec::new();
    for (f, name) in families.iter().zip(stored::INPUTS) {
        if f["family"] != name {
            return Err(bad);
        }
        out.push((
            name.to_owned(),
            s(&f["artifact_id"]).ok_or(bad.clone())?,
            s(&f["batch_id"]).ok_or(bad.clone())?,
            s(&f["sha256"]).ok_or(bad.clone())?,
        ));
    }
    Ok(Source {
        key,
        job_id,
        run_id: s(&src["run_id"]).ok_or(bad.clone())?,
        batch_id: s(&src["batch_id"]).ok_or(bad.clone())?,
        conversation_id: src["conversation_id"].as_i64().ok_or(bad.clone())?,
        scope: s(&src["scope"]).ok_or(bad.clone())?,
        selection: match &src["selection"] {
            Value::Null => None,
            Value::String(v) => Some(v.clone()),
            _ => return Err(bad),
        },
        families: out,
    })
}

/// The source as read: its identity (with its execution record) and the
/// three families' bytes, each checked against the source's record.
pub struct Read {
    pub run: RunIdentity,
    pub positions: String,
    pub assignments: String,
    pub names: String,
    /// Bytes received, all families together.
    pub bytes: usize,
}

fn transient(e: impl std::fmt::Display) -> Fail {
    Fail::Transient(e.to_string())
}

/// The checked stored-source reader. One read-only, repeatable-read
/// transaction on its own connection: the derived job's own record (for its
/// specification), the source's record, then each family's bytes. Every
/// family must be the one the specification names (artifact, batch, SHA-256),
/// the one the source's record names now, and its received bytes must hash
/// to that SHA-256. Bounded by `bounds`; the transaction holds no lock beyond
/// ACCESS SHARE and is closed before the map is made.
pub fn read_source(
    client: &mut postgres::Client,
    env: &str,
    job: &str,
    bounds: Bounds,
) -> Result<(Source, Read), Fail> {
    read_source_until(client, env, job, bounds, Instant::now() + bounds.deadline)
}

fn read_source_until(
    client: &mut postgres::Client,
    env: &str,
    job: &str,
    bounds: Bounds,
    deadline: Instant,
) -> Result<(Source, Read), Fail> {
    client.set_deadline(Some(deadline));
    client.set_io_timeout(Some(bounds.statement));
    let mut tx = client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(transient)?;
    tx.batch_execute(&format!(
        "SET LOCAL statement_timeout='{}ms'; SET LOCAL lock_timeout='{}ms'; \
         SET LOCAL idle_in_transaction_session_timeout='{}ms'",
        bounds.statement.as_millis(),
        bounds.lock.as_millis(),
        bounds.deadline.as_millis()
    ))
    .map_err(transient)?;
    let record = |tx: &mut postgres::Transaction, id: &str| -> Result<Value, Fail> {
        let v: Option<Value> = tx
            .query_one("SELECT pd_run_record($1,$2::text::uuid)", &[&env, &id])
            .map_err(transient)?
            .get(0);
        Ok(v.unwrap_or(Value::Null))
    };
    let own = record(&mut tx, job)?;
    if own["job_id"] != job {
        return Err(Fail::Permanent("spec_invalid"));
    }
    let source = source_of(env, job, &own["config_effective"])?;
    let src_record = record(&mut tx, &source.job_id)?;
    if src_record.is_null() {
        return Err(Fail::Permanent("source_missing"));
    }
    let mut plan = from_run::plan(env, &source.job_id, &src_record).map_err(|_| {
        let state = src_record["state"].as_str().unwrap_or_default();
        Fail::Permanent(if state == "succeeded" {
            "source_incomplete"
        } else {
            "source_not_succeeded"
        })
    })?;
    // The source today is the source admission recorded.
    let same = plan.run.run_id == source.run_id
        && plan.run.batch_id == source.batch_id
        && plan.run.conversation_id == source.conversation_id
        && plan.run.scope == source.scope
        && plan.run.selection == source.selection
        && plan
            .inputs
            .iter()
            .zip(&source.families)
            .all(|(f, (_, a, b, h))| &f.artifact_id == a && &f.batch_id == b && &f.sha256 == h);
    if !same {
        return Err(Fail::Permanent("source_changed"));
    }
    let mut total = 0usize;
    let mut wire = |tx: &mut postgres::Transaction,
                    name: &str,
                    f: &from_run::FamilyRef|
     -> Result<String, Fail> {
        if Instant::now() >= deadline {
            return Err(Fail::Transient("source read deadline".into()));
        }
        let row = tx
            .query_one(
                "SELECT w->>'wire', w->>'batch_id', w->>'sha256' \
                 FROM (SELECT pd_result_artifact_wire($1,($2::text)::uuid,$3) AS w) s",
                &[&env, &f.artifact_id, &name],
            )
            .map_err(transient)?;
        let (text, batch, sha): (Option<String>, Option<String>, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        let text = text.ok_or(Fail::Permanent("source_missing"))?;
        if batch.as_deref() != Some(f.batch_id.as_str()) || sha.as_deref() != Some(&f.sha256) {
            return Err(Fail::Permanent("source_changed"));
        }
        if text.len() > bounds.family_bytes {
            return Err(Fail::Permanent("source_too_large"));
        }
        total += text.len();
        if total > bounds.total_bytes {
            return Err(Fail::Permanent("source_too_large"));
        }
        if hex(&Sha256::digest(text.as_bytes())) != f.sha256 {
            return Err(Fail::Permanent("source_digest"));
        }
        Ok(text)
    };
    let positions = wire(&mut tx, stored::POSITIONS, &plan.inputs[0])?;
    let assignments = wire(&mut tx, stored::ASSIGNMENTS, &plan.inputs[1])?;
    let names = wire(&mut tx, stored::NAMES, &plan.inputs[2])?;
    // As `from-run`: a source that stored its own map lends it its execution
    // record, so the document is the same bytes.
    let already = match &plan.stored {
        Some(f) => Some(wire(&mut tx, stored::FAMILY, f)?),
        None => None,
    };
    tx.commit().map_err(transient)?;
    if let Some(w) = &already {
        plan.run.execution = stored::stored_execution(w)
            .map_err(|_| Fail::Permanent("source_invalid"))?
            .unwrap_or_else(|| {
                stored::execution_unavailable("the run's stored map holds no execution record")
            });
    }
    Ok((
        source,
        Read {
            run: plan.run,
            positions,
            assignments,
            names,
            bytes: total,
        },
    ))
}

/// The map family of a derived job: the bytes `from-run` makes for the
/// source, with the derived job as the owner of the outer rows.
pub fn make(read: &Read, derived_job: &str) -> Result<stored::Stored, Fail> {
    stored::store_owned(
        &read.run,
        &Wires {
            positions: &read.positions,
            assignments: &read.assignments,
            names: &read.names,
        },
        derived_job,
    )
    .map_err(|_| Fail::Permanent("source_invalid"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The worker's settings.
pub struct Config {
    pub env: String,
    /// The queue login (`QUEUE_DATABASE_URL` and the daemon's transport rules).
    pub connector: Arc<Connector>,
    /// The source reader's own connection, same login, opened per job.
    pub reader: Box<dyn Fn(Instant) -> Result<postgres::Client, String> + Send + Sync>,
    pub lease_seconds: u32,
    pub bounds: Bounds,
}

/// A step after which a test stops the attempt, as a crash would.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashAt {
    AfterPut,
    AfterSeal,
    BeforeFinalize,
    /// The finalize commits and its reply is lost: the worker asks again.
    LoseFinalizeReply,
}

/// What one pass did.
#[derive(Clone, Debug, PartialEq)]
pub enum Pass {
    Idle,
    /// The job succeeded: its batch holds the map, or a `no_map` row with its
    /// one-word reason (a terminal outcome, never retried).
    Stored {
        job_id: String,
        outcome: String,
        finalize: String,
    },
    Failed {
        job_id: String,
        code: String,
        state: String,
    },
    #[doc(hidden)]
    Crashed {
        job_id: String,
    },
}

pub struct Worker {
    pub cfg: Config,
    pub owner: String,
    rpc: Rpc,
    scope: Scope,
    pub text_settings: Option<crate::report_text::Settings>,
    /// Separate read-only report login, opened only for the visibility check.
    pub text_visibility: Option<Arc<Connector>>,
    pub text_provider: Box<dyn crate::report_text::Provider>,
    /// Park at the calculation boundary to observe database session ownership.
    #[cfg(feature = "db-tests")]
    #[doc(hidden)]
    pub before_calculation: Option<Box<dyn FnOnce() + Send>>,
}

fn args(v: &[Value]) -> Vec<Value> {
    v.to_vec()
}

impl Worker {
    pub fn new(cfg: Config) -> Result<Self, String> {
        Self::with_scope(cfg, Scope::All)
    }

    pub fn with_scope(cfg: Config, scope: Scope) -> Result<Self, String> {
        if scope == Scope::Reports {
            let mut client = cfg.connector.connect().map_err(|e| e.to_string())?;
            let ready: bool = client.query_one(
                "SELECT coalesce(has_function_privilege(to_regprocedure(
                    'public.pq_claim_derived_by_operation(text,smallint,uuid,uuid,integer,text[])'), 'EXECUTE'), false)
                    AND coalesce(has_function_privilege(to_regprocedure(
                    'public.pq_reap_derived_by_operation(text,uuid,integer,text[])'), 'EXECUTE'), false)",
                &[],
            ).map_err(|e| e.to_string())?.get(0);
            if !ready {
                return Err(format!(
                    "{REPORT_ONLY} requires the derived claim and reap functions"
                ));
            }
        }
        let rpc = Rpc::new(cfg.connector.clone(), &cfg.env);
        Ok(Self {
            owner: uuid::Uuid::new_v4().to_string(),
            cfg,
            rpc,
            scope,
            text_settings: None,
            text_visibility: None,
            text_provider: Box::new(crate::report_text::LiveProvider),
            #[cfg(feature = "db-tests")]
            before_calculation: None,
        })
    }

    /// One reaper pass over class `derived` (the daemon's own reaper).
    pub fn reap(&mut self) -> Result<usize, String> {
        let counters = polis_queue_adapter::jobs::readiness::Counters::default();
        let selection = match self.scope {
            Scope::All => Selection::Class(CLASS),
            Scope::Reports => Selection::DerivedOperations(REPORT_OPERATIONS),
        };
        Reaper::new(self.cfg.lease_seconds, Duration::ZERO)
            .tick_selected(&mut self.rpc, selection, &self.owner, &counters)
            .map_err(|e| e.to_string())
    }

    /// Claim one derived job and run it to its end.
    pub fn pass(&mut self) -> Result<Pass, String> {
        self.pass_until(None)
    }

    #[doc(hidden)]
    pub fn pass_until(&mut self, crash: Option<CrashAt>) -> Result<Pass, String> {
        let attempt = uuid::Uuid::new_v4().to_string();
        let (function, filter) = match self.scope {
            Scope::All => ("pq_claim", json!(CLASS)),
            Scope::Reports => ("pq_claim_derived_by_operation", json!(REPORT_OPERATIONS)),
        };
        let claim = self
            .rpc
            .call(
                function,
                &[
                    json!(self.cfg.env),
                    json!(1),
                    json!(self.owner),
                    json!(attempt),
                    json!(self.cfg.lease_seconds),
                    filter,
                ],
            )
            .map_err(|e| e.to_string())?;
        match claim {
            Completion::Committed(reply) => self.run_claimed(&attempt, reply, crash),
            Completion::Unknown(reply) => self.pass_after_uncertain_claim(&attempt, &reply),
        }
    }

    /// The claim's reply came back but its COMMIT's did not, so whether the
    /// claim holds is a question for the database, never a file: renew the
    /// exact token (owner, attempt, epoch). If the renewal is owned the claim
    /// committed and the job is run under it; otherwise the claim did not
    /// commit, or its lease is gone, and the job is left to the reaper, which
    /// makes it claimable again when the lease expires. A new token is never
    /// used for a claim that may have committed.
    #[doc(hidden)]
    pub fn pass_after_uncertain_claim(
        &mut self,
        attempt: &str,
        reply: &Value,
    ) -> Result<Pass, String> {
        if reply["outcome"] != "owned" || reply["attempt_id"] != attempt {
            return Ok(Pass::Idle);
        }
        let renewed = self.rpc.call(
            "pq_heartbeat",
            &args(&[
                json!(self.cfg.env),
                reply["job_id"].clone(),
                json!(self.owner),
                json!(attempt),
                reply["lease_epoch"].clone(),
                json!(self.cfg.lease_seconds),
            ]),
        );
        let job = reply["job_id"].as_str().unwrap_or_default().to_owned();
        match renewed {
            Ok(Completion::Committed(h)) if h["outcome"] == "owned" => {
                log(&job, attempt, "claim_renewed", "owned", &"");
                self.run_claimed(attempt, reply.clone(), None)
            }
            other => {
                let word = match &other {
                    Ok(Completion::Committed(h)) => h["outcome"].as_str().unwrap_or("?").to_owned(),
                    Ok(Completion::Unknown(_)) => "uncertain".into(),
                    Err(e) => e.to_string(),
                };
                log(&job, attempt, "claim_abandoned", &word, &"");
                Ok(Pass::Idle)
            }
        }
    }

    fn run_claimed(
        &mut self,
        attempt: &str,
        reply: Value,
        crash: Option<CrashAt>,
    ) -> Result<Pass, String> {
        // Both ordinary and uncertain claims reach here. Neither the claim
        // nor an earlier publication/reaper session may survive computation.
        // Result publication (or failure) reconnects through the same RPC.
        self.rpc.release();
        let attempt = attempt.to_owned();
        if reply["outcome"] != "owned" {
            return Ok(Pass::Idle);
        }
        let text = |k: &str| reply[k].as_str().map(str::to_owned).unwrap_or_default();
        let (job, epoch) = (text("job_id"), text("lease_epoch"));
        if text("attempt_id") != attempt || text("stage") != STAGE {
            return Err("claim reply is not this worker's".into());
        }
        let id = vec![
            json!(self.cfg.env),
            json!(job),
            json!(self.owner),
            json!(attempt),
            json!(epoch),
        ];
        let heartbeat = Heartbeat::start(
            self.cfg.connector.clone(),
            self.cfg.env.clone(),
            job.clone(),
            self.owner.clone(),
            attempt.clone(),
            epoch.clone(),
            self.cfg.lease_seconds,
            Duration::from_secs(u64::from(self.cfg.lease_seconds / 4).max(1)),
        );
        let started = Instant::now();
        let result = self.attempt(
            &id,
            &job,
            &attempt,
            started,
            crash,
            reply["attempt_count"].as_u64().unwrap_or(0),
        );
        heartbeat.stop();
        let pass = match result {
            Ok(p) => p,
            Err(fail) => {
                // No exit proof is claimed (`false`): this stage needs none.
                let mut a = id.clone();
                a.extend([
                    json!(matches!(fail, Fail::Permanent(_) | Fail::BlocsRefusal(_))),
                    json!(fail.code()),
                    json!(false),
                ]);
                let r = self
                    .rpc
                    .committed("pq_fail", &a)
                    .map_err(|e| e.to_string())?;
                log(&job, &attempt, "failed", fail.code(), &fail);
                Pass::Failed {
                    job_id: job.clone(),
                    code: fail.code().to_owned(),
                    state: r["state"].as_str().unwrap_or_default().to_owned(),
                }
            }
        };
        Ok(pass)
    }

    fn attempt(
        &mut self,
        id: &[Value],
        job: &str,
        attempt: &str,
        started: Instant,
        crash: Option<CrashAt>,
        attempt_count: u64,
    ) -> Result<Pass, Fail> {
        let deadline = Instant::now() + self.cfg.bounds.deadline;
        let mut reader = (self.cfg.reader)(deadline).map_err(Fail::Transient)?;
        let text_job = crate::report_text::read_job(&mut reader, &self.cfg.env, job)
            .map_err(Fail::Transient)?;
        let blocs = match crate::blocs_storage::read_job(&mut reader, &self.cfg.env, job)
            .map_err(Fail::Transient)?
        {
            Some((zid, inputs)) => {
                let created = crate::blocs_storage::source_created_at(
                    &mut reader,
                    &self.cfg.env,
                    &inputs.report.run.job_id,
                )
                .map_err(Fail::Transient)?;
                Some((zid, inputs, created))
            }
            None => None,
        };
        let numbers = if blocs.is_none() {
            crate::report_numbers::read_job(&mut reader, &self.cfg.env, job)
                .map_err(Fail::Transient)?
        } else {
            None
        };
        let (source_job, conversation, family, wire, outcome, parts) =
            if let Some(text_job) = text_job {
                drop(reader);
                #[cfg(feature = "db-tests")]
                if let Some(before) = self.before_calculation.take() {
                    before();
                }
                {
                    let connector = self
                        .text_visibility
                        .as_ref()
                        .ok_or(Fail::Permanent("report_text_visibility_unavailable"))?;
                    let mut visibility = connector
                        .connect_bounded(deadline, Duration::from_secs(2))
                        .map_err(|_| Fail::Permanent("report_text_visibility_unavailable"))?;
                    crate::report_text::check_visibility(
                        &mut visibility,
                        text_job.zid,
                        &text_job.report,
                    )
                    .map_err(|_| Fail::Permanent("report_text_visibility_refused"))?;
                }
                let text = crate::report_text::generate(
                    &text_job.report,
                    &text_job.task,
                    job,
                    attempt_count,
                    self.text_settings.as_ref(),
                    self.text_provider.as_mut(),
                )
                .map_err(|_| Fail::Permanent("report_text_not_generated"))?;
                let wire = crate::report_text::wire(&text, &text_job.task, job, text_job.zid)
                    .map_err(|_| Fail::Permanent("report_text_too_large"))?;
                (
                    text_job.source,
                    text_job.zid.to_string(),
                    crate::report_numbers::FAMILY,
                    wire,
                    "text".to_owned(),
                    vec![text_job.task.part()],
                )
            } else if let Some((zid, inputs, created)) = blocs {
                drop(reader);
                #[cfg(feature = "db-tests")]
                if let Some(before) = self.before_calculation.take() {
                    before();
                }
                let wire = crate::blocs_storage::select(&inputs, zid, job, created.as_deref())
                    .map_err(|e| Fail::BlocsRefusal(crate::blocs_storage::refusal_code(&e)))?;
                (
                    inputs.report.run.job_id,
                    zid.to_string(),
                    crate::blocs_storage::FAMILY,
                    wire,
                    "numbers".to_owned(),
                    vec!["document", "sha256", crate::blocs_storage::capture::PART],
                )
            } else if let Some((zid, inputs)) = numbers {
                drop(reader);
                #[cfg(feature = "db-tests")]
                if let Some(before) = self.before_calculation.take() {
                    before();
                }
                let wire = crate::report_numbers::select(&inputs, zid, job)
                    .map_err(|_| Fail::Permanent("report_numbers_invalid"))?;
                (
                    inputs.run.job_id,
                    zid.to_string(),
                    crate::report_numbers::FAMILY,
                    wire,
                    "numbers".to_owned(),
                    vec!["document", "sha256"],
                )
            } else {
                let (source, read) =
                    read_source_until(&mut reader, &self.cfg.env, job, self.cfg.bounds, deadline)?;
                drop(reader);
                #[cfg(feature = "db-tests")]
                if let Some(before) = self.before_calculation.take() {
                    before();
                }
                let made = make(&read, job)?;
                let (outcome, parts) = match &made.outcome {
                    Outcome::Map { .. } => (
                        "map".to_owned(),
                        vec![
                            stored::part::DOCUMENT,
                            stored::part::GZIP,
                            stored::part::EXECUTION,
                            stored::part::SHA256,
                        ],
                    ),
                    Outcome::NoMap { reason, .. } => (
                        reason.as_str().to_owned(),
                        vec![stored::part::EXECUTION, stored::part::NO_MAP],
                    ),
                };
                (
                    source.job_id,
                    read.run.conversation_id.to_string(),
                    stored::FAMILY,
                    made.wire,
                    outcome,
                    parts,
                )
            };
        let crashed = || Ok(Pass::Crashed { job_id: job.into() });
        let mut put = id.to_vec();
        put.extend([json!(family), json!(wire)]);
        let receipt = self
            .rpc
            .committed("pd_result_put_family", &put)
            .map_err(transient)?;
        if receipt["sha256"] != hex(&Sha256::digest(wire.as_bytes())) {
            return Err(Fail::Transient("put receipt".into()));
        }
        if crash == Some(CrashAt::AfterPut) {
            return crashed();
        }
        let results = self
            .rpc
            .committed("pd_result_seal", id)
            .map_err(transient)?;
        if results["batch_id"] != attempt || results["families"] != json!([family]) {
            return Err(Fail::Transient("seal receipt".into()));
        }
        if crash == Some(CrashAt::AfterSeal) {
            return crashed();
        }
        let manifest = serde_json::to_string(&json!({
            "schema": "polis-jobs.output-manifest/2",
            "job_id": job, "attempt_id": attempt, "stage": STAGE,
            "phase": "run", "outcome": "succeeded",
            "inputs": {"math_env": null, "math_tick": null, "math_caching_tick": null,
                       "comment_set_sha256": null, "vote_hwm": null},
            "outputs": [{"store": "postgres", "family": family, "table": family,
                         "rows": parts.len(),
                         "keys": parts.iter().map(|p| json!({"conversation_id": conversation, "part": p})).collect::<Vec<_>>()}],
            "models": {"embed": null, "topic": null, "narrative": null},
            "cost": {"llm_tokens_in": null, "llm_tokens_out": null, "provider_batches": null},
            "recheck_after": null,
            "duration_ms": started.elapsed().as_millis() as u64,
            "results": results,
        }))
        .map_err(transient)?;
        polis_queue_adapter::jobs::manifest::validate(
            Some(manifest.as_bytes()),
            job,
            attempt,
            STAGE,
        )
        .map_err(|_| Fail::Permanent("manifest_invalid"))?;
        let sha = hex(&Sha256::digest(manifest.as_bytes()));
        let attempt_uuid = uuid::Uuid::parse_str(attempt).map_err(transient)?;
        self.rpc
            .insert_logs(attempt_uuid, &[(0, "manifest", manifest.as_str())])
            .map_err(transient)?;
        if crash == Some(CrashAt::BeforeFinalize) {
            return crashed();
        }
        let uri = format!("file://derived/{attempt}/output-manifest.json");
        let mut fin = id.to_vec();
        fin.extend([json!(uri), json!(sha)]);
        let mut done = self.rpc.committed("pq_finalize", &fin).map_err(transient)?;
        if crash == Some(CrashAt::LoseFinalizeReply) {
            done = self.rpc.committed("pq_finalize", &fin).map_err(transient)?;
        }
        let word = done["outcome"].as_str().unwrap_or_default().to_owned();
        if word != "succeeded" && word != "already_succeeded" {
            return Err(Fail::Transient(format!("finalize: {word}")));
        }
        log(job, attempt, "stored", &outcome, &source_job);
        Ok(Pass::Stored {
            job_id: job.into(),
            outcome,
            finalize: word,
        })
    }
}

fn log(job: &str, attempt: &str, event: &str, word: &str, detail: &dyn std::fmt::Debug) {
    eprintln!(
        "{}",
        json!({"event": format!("derived_{event}"), "job_id": job, "attempt_id": attempt,
               "word": word, "detail": format!("{detail:?}")})
    );
}

/// The daemon: off unless [`SWITCH`] is `1`; then reap and claim
/// one job at a time until a shutdown signal.
pub fn daemon(get: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    let scope = Scope::load(&get)?;
    if get(SWITCH).as_deref() != Some("1") {
        eprintln!(
            "{}",
            json!({"event": "derived_worker", "outcome": "switched_off"})
        );
        return Ok(());
    }
    let env = get("POLIS_JOBS_ENV")
        .filter(|s| !s.is_empty())
        .ok_or("POLIS_JOBS_ENV is required")?;
    let connector = Arc::new(connector(&get)?);
    let reader_connector = connector.clone();
    let bounds = Bounds::default();
    let cfg = Config {
        env,
        connector,
        reader: Box::new(move |deadline| {
            reader_connector
                .connect_bounded(deadline, bounds.statement)
                .map_err(|e| e.to_string())
        }),
        lease_seconds: 120,
        bounds,
    };
    polis_queue_adapter::jobs::shutdown::install();
    let mut worker = Worker::with_scope(cfg, scope)?;
    worker.text_settings = crate::report_text::Settings::load(&get)?;
    if worker.text_settings.is_some() {
        worker.text_visibility = Some(Arc::new(crate::report_text::visibility_connector(&get)?));
    }
    while !polis_queue_adapter::jobs::shutdown::requested() {
        let reaped = worker.reap();
        if scope == Scope::Reports {
            reaped?;
        }
        match worker.pass() {
            Err(error) if scope == Scope::Reports => return Err(error),
            Ok(Pass::Idle) | Err(_) => std::thread::sleep(Duration::from_secs(5)),
            Ok(_) => {}
        }
    }
    Ok(())
}

/// The queue login with the daemon's transport rules (as `from_run::connect`).
pub fn connector(get: &impl Fn(&str) -> Option<String>) -> Result<Connector, String> {
    use polis_queue_adapter::jobs::config::TransportKind;
    let dsn = get("QUEUE_DATABASE_URL")
        .filter(|s| !s.trim().is_empty())
        .ok_or("QUEUE_DATABASE_URL is required")?;
    let transport = match get("POLIS_JOBS_TRANSPORT").as_deref().unwrap_or("tls") {
        "tls" => TransportKind::Tls {
            ca_file: get("POLIS_JOBS_CA_FILE")
                .filter(|s| !s.is_empty())
                .ok_or("tls transport requires POLIS_JOBS_CA_FILE")?
                .into(),
            host_allowlist: get("POLIS_JOBS_HOST_ALLOWLIST")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        "local" => TransportKind::Local,
        "loopback" => TransportKind::Loopback,
        _ => return Err("POLIS_JOBS_TRANSPORT must be tls, local or loopback".into()),
    };
    let password = get("POLIS_JOBS_PASSWORD_FILE")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);
    Connector::from_parts(
        &dsn,
        &transport,
        password.as_deref(),
        "polis-topic-map-derived/1",
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(key: &str) -> Value {
        json!({"result_scope": format!("derived:{key}"), "derived": {
            "schema": SPEC_SCHEMA, "key": key, "operation": "topic_map", "version": 1, "env": "e",
            "source": {"job_id": "s", "run_id": "r", "batch_id": "b", "conversation_id": 7,
                       "scope": "delphi", "selection": null,
                       "families": stored::INPUTS.iter().map(|f| json!({"family": f, "artifact_id": "a", "batch_id": "b", "sha256": "h"})).collect::<Vec<_>>()}}})
    }

    #[test]
    fn the_spec_is_read_whole_or_refused_with_one_word() {
        let ok = source_of("e", "j", &config("k")).unwrap();
        assert_eq!(ok.job_id, "s");
        assert_eq!(ok.families.len(), 3);
        let mut other_env = config("k");
        other_env["derived"]["env"] = json!("f");
        let mut scope = config("k");
        scope["result_scope"] = json!("derived:other");
        let mut v2 = config("k");
        v2["derived"]["version"] = json!(2);
        let mut order = config("k");
        order["derived"]["source"]["families"][0]["family"] = json!(stored::NAMES);
        for bad in [other_env, scope, v2, order, json!({})] {
            assert_eq!(
                source_of("e", "j", &bad),
                Err(Fail::Permanent("spec_invalid"))
            );
        }
        assert_eq!(
            source_of("e", "s", &config("k")),
            Err(Fail::Permanent("spec_invalid"))
        );
    }

    #[test]
    fn only_one_turns_the_worker_on() {
        for v in [None, Some("0"), Some("true"), Some("")] {
            let got = daemon(|k| {
                if k == SWITCH {
                    v.map(str::to_owned)
                } else {
                    None
                }
            });
            assert_eq!(got, Ok(()), "{v:?}");
        }
    }
}
