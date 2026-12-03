//! The routing weights program against a throwaway PostgreSQL 17 holding the
//! repository's whole release chain, applied by the migration runner: jobs
//! admitted by routing's own admission and run by its own step on the math
//! worker, and the program itself (`polis-routing-jobs`) as a process. The
//! worker's login is one role granted both `polis_queue_executor` and
//! `polis_math_worker`. Run with `--features jobs-integration` and
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_math_routing::{
    CODE_DIGEST,
    admission::{self, PassReport},
    program::{self, Load, Routing},
    read_pool::ReadPool,
    settings::{RoutingSettings, rule_hex},
    step::{RUN_SCHEMA, RoutingStep, RunRecord},
};
use polis_queue_adapter::{
    jobs::{
        config::{self, Config},
        math::{
            self, MathKind, Outcome, Pass, Program, Read, StartError, Step, StepFailure, Steps,
            due::MathSettings,
            store::{self, AdmitRequest, ChainKey, ChainState, JobContext, Output},
        },
    },
    math::sha256_hex,
};
use polis_routing_draw::{
    ConsensusForm, FloorParams, GicParams, MAX_STORED_BYTES, MetaPolicy, StoredBody, StoredPlan,
    StoredWeight, SymmetricGicParams, SymmetricParams, chain::routing_chain_key,
};
use polis_routing_plan::{RuleConfig, SourceLimits};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::TcpListener,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const ZID: i32 = 1;
const LOGIN: &str = "polis_routing_run_test";
const TEMPLATE: &str = "routing_run_release";
const PROGRAM: &str = env!("CARGO_BIN_EXE_polis-routing-jobs");
static BUILT: Mutex<bool> = Mutex::new(false);

fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .expect("POLIS_JOBS_TEST_DATABASE_URL is required with --features jobs-integration")
}

fn url_for(db: &str, user: &str) -> String {
    let base = admin_url();
    let rest = base.split_once('@').map(|x| x.1).unwrap();
    let host = rest.split('/').next().unwrap();
    format!("postgresql://{user}@{host}/{db}")
}

fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ensure_template() {
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if *built {
        return;
    }
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {TEMPLATE} WITH (FORCE)"))
        .unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {TEMPLATE}"))
        .unwrap();
    let dsn = url_for(TEMPLATE, "postgres");
    let release = polis_migrate::load(&repository().join("server/postgres/migrations")).unwrap();
    let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    drop(runner);
    let mut t = Client::connect(&dsn, NoTls).unwrap();
    t.batch_execute(
        "INSERT INTO users DEFAULT VALUES;
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'fixture one' FROM users;",
    )
    .unwrap();
    drop(t);
    admin
        .batch_execute(&format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN
                 CREATE ROLE {LOGIN} LOGIN; END IF;
             END $$;
             GRANT polis_queue_executor, polis_math_worker TO {LOGIN};"
        ))
        .unwrap();
    *built = true;
}

struct Db {
    name: String,
    su: Client,
}

impl Db {
    fn new() -> Self {
        ensure_template();
        let name = format!("rr_{}", Uuid::new_v4().simple());
        {
            let _serial = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
            let mut tries = 0;
            while let Err(e) =
                admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
            {
                tries += 1;
                assert!(tries < 100, "{e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let su = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        Db { name, su }
    }

    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// The environment of the program as a container would set it.
    fn environment(&self, rules: &[RuleConfig], more: &[(&str, &str)]) -> HashMap<String, String> {
        let rules: Vec<String> = rules.iter().map(rule_line).collect();
        let mut m: HashMap<String, String> = [
            (program::ENV_SWITCH, "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", ZID.to_string()),
            ("POLIS_JOBS_ROUTING_RULES", rules.join("\n")),
            ("POLIS_JOBS_ROUTING_MATH_ENV", LABEL.to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        for (k, v) in more {
            m.insert((*k).to_owned(), (*v).to_owned());
        }
        m
    }

    /// The program and its worker, as the process makes them.
    fn program(&self, rules: &[RuleConfig]) -> (Routing, math::Worker) {
        let m = self.environment(rules, &[]);
        let (cfg, settings) = match program::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(cfg, settings) => (cfg, settings),
            Load::Disabled => panic!("off"),
        };
        let mut program = Routing::connected(&cfg, settings).unwrap();
        program.configure(&cfg).unwrap();
        let worker = math::start(&cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
        (program, worker)
    }

    /// The same worker with another step in place of routing's.
    fn worker_with(&self, step: Box<dyn Step>) -> math::Worker {
        let m = self.environment(&[RuleConfig::StoredWeights1], &[]);
        let cfg = match program::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(cfg, _) => cfg,
            Load::Disabled => panic!("off"),
        };
        math::start(&cfg, Steps::new().with(step)).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// `polis-jobs`' configuration for the math kinds given.
    fn math_config(&self, kinds: &str) -> Config {
        let m: HashMap<&str, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            ("POLIS_JOBS_MATH_KINDS", kinds.to_owned()),
        ]
        .into_iter()
        .collect();
        match config::load(|k| m.get(k).cloned()).unwrap() {
            config::Load::Ready(cfg) => *cfg,
            config::Load::Disabled => panic!("off"),
        }
    }

    /// Python's update: the row is written whole, as the engine's writer does.
    fn python(&mut self, tick: i64, data: &Value) {
        self.su
            .execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3,$4,$5,7,$6)
                 ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
                   last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
                   modified=EXCLUDED.modified",
                &[&ZID, &LABEL, data, &(1000 + tick), &tick, &(100 + tick)],
            )
            .unwrap();
    }

    fn scalar<T: for<'a> postgres::types::FromSql<'a>>(
        &mut self,
        sql: &str,
        args: &[&(dyn postgres::types::ToSql + Sync)],
    ) -> T {
        self.su.query_one(sql, args).unwrap().get(0)
    }

    fn count(&mut self, sql: &str) -> i64 {
        self.scalar(sql, &[])
    }

    fn job_state(&mut self, job: Uuid) -> String {
        self.scalar(
            "SELECT state FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &job],
        )
    }

    fn result(&mut self, job: Uuid) -> store::ResultRow {
        store::result(&mut self.su, ENV, job).unwrap().unwrap()
    }

    fn input(&mut self, digest: &str) -> Vec<u8> {
        store::input(&mut self.su, ENV, ZID, digest)
            .unwrap()
            .unwrap()
    }

    fn record(&mut self, job: Uuid) -> RunRecord {
        let digest = self.result(job).input_digest.unwrap();
        RunRecord::parse(&self.input(&digest)).unwrap()
    }

    fn chain(&mut self, root: Uuid) -> store::Chain {
        store::chain(&mut self.su, ENV, root).unwrap().unwrap()
    }

    /// The context a claim of this job gives its step.
    fn context(&mut self, job: Uuid) -> JobContext {
        let a = store::admission(&mut self.su, ENV, job).unwrap().unwrap();
        let chain = self.chain(a.root_job_id);
        let digest: String = self.scalar(
            "SELECT r.input_sha256 FROM polis_queue_runs r JOIN polis_queue_jobs q
             ON q.env=r.env AND q.run_id=r.run_id WHERE q.env=$1 AND q.job_id=$2",
            &[&ENV, &job],
        );
        let manifest = self.input(&digest);
        let m: Value = serde_json::from_slice(&manifest).unwrap();
        JobContext {
            env: ENV.into(),
            job_id: job,
            zid: a.zid,
            kind: chain.kind,
            root_job_id: a.root_job_id,
            chain_key: chain.chain_key,
            source_id: a.source_id,
            order_key: m["capture"]["math_tick"].as_i64().unwrap(),
            previous_job_id: a.previous_job_id,
            manifest,
        }
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
            let _ = admin.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
        }
    }
}

/// A rule as `POLIS_JOBS_ROUTING_RULES` lists it.
fn rule_line(rule: &RuleConfig) -> String {
    match rule {
        RuleConfig::SymmetricGicFloor2(_) => format!("{}\tbase-counts:lag-0", rule.to_plain()),
        _ => rule.to_plain(),
    }
}

fn floor() -> RuleConfig {
    let base = SymmetricParams::new(1.0, 2.0, 1.0, 8.0, 5.0, 2, 7.0, MetaPolicy::Ordinary).unwrap();
    RuleConfig::SymmetricGicFloor2(
        FloorParams::new(
            SymmetricGicParams::new(base, ConsensusForm::GicMean1, GicParams::default()),
            0.1,
        )
        .unwrap(),
    )
}

/// A document as the Python engine writes it, every field consistent: one
/// group of three participants in one base cluster, three comments. Its
/// scores are the tick's own.
fn document(tick: i64) -> Value {
    json!({
        "tids": [3, 7, 1], "mod-out": [7], "mod-in": [], "meta-tids": [1],
        "in-conv": [11, 12, 15],
        "pca": {"center": [0.25, 0.5], "comps": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                "comment-extremity": [0.5, 0.0, 1.25]},
        "base-clusters": {"x": [0.5], "y": [-0.5], "id": [0], "count": [3], "members": [[11, 12, 15]]},
        "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
        "user-vote-counts": {"11": 2, "12": 1, "15": tick},
        "comment-priorities": {"3": 1.5 + tick as f64, "7": 0.1 + tick as f64, "1": 2.0},
        "group-votes": {"0": {"n-members": 3, "votes": {
            "3": {"A": 1, "D": 1, "S": 3}, "7": {"A": 0, "D": 0, "S": 1},
            "1": {"A": 2, "D": 0, "S": 2}}}}
    })
}

/// The scores of a document, by comment id, as exact bits.
fn priorities(document: &Value) -> BTreeMap<u32, u64> {
    document["comment-priorities"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(id, v)| (id.parse().unwrap(), v.as_f64().unwrap().to_bits()))
        .collect()
}

/// The scores of a stored plan, by comment id, as exact bits.
fn stored_scores(plan: &StoredPlan) -> BTreeMap<u32, u64> {
    plan.stored_weights()
        .expect("a stored map")
        .entries()
        .map(|(id, w)| match w {
            StoredWeight::Number(x) => (id.get(), x.to_bits()),
            other => panic!("comment {}: {other:?}", id.get()),
        })
        .collect()
}

fn read_plan(row: &store::ResultRow) -> StoredPlan {
    assert_eq!(sha256_hex(&row.output), row.output_sha256);
    StoredPlan::read(&row.output).unwrap()
}

/// One admission pass.
fn admit(db: &Db, s: &RoutingSettings) -> PassReport {
    let url = url_for(&db.name, LOGIN);
    let again = url.clone();
    let mut pool = ReadPool::new(
        move || Ok(Client::connect(&url, NoTls)?),
        move || Ok(Client::connect(&again, NoTls)?),
    );
    let report = admission::pass(&mut db.login(), &mut pool, s).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report
}

fn settings(rules: &[RuleConfig]) -> RoutingSettings {
    RoutingSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        rules: rules.to_vec(),
        every_updates: 1,
        max_capture_bytes: 4 * 1024 * 1024,
        source_limits: SourceLimits::default(),
    }
}

fn admit_one(db: &Db) -> admission::Admitted {
    let report = admit(db, &settings(&[RuleConfig::StoredWeights1]));
    let a = report.admitted();
    assert_eq!(a.len(), 1, "{report:?}");
    a[0].clone()
}

/// Runs what is queued and admits nothing: every job succeeds.
fn run_queued(w: &mut math::Worker) -> Vec<Uuid> {
    let mut ran = vec![];
    while let Pass::Ran { job_id, outcome } = w.pass().unwrap() {
        assert_eq!(outcome, Outcome::Succeeded);
        ran.push(job_id);
    }
    ran
}

#[test]
fn routing_weights_output_is_a_function_of_declared_inputs() {
    let rules = [RuleConfig::StoredWeights1, RuleConfig::Uniform1, floor()];
    let mut outputs: Vec<BTreeMap<String, (String, Vec<u8>)>> = vec![];
    for _ in 0..2 {
        let mut db = Db::new();
        db.python(1, &document(1));
        let first = admit(&db, &settings(&rules));
        let (_, mut w) = db.program(&rules);
        assert_eq!(run_queued(&mut w).len(), 3);
        db.python(4, &document(4));
        let second = admit(&db, &settings(&rules));
        assert_eq!(run_queued(&mut w).len(), 3);
        let mut mine = BTreeMap::new();
        for (n, a) in [first, second]
            .iter()
            .enumerate()
            .flat_map(|(n, r)| r.admitted().into_iter().cloned().map(move |a| (n, a)))
        {
            let row = db.result(a.job_id);
            assert_eq!(row.code_digest, CODE_DIGEST);
            let record = db.record(a.job_id);
            mine.insert(
                format!("{n} {}", record.rule.text),
                (row.output_sha256.clone(), row.output.clone()),
            );
            // The same job's step again, on the stored inputs alone, after
            // Python moved on: the stored bytes, whoever runs it and when.
            db.python(90 + n as i64, &document(90));
            let ctx = db.context(a.job_id);
            let step = RoutingStep::new(SourceLimits::default());
            let read = step.read(&mut db.login(), &ctx).unwrap();
            let again = step.run(&ctx, read).unwrap();
            assert_eq!(again.output, row.output);
            assert_eq!(
                again.input.as_deref().map(sha256_hex),
                row.input_digest,
                "the run record"
            );
            assert_eq!(again.facts, row.facts);
        }
        assert_eq!(mine.len(), 6);
        outputs.push(mine);
    }
    // Another database, other job ids: the same bytes for the same update.
    assert_eq!(outputs[0], outputs[1]);
}

#[test]
fn routing_weights_reads_previous_output_not_math_main() {
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    db.python(1, &document(1));
    let first = admit_one(&db);
    run_queued(&mut w);
    db.python(2, &document(2));
    let second = admit_one(&db);
    // Between the admission and the run Python writes a later update.
    db.python(3, &document(3));
    assert_eq!(run_queued(&mut w), [second.job_id]);
    let (one, two) = (db.result(first.job_id), db.result(second.job_id));
    assert_eq!((two.order_key, two.root_job_id), (2, first.job_id));
    assert_eq!(stored_scores(&read_plan(&two)), priorities(&document(2)));
    // The previous job's result is the one read, by its id and its digest.
    let previous = db.record(second.job_id).previous.unwrap();
    assert_eq!(
        (previous.job_id, previous.output_sha256, previous.math_tick),
        (first.job_id.to_string(), one.output_sha256, 1)
    );
    // And with no row at all when it runs.
    let third = admit_one(&db);
    db.su.batch_execute("DELETE FROM math_main").unwrap();
    assert_eq!(run_queued(&mut w), [third.job_id]);
    let row = db.result(third.job_id);
    assert_eq!(stored_scores(&read_plan(&row)), priorities(&document(3)));
}

#[test]
fn routing_weights_output_names_every_input_and_the_skipped_count() {
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    db.python(1, &document(1));
    let first = admit_one(&db);
    run_queued(&mut w);
    assert_eq!(db.record(first.job_id).previous, None);
    assert_eq!(db.record(first.job_id).skipped_updates, 0);
    // Updates 2, 3 and 4 pass before the chain is looked at again.
    db.python(5, &document(5));
    let second = admit_one(&db);
    run_queued(&mut w);
    let row = db.result(second.job_id);
    let plan = read_plan(&row);
    let rule = RuleConfig::StoredWeights1;
    let record = db.record(second.job_id);
    // The capture: its digest (whose bytes are stored), its source id, the
    // tick and T.
    let capture = sha256_hex(&db.input(&record.capture.sha256));
    assert_eq!(record.capture.sha256, capture);
    assert_eq!(
        record.capture.source_id,
        format!("tick:5;capture:{capture}")
    );
    assert_eq!((record.capture.math_tick, record.capture.t), (5, 1005));
    // The rule, its canonical text and digest, in the record and the plan.
    assert_eq!(
        (record.rule.text.clone(), record.rule.sha256.clone()),
        (rule.to_plain(), rule_hex(&rule))
    );
    assert_eq!(plan.rule_digest(), &rule.digest());
    assert_eq!(plan.source().as_str(), record.plan_source);
    // The previous job, the skipped updates, k, the code.
    let previous = record.previous.clone().unwrap();
    assert_eq!(previous.job_id, first.job_id.to_string());
    assert_eq!(
        previous.output_sha256,
        db.result(first.job_id).output_sha256
    );
    assert_eq!((record.skipped_updates, record.every_updates), (3, 1));
    assert_eq!(
        (record.code_digest.as_str(), row.code_digest.as_str()),
        (CODE_DIGEST, CODE_DIGEST)
    );
    assert_eq!(
        (record.schema.as_str(), record.kind.as_str(), record.zid),
        (RUN_SCHEMA, "routing_weights", ZID)
    );
    assert_eq!(record.math_env, LABEL);
    assert_eq!(record.chain_key, row.chain_key.as_str());
    assert_eq!(record.manifest_sha256, second.manifest_digest);
    assert_eq!(
        row.facts,
        json!({"math_tick": 5, "skipped_updates": 3, "weights": 3, "stored_map": true})
    );
    // No participant of the document (11, 12, 15) is in what was stored.
    let text = String::from_utf8(record.bytes()).unwrap();
    assert!(!text.contains("in-conv") && !text.contains("members"));
}

/// Routing's step, with something done to the job while it computes.
struct During<F: Fn(&JobContext) -> Option<StepFailure> + Send + Sync> {
    inner: RoutingStep,
    with: F,
}

impl<F: Fn(&JobContext) -> Option<StepFailure> + Send + Sync> Step for During<F> {
    fn kind(&self) -> MathKind {
        MathKind::RoutingWeights
    }
    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }
    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        match (self.with)(job) {
            Some(failure) => Err(failure),
            None => self.inner.run(job, read),
        }
    }
}

fn during(
    with: impl Fn(&JobContext) -> Option<StepFailure> + Send + Sync + 'static,
) -> Box<dyn Step> {
    Box::new(During {
        inner: RoutingStep::new(SourceLimits::default()),
        with,
    })
}

#[test]
fn a_lost_lease_write_writes_nothing() {
    let mut db = Db::new();
    db.python(1, &document(1));
    let job = admit_one(&db);
    let su = url_for(&db.name, "postgres");
    // The lease runs out and the job is reaped while it computes.
    let mut w = db.worker_with(during(move |job| {
        let mut su = Client::connect(&su, NoTls).unwrap();
        su.execute(
            "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE env=$1 AND job_id=$2",
            &[&ENV, &job.job_id],
        )
        .unwrap();
        su.query_one("SELECT public.pq_reap('test',NULL,100,'math_compute')", &[])
            .unwrap();
        None
    }));
    let told = Arc::new(Mutex::new(0));
    let count = told.clone();
    w.after_commit(Box::new(move |_, _| *count.lock().unwrap() += 1));
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: job.job_id,
            outcome: Outcome::Fenced
        }
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'"),
        0
    );
    // Only what admission stored: the capture, the manifest and the frame.
    assert_eq!(db.count("SELECT count(*) FROM math_job_inputs"), 3);
    assert_eq!(*told.lock().unwrap(), 0, "nothing committed, nothing told");
    // Its one attempt is spent: the sweep stops the chain, and the next
    // update starts another.
    w.reap().unwrap();
    assert_eq!(db.job_state(job.job_id), "dead");
    assert_eq!(db.chain(job.root_job_id).state, ChainState::Stopped);
    db.python(2, &document(2));
    let next = admit_one(&db);
    assert_ne!(next.root_job_id, job.root_job_id);
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut w), [next.job_id]);
}

#[test]
fn permanent_failure_stops_the_chain_with_a_reason() {
    let mut db = Db::new();
    let (mut program, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    db.python(1, &document(1));
    let first = admit_one(&db);
    run_queued(&mut w);
    db.python(2, &document(2));
    let second = admit_one(&db);
    // The previous result is not the one the admission bound (no session of
    // the worker can do this; the tables refuse an update).
    db.su
        .batch_execute(
            "SET session_replication_role=replica;
             UPDATE math_job_results SET output='x', output_sha256=encode(sha256('x'),'hex');
             SET session_replication_role=DEFAULT;",
        )
        .unwrap();
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: second.job_id,
            outcome: Outcome::Failed {
                code: "routing_previous_mismatch".into(),
                state: "dead".into()
            }
        }
    );
    let c = db.chain(first.root_job_id);
    assert_eq!(c.state, ChainState::Stopped);
    assert!(
        c.state_reason
            .as_deref()
            .unwrap()
            .contains("routing_previous_mismatch"),
        "{c:?}"
    );
    assert_eq!(c.consecutive_failures, 1);
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 1);
    // Nothing on the same update; the next one starts a new chain, which a
    // tick that goes down supersedes while its job waits: the sweep cancels it.
    program.admit(&mut w).unwrap();
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    db.python(3, &document(3));
    let third = admit_one(&db);
    assert_eq!(third.previous_job_id, None);
    db.python(1, &document(1));
    let fourth = admit_one(&db);
    w.reap().unwrap();
    assert_eq!(db.job_state(third.job_id), "cancelled");
    assert_eq!(run_queued(&mut w), [fourth.job_id]);
}

#[test]
fn a_routing_job_has_one_attempt() {
    // A failure the step calls passing, and a panic: the job is dead at once,
    // never waiting for the queue's backoff.
    for fail in [Some("routing_reads_failed"), None] {
        let mut db = Db::new();
        db.python(1, &document(1));
        let job = admit_one(&db);
        let mut w = db.worker_with(during(move |_| match fail {
            Some(code) => Some(StepFailure::retry(code)),
            None => panic!("a step that panics"),
        }));
        let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
            panic!("idle")
        };
        let code = fail.unwrap_or("math_step_panicked");
        assert_eq!(
            outcome,
            Outcome::Failed {
                code: code.into(),
                state: "dead".into()
            }
        );
        assert_eq!(db.count("SELECT count(*) FROM polis_queue_attempts"), 1);
        assert_eq!(
            db.count("SELECT max_attempts::int8 FROM polis_queue_jobs"),
            1
        );
        assert_eq!(w.pass().unwrap(), Pass::Idle);
        let c = db.chain(job.root_job_id);
        assert_eq!(c.state, ChainState::Stopped);
        assert!(c.state_reason.unwrap().contains(code));
    }
}

/// A running program, stopped by its own process id however the test ends.
struct Running(std::process::Child);

impl Running {
    fn start(environment: &HashMap<String, String>) -> Self {
        Self(
            Command::new(PROGRAM)
                .env_clear()
                .envs(environment)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    /// SIGTERM, then its exit code and everything it logged.
    fn stop(mut self) -> (Option<i32>, String) {
        let pid = self.0.id().to_string();
        assert!(
            Command::new("kill")
                .args(["-TERM", &pid])
                .status()
                .unwrap()
                .success()
        );
        let mut log = String::new();
        std::io::Read::read_to_string(&mut self.0.stderr.take().unwrap(), &mut log).unwrap();
        (self.0.wait().unwrap().code(), log)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn completion_rechecks_its_chain_at_once() {
    let mut db = Db::new();
    // Python writes the next update while each job is still running: here,
    // in the moment its result is stored, up to update 5.
    db.su
        .batch_execute(
            "CREATE FUNCTION public.next_update() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
             BEGIN UPDATE public.math_main SET math_tick=math_tick+1,
               last_vote_timestamp=last_vote_timestamp+1, modified=modified+1
               WHERE zid=NEW.zid AND math_tick<5; RETURN NULL; END $$;
             CREATE TRIGGER next_update AFTER INSERT ON public.math_job_results
               FOR EACH ROW EXECUTE FUNCTION public.next_update();",
        )
        .unwrap();
    db.python(1, &document(1));
    // With an hour between polls, only a completion can lead to the next
    // admission.
    let environment = db.environment(
        &[RuleConfig::StoredWeights1],
        &[("POLIS_JOBS_POLL_SECONDS", "3600")],
    );
    let running = Running::start(&environment);
    let until = Instant::now() + Duration::from_secs(60);
    while db.count("SELECT count(*) FROM math_job_results") < 5 {
        assert!(Instant::now() < until, "{:?}", running.stop());
        std::thread::sleep(Duration::from_millis(50));
    }
    let (code, log) = running.stop();
    assert_eq!(code, Some(0), "{log}");
    // One chain of five jobs, one for each update.
    let ticks: Vec<i64> = db.scalar(
        "SELECT array_agg(order_key ORDER BY order_key) FROM math_job_results",
        &[],
    );
    assert_eq!(ticks, [1, 2, 3, 4, 5]);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert!(
        log.contains("admitted routing_weights job") && log.contains("tick 5 (0 skipped)"),
        "{log}"
    );
}

/// The documents the certification reads: the Python writer's own row of a
/// four-comment conversation, and the stored math of the two public
/// conversations.
fn documents() -> Vec<(&'static str, Value)> {
    let read = |path: PathBuf| -> Value {
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
    };
    let poller = read(repository().join("delphi/tests/poller/fixtures/math-main-priorities.json"));
    let mut out = vec![("the Python writer's row", poller["math_main"].clone())];
    for name in ["vw", "biodiversity"] {
        let folder = std::fs::read_dir(repository().join("delphi/real_data"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with(&format!("-{name}")))
            .unwrap();
        let blob = std::fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().ends_with("_math_blob.json"))
            .unwrap();
        out.push((name, read(blob)));
    }
    out
}

#[test]
fn the_stored_scores_equal_pythons_comment_priorities_at_the_same_update() {
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    let mut seen = 0;
    for (n, (name, document)) in documents().into_iter().enumerate() {
        let tick = 10 * (n as i64 + 1);
        db.python(tick, &document);
        let job = admit_one(&db);
        assert_eq!(run_queued(&mut w), [job.job_id], "{name}");
        // Python moves on; the stored scores are still update `tick`'s.
        let row = db.result(job.job_id);
        assert_eq!(row.order_key, tick);
        let (want, got) = (priorities(&document), stored_scores(&read_plan(&row)));
        assert!(!want.is_empty(), "{name}");
        assert_eq!(got, want, "{name}: every comment, bit for bit");
        seen += want.len();
    }
    assert_eq!(seen, 4 + 125 + 314);
}

/// The web loader's own statement, taken from its source.
fn loader_statement() -> String {
    let source = std::fs::read_to_string(
        repository().join("queue-rs/polis-api/src/routing_weights/load.rs"),
    )
    .unwrap();
    let at = "const READ_STATEMENT: &str = \"";
    let body = &source[source.find(at).unwrap() + at.len()..];
    body[..body.find("\";").unwrap()].replace("\\\n", "")
}

#[test]
fn the_stored_output_is_read_by_the_web_loaders_statement_and_reader() {
    let mut db = Db::new();
    let rules = [RuleConfig::StoredWeights1, RuleConfig::Uniform1, floor()];
    let (mut program, mut w) = db.program(&rules);
    for tick in [1, 2] {
        db.python(tick, &document(tick));
        program.admit(&mut w).unwrap();
        assert_eq!(run_queued(&mut w).len(), 3);
    }
    let statement = loader_statement();
    // As the loader's role: the view and nothing else.
    db.su
        .batch_execute("SET ROLE polis_routing_reader")
        .unwrap();
    for rule in rules {
        let key = routing_chain_key(ZID, LABEL, &rule.digest()).to_hex();
        let rows = db
            .su
            .query(
                &statement,
                &[
                    &ENV,
                    &vec![ZID],
                    &vec![key.clone()],
                    &(MAX_STORED_BYTES as i32),
                ],
            )
            .unwrap();
        assert_eq!(rows.len(), 1, "{rule:?}");
        let row = &rows[0];
        assert_eq!(row.get::<_, i64>("order_key"), 2);
        assert_eq!(row.get::<_, String>("chain_state"), "active");
        let output: Vec<u8> = row.get("output");
        assert_eq!(row.get::<_, String>("output_sha256"), sha256_hex(&output));
        let plan = StoredPlan::read(&output).unwrap();
        assert_eq!(plan.rule_digest(), &rule.digest());
        match (rule, plan.body()) {
            (RuleConfig::StoredWeights1, StoredBody::StoredWeights { .. }) => {
                assert_eq!(stored_scores(&plan), priorities(&document(2)));
            }
            (RuleConfig::Uniform1, StoredBody::Uniform) => {}
            (RuleConfig::SymmetricGicFloor2(_), StoredBody::Floor(f)) => {
                assert_eq!(f.scored().len() + f.unscored().len(), 3);
            }
            (rule, body) => panic!("{rule:?}: {body:?}"),
        }
    }
}

#[test]
fn the_program_off_opens_no_connection_and_exits_0() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let dsn = format!(
        "postgresql://x@127.0.0.1:{}/x",
        listener.local_addr().unwrap().port()
    );
    // Off: the math worker's own switches do not turn it on, and a setting it
    // would refuse is not read.
    for switch in [None, Some("0"), Some("true")] {
        let mut c = Command::new(PROGRAM);
        c.env_clear()
            .env("QUEUE_DATABASE_URL", &dsn)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("QUEUE_ENV", "NOT AN ENV")
            .env("POLIS_JOBS_ENABLED", "1")
            .env("POLIS_JOBS_MATH_WORKER", "1");
        if let Some(v) = switch {
            c.env(program::ENV_SWITCH, v);
        }
        let out = c.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{switch:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(
            listener.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    // On, with the same setting: refused, exit 2.
    let out = Command::new(PROGRAM)
        .env_clear()
        .env(program::ENV_SWITCH, "1")
        .env("QUEUE_DATABASE_URL", &dsn)
        .env("QUEUE_ENV", "NOT AN ENV")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(math::EXIT_CONFIG), "{out:?}");
}

#[test]
fn each_program_claims_and_admits_only_its_own_kinds() {
    let mut db = Db::new();
    // A PCA job of the same conversation, admitted as polis-jobs admits one.
    let pca_key = ChainKey::of(b"a pca chain");
    let pca = store::admit(
        &mut db.login(),
        ENV,
        &AdmitRequest {
            zid: ZID,
            kind: MathKind::Pca,
            chain_key: &pca_key,
            source_id: "tick:1;capture:x",
            order_key: 1,
            code_digest: CODE_DIGEST,
            priority: 1,
            max_attempts: 3,
            manifest: b"a pca manifest",
            expected_previous: None,
            inputs: &[],
            refused: None,
        },
    )
    .unwrap()
    .admitted()
    .unwrap();
    let kinds = "SELECT array_agg(DISTINCT kind ORDER BY kind) FROM math_job_chains";
    let mut started: Vec<Uuid> = vec![];
    // The routing program admits and runs routing weights, and nothing else.
    let (mut program, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    for tick in 1..=3 {
        db.python(tick, &document(tick));
        program.admit(&mut w).unwrap();
        started.extend(run_queued(&mut w));
    }
    assert_eq!(started.len(), 3);
    assert_eq!(db.job_state(pca.job_id), "queued");
    assert_eq!(
        db.scalar::<Vec<String>>(kinds, &[]),
        ["math_pca", "routing_weights"]
    );
    // polis-jobs' math program refuses a routing kind, alone or in a list.
    for with_routing in [
        "routing_weights",
        "math_pca,math_kmeans,math_repness,routing_weights",
    ] {
        match math::start(&db.math_config(with_routing), Steps::built()) {
            Err(StartError::Config(e)) => assert!(e.contains("routing_weights"), "{e}"),
            Err(e) => panic!("{e:?}"),
            Ok(_) => panic!("started with {with_routing}"),
        }
    }
    // With its own kinds it claims the PCA job and no routing job, and its
    // admission makes no routing chain.
    db.python(4, &document(4));
    let waiting = admit_one(&db);
    let mut m = math::start(
        &db.math_config("math_pca,math_kmeans,math_repness"),
        Steps::built(),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(m.claim().unwrap().unwrap().job_id, pca.job_id);
    assert!(m.claim().unwrap().is_none());
    let routing = "SELECT count(*) FROM math_job_admissions a JOIN math_job_chains c
        ON c.env=a.env AND c.root_job_id=a.root_job_id WHERE c.kind='routing_weights'";
    let before = db.count(routing);
    db.python(5, &document(5));
    m.admit(&MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    })
    .unwrap();
    assert_eq!(db.count(routing), before);
    assert_eq!(db.job_state(waiting.job_id), "queued");
    // Which the routing program then runs.
    assert_eq!(run_queued(&mut w), [waiting.job_id]);
}

#[test]
fn what_runs_after_a_commit_sees_the_result_and_cannot_change_the_outcome() {
    let mut db = Db::new();
    let (mut program, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    // It is told once for each job, on a connection outside any transaction,
    // when another session already reads the result.
    let told: Arc<Mutex<Vec<(i32, String, bool)>>> = Arc::default();
    let (to, other) = (told.clone(), url_for(&db.name, LOGIN));
    w.after_commit(Box::new(move |db, job| {
        // Refused inside a transaction block; outside one it only warns that
        // the table is not this login's.
        db.batch_execute("VACUUM public.math_job_results").unwrap();
        let seen = store::result(
            &mut Client::connect(&other, NoTls).unwrap(),
            ENV,
            job.job_id,
        )
        .unwrap()
        .is_some();
        to.lock()
            .unwrap()
            .push((job.zid, job.chain_key.as_str().to_owned(), seen));
    }));
    for tick in [1, 2] {
        db.python(tick, &document(tick));
        program.admit(&mut w).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);
    }
    let key = routing_chain_key(ZID, LABEL, &RuleConfig::StoredWeights1.digest()).to_hex();
    assert_eq!(
        *told.lock().unwrap(),
        [(ZID, key.clone(), true), (ZID, key, true)]
    );
    // One that panics leaves the job succeeded and the chain going on.
    w.after_commit(Box::new(|_, _| panic!("after the commit")));
    for tick in [3, 4] {
        db.python(tick, &document(tick));
        program.admit(&mut w).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);
    }
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 4);
}
