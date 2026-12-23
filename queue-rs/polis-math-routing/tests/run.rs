//! The routing weights program against a throwaway PostgreSQL 17 holding the
//! repository's whole release chain, applied by the migration runner: jobs
//! admitted by routing's own admission and run by its own step on the math
//! worker, and the program itself (`polis-routing-jobs`) as a process. The
//! worker's login is one role granted both `polis_queue_executor` and
//! `polis_math_worker`. Run with `--features jobs-integration` and
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../tests/support/teardown.rs"]
mod teardown;
#[path = "../../tests/support/timing.rs"]
mod timing;

use polis_math_routing::{
    CODE_DIGEST,
    admission::{self, PassReport},
    due::{self, Decision, Start},
    program::{self, Load, Notices, Routing},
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
            pace::Pace,
            store::{self, AdmitRequest, ChainKey, ChainState, JobContext, Output},
        },
    },
    math::sha256_hex,
};
use polis_routing_draw::{
    ConsensusForm, FloorParams, GicParams, MAX_STORED_BYTES, MetaPolicy, StoredBody, StoredPlan,
    StoredWeight, SymmetricGicParams, SymmetricParams,
    chain::{self, NOTIFY_CHANNEL, Notice, routing_chain_key},
};
use polis_routing_plan::{RuleConfig, SourceLimits};
use postgres::{Client, NoTls, fallible_iterator::FallibleIterator};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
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
        self.program_with(rules, &[])
    }

    fn program_with(&self, rules: &[RuleConfig], more: &[(&str, &str)]) -> (Routing, math::Worker) {
        let m = self.environment(rules, more);
        let (cfg, settings) = match program::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(cfg, settings) => (cfg, settings),
            Load::Disabled => panic!("off"),
        };
        let mut program = Routing::connected(&cfg, settings).unwrap();
        program.configure(&cfg).unwrap();
        let mut worker = math::start(&cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
        worker.after_commit(program.after_commit().unwrap());
        (program, worker)
    }

    /// The same worker with another step in place of routing's, and nothing
    /// that runs after a commit.
    fn worker_with(&self, step: Box<dyn Step>) -> math::Worker {
        self.worker_of(step, &[])
    }

    fn worker_of(&self, step: Box<dyn Step>, more: &[(&str, &str)]) -> math::Worker {
        let m = self.environment(&[RuleConfig::StoredWeights1], more);
        let cfg = match program::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(cfg, _) => cfg,
            Load::Disabled => panic!("off"),
        };
        math::start(&cfg, Steps::routing(step)).unwrap_or_else(|e| panic!("{e:?}"))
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

    /// The context a claim of this job gives its step, read through `store::job_context`.
    fn context(&mut self, job: Uuid) -> JobContext {
        let row = self
            .su
            .query_one(
                "SELECT r.run_id, r.input_sha256, r.config_sha256 FROM polis_queue_runs r
                 JOIN polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id
                 WHERE q.env=$1 AND q.job_id=$2",
                &[&ENV, &job],
            )
            .unwrap();
        let lease = polis_queue_adapter::jobs::math::store::Lease {
            env: ENV.into(),
            job_id: job,
            run_id: row.get(0),
            owner_id: Uuid::new_v4(),
            attempt_id: Uuid::new_v4(),
            lease_epoch: "1".into(),
            input_sha256: row.get(1),
            config_sha256: row.get(2),
        };
        store::job_context(&mut self.login(), &lease)
            .unwrap()
            .unwrap()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        teardown::database(Client::connect(&admin_url(), NoTls), &self.name, None);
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
    let _timer = timing::start();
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
    let _timer = timing::start();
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
    let _timer = timing::start();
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
        json!({
            "math_tick": 5, "skipped_updates": 3, "weights": 3, "stored_map": true,
            "last_vote_timestamp": 1005
        })
    );
    // No participant of the document (11, 12, 15) is in what was stored.
    let text = String::from_utf8(record.bytes()).unwrap();
    assert!(!text.contains("in-conv") && !text.contains("members"));
}

#[test]
fn tick_zero_without_priorities_publishes_an_absent_map() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut data = document(0);
    data.as_object_mut().unwrap().remove("comment-priorities");
    db.python(0, &data);
    db.su
        .batch_execute("UPDATE math_main SET modified=NULL")
        .unwrap();
    let job = admit_one(&db);
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut worker), [job.job_id]);
    let result = db.result(job.job_id);
    let plan = read_plan(&result);
    assert!(matches!(
        plan.body(),
        StoredBody::StoredWeights {
            map: None,
            entries: 0
        }
    ));
    assert_eq!(result.facts["math_tick"], 0);
    assert_eq!(result.facts["stored_map"], false);
    assert_eq!(result.facts["weights"], 0);
    assert_eq!(plan.source().as_str(), db.record(job.job_id).plan_source);
}

#[test]
fn restart_after_skipped_updates_keeps_the_capture_despite_same_tick_replacement() {
    let _timer = timing::start();
    use polis_math_routing::{capture::RoutingCapture, decode};

    let mut db = Db::new();
    let rule = RuleConfig::StoredWeights1;
    let (_, mut worker) = db.program(&[rule]);
    db.python(2, &document(2));
    let first = admit_one(&db);
    assert_eq!(run_queued(&mut worker), [first.job_id]);

    let mut data = document(6);
    data["tids"] = json!([3, 7, 1, 12]);
    data["pca"]["comment-extremity"] = json!([0.5, 0.0, 1.25, 0.0]);
    data["group-votes"]["0"]["votes"]["12"] = json!({"A": 0, "D": 0, "S": 0});
    data["comment-priorities"]["12"] = json!(0.125);
    data["comment-priorities"]["1"] = json!(2.75); // metadata
    db.python(6, &data);
    let second = admit_one(&db);
    drop(worker);

    // Even the row times match. Only the captured projection distinguishes them.
    let mut replaced = data.clone();
    replaced["comment-priorities"]["12"] = json!(0.5);
    db.python(6, &replaced);
    let current =
        RoutingCapture::read(&mut db.su, ZID, LABEL, settings(&[rule]).max_capture_bytes).unwrap();
    let frames = decode::frames(&current, &rule, &SourceLimits::default()).unwrap();
    let (_, mut restarted) = db.program(&[rule]);
    assert_eq!(run_queued(&mut restarted), [second.job_id]);
    let row = db.result(second.job_id);
    let plan = read_plan(&row);
    assert_eq!(stored_scores(&plan), priorities(&data));
    assert_ne!(plan.source(), frames.source());
    assert_eq!(row.facts["skipped_updates"], 3);
    assert_eq!(row.facts["math_tick"], 6);
    assert_eq!(db.record(second.job_id).plan_source, plan.source().as_str());
    nothing_due(&db);
}

#[test]
fn a_changed_priority_stops_the_job_without_publishing_or_notifying() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut listener = Listener::new(&db);
    db.python(2, &document(2));
    let job = admit_one(&db);
    let mut step = RoutingStep::new(SourceLimits::default());
    step.change_stored_weights = Some(|bytes| {
        // Change the low bit of the last number, leaving both source ids intact.
        *bytes.last_mut().unwrap() ^= 1;
        assert!(StoredPlan::read(bytes).is_ok());
    });
    let mut worker = db.worker_with(Box::new(step));
    let notices = Arc::new(Notices::default());
    worker.after_commit(program::notify(notices.clone()));
    let reason = "routing_stored_weights_mismatch";
    assert_eq!(
        worker.pass().unwrap(),
        Pass::Ran {
            job_id: job.job_id,
            outcome: Outcome::Failed {
                code: reason.into(),
                state: "dead".into()
            },
        }
    );
    let chain = db.chain(job.root_job_id);
    assert_eq!(chain.state, ChainState::Stopped);
    assert_eq!(chain.last_failure_reason.as_deref(), Some(reason));
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
    assert_eq!(
        db.count("SELECT count(*) FROM math_routing_weights_latest"),
        0
    );
    assert_eq!(counts(&notices), (0, 0, 0));
    listener.nothing_more(&mut db);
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
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let job = admit_one(&db);
    let su = url_for(&db.name, "postgres");
    // The lease runs out and the job is reaped while it computes.
    let mut w = db.worker_with(during(move |job| {
        let mut su = Client::connect(&su, NoTls).unwrap();
        su.execute(
            "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE env=$1 AND job_id=$2",
            &[&ENV, &job.job_id()],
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
    let _timer = timing::start();
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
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
    nothing_due(&db);
    db.python(3, &document(3));
    nothing_due(&db);
}

#[test]
fn a_failed_rule_stays_stopped_across_updates_and_worker_restarts_until_rearmed() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let mut failing = db.worker_with(during(|_| {
        Some(StepFailure::permanent("routing_plan_refused"))
    }));
    assert_eq!(
        failing.pass().unwrap(),
        Pass::Ran {
            job_id: first.job_id,
            outcome: Outcome::Failed {
                code: "routing_plan_refused".into(),
                state: "dead".into()
            },
        }
    );
    drop(failing);
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Stopped);

    let stopped = settings(&[RuleConfig::StoredWeights1]);
    let environment = db.environment(&[RuleConfig::StoredWeights1, RuleConfig::Uniform1], &[]);
    let healthy = routing_chain_key(ZID, LABEL, &RuleConfig::Uniform1.digest()).to_hex();
    let url = url_for(&db.name, LOGIN);
    let mut no_capture = ReadPool::new(
        move || Ok(Client::connect(&url, NoTls)?),
        || panic!("a stopped rule asked for a capture"),
    );
    // Four process lifetimes, with three restarts between them.
    for ticks in [2..=4, 5..=7, 8..=9, 10..=11] {
        let worker = Running::start(&environment);
        for tick in ticks {
            db.python(tick, &document(tick));
            let report = admission::pass(&mut db.login(), &mut no_capture, &stopped).unwrap();
            assert_eq!(report, PassReport::default());
            let until = Instant::now() + Duration::from_secs(30);
            while !db.scalar::<bool>(
                "SELECT EXISTS (SELECT FROM math_job_results WHERE chain_key=$1 AND order_key=$2)",
                &[&healthy, &tick],
            ) {
                assert!(
                    Instant::now() < until,
                    "other rule did not finish update {tick}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let (status, log) = worker.stop();
        assert_eq!(status, Some(0), "{log}");
    }
    assert_eq!(
        db.scalar::<i64>(
            "SELECT count(*) FROM math_job_chains WHERE chain_key=$1",
            &[&first.chain_key.as_str()]
        ),
        1
    );
    assert_eq!(db.scalar::<i64>("SELECT count(*) FROM math_job_results WHERE chain_key=$1 AND order_key BETWEEN 2 AND 11",
        &[&healthy]), 10);

    // The queue login supersedes precisely the stopped root it inspected.
    let mut operator = db.login();
    let rearm = "UPDATE public.math_job_chains SET state='superseded', updated_at=clock_timestamp()
                 WHERE env=$1 AND root_job_id=$2 AND zid=$3 AND kind='routing_weights'
                   AND chain_key=$4 AND state='stopped' AND last_failure_reason=$5";
    let mut rearm_for = |key: &str| {
        operator
            .execute(
                rearm,
                &[
                    &ENV,
                    &first.root_job_id,
                    &ZID,
                    &key,
                    &"routing_plan_refused",
                ],
            )
            .unwrap()
    };
    assert_eq!(rearm_for(&healthy), 0);
    assert_eq!(rearm_for(first.chain_key.as_str()), 1);
    assert_eq!(rearm_for(first.chain_key.as_str()), 0);
    let next = admit_one(&db);
    assert_ne!(next.root_job_id, first.root_job_id);
    assert_eq!((next.math_tick, next.previous_job_id), (11, None));
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut worker), [next.job_id]);
    assert_eq!(db.result(next.job_id).order_key, 11);
}

#[test]
fn a_routing_job_has_one_attempt() {
    let _timer = timing::start();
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
        if let Err(error) = self.0.kill().and_then(|()| self.0.wait()) {
            teardown::failed(&format!("stop test process: {error}"));
        }
    }
}

#[test]
fn completion_rechecks_its_chain_at_once() {
    let _timer = timing::start();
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
    let _timer = timing::start();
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
    let _timer = timing::start();
    let mut db = Db::new();
    let rules = [RuleConfig::StoredWeights1, RuleConfig::Uniform1, floor()];
    let (mut program, mut w) = db.program(&rules);
    for tick in [1, 2] {
        db.python(tick, &document(tick));
        program.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 3);
    }
    let statement = loader_statement();
    // As the loader's role: the view and nothing else.
    db.su
        .batch_execute("SET ROLE polis_routing_latest_reader")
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
    let _timer = timing::start();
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
        program.admit(&mut w, &mut Pace::none()).unwrap();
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
    let _timer = timing::start();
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
            job.job_id(),
        )
        .unwrap()
        .is_some();
        to.lock()
            .unwrap()
            .push((job.zid(), job.chain_key().as_str().to_owned(), seen));
    }));
    for tick in [1, 2] {
        db.python(tick, &document(tick));
        program.admit(&mut w, &mut Pace::none()).unwrap();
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
        program.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);
    }
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 4);
}

#[test]
fn the_result_names_the_build_that_ran_the_job() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let job = admit_one(&db);
    // An earlier build admitted it: update the stored manifest and bound frame
    // in the fixture, then load the verified context through `store::job_context`.
    let orig = db.context(job.job_id);
    let mut manifest: Value = serde_json::from_slice(orig.manifest()).unwrap();
    let earlier = "ab".repeat(32);
    assert_eq!(manifest["code_digest"], json!(CODE_DIGEST));
    manifest["code_digest"] = json!(earlier);
    let new_manifest = serde_json::to_vec(&manifest).unwrap();
    let new_manifest_sha = store::put_input(&mut db.su, ENV, orig.zid(), &new_manifest).unwrap();
    let (run_id, old_cfg): (Uuid, String) = {
        let r = db
            .su
            .query_one(
                "SELECT r.run_id, r.config_sha256 FROM polis_queue_runs r                  JOIN polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id                  WHERE q.env=$1 AND q.job_id=$2",
                &[&ENV, &job.job_id],
            )
            .unwrap();
        (r.get(0), r.get(1))
    };
    let mut frame: Value = serde_json::from_slice(&db.input(&old_cfg)).unwrap();
    frame["manifest_sha256"] = json!(new_manifest_sha);
    let new_frame = serde_json::to_vec(&frame).unwrap();
    let new_cfg_sha = store::put_input(&mut db.su, ENV, orig.zid(), &new_frame).unwrap();
    db.su
        .execute(
            "UPDATE polis_queue_runs SET input_sha256=$1, config_sha256=$2
             WHERE env=$3 AND run_id=$4",
            &[&new_manifest_sha, &new_cfg_sha, &ENV, &run_id],
        )
        .unwrap();
    let ctx = db.context(job.job_id);
    let step = RoutingStep::new(SourceLimits::default());
    let read = step.read(&mut db.login(), &ctx).unwrap();
    let out = step.run(&ctx, read).unwrap();
    assert_eq!(out.code_digest, CODE_DIGEST);
    let record = RunRecord::parse(&out.input.unwrap()).unwrap();
    assert_eq!(record.code_digest, CODE_DIGEST);
}

// ---------------------------------------------------------------- a lost job

/// What a job whose process died leaves: its lease ends, and the reaper of
/// any worker of the class ends it.
fn expire(su: &mut Client, job: Uuid) {
    su.execute(
        "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE env=$1 AND job_id=$2",
        &[&ENV, &job],
    )
    .unwrap();
    su.query_one("SELECT public.pq_reap('test',NULL,100,'math_compute')", &[])
        .unwrap();
}

/// Claims the one waiting job and loses it.
fn lose(db: &mut Db, w: &mut math::Worker) -> Uuid {
    let job = w.claim().unwrap().expect("a job to lose").job_id;
    expire(&mut db.su, job);
    assert_eq!(db.job_state(job), "dead");
    job
}

/// Nothing is due, however often it is asked.
fn nothing_due(db: &Db) {
    for _ in 0..3 {
        let report = admit(db, &settings(&[RuleConfig::StoredWeights1]));
        assert!(report.acted.is_empty(), "{report:?}");
    }
}

/// What another build would decide from the stored rows.
fn decided_by(db: &Db, code: &str) -> Decision {
    let s = settings(&[RuleConfig::StoredWeights1]);
    let views = due::read_views(&mut db.login(), &s).unwrap();
    due::decide(&views[0], s.every_updates, code)
}

#[test]
fn late_timeout_after_reaping_preserves_recovery() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let url = url_for(&db.name, "postgres");
    let mut late = db.worker_of(
        during(move |ctx| {
            expire(&mut Client::connect(&url, NoTls).unwrap(), ctx.job_id());
            std::thread::sleep(Duration::from_secs(2));
            None
        }),
        &[("POLIS_JOBS_MATH_STEP_MAX_SECONDS", "routing_weights=1")],
    );
    assert_eq!(
        late.pass().unwrap(),
        Pass::Ran {
            job_id: first.job_id,
            outcome: Outcome::Fenced
        }
    );
    assert_eq!(db.chain(first.root_job_id).last_failure_reason, None);
    assert!(db.scalar::<bool>(
        "SELECT outcome='expired' AND error_code='lease_expired'
         AND process_exit_confirmed_at IS NOT NULL FROM polis_queue_attempts WHERE env=$1 AND job_id=$2",
        &[&ENV, &first.job_id],
    ));
    let repeat = admit_one(&db);
    assert!(repeat.after_a_lost_job);
    let (_, mut healthy) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut healthy), [repeat.job_id]);
    assert_eq!(db.result(repeat.job_id).order_key, 1);
    nothing_due(&db);
}

#[test]
fn pruning_a_reaped_successor_while_its_former_owner_reports_failure() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let root = admit_one(&db);
    let (_, mut healthy) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut healthy), [root.job_id]);
    db.python(2, &document(2));
    let tail = admit_one(&db);
    assert_eq!(tail.previous_job_id, Some(root.job_id));
    let mut late = db.worker_with(during(|_| Some(StepFailure::permanent("late_failure"))));
    let lease = late.claim().unwrap().unwrap();
    assert_eq!(lease.job_id, tail.job_id);
    expire(&mut db.su, tail.job_id);
    assert_eq!(db.job_state(tail.job_id), "dead");
    let writer: i32 = late
        .db()
        .unwrap()
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);

    let mut prune = db.su.transaction().unwrap();
    prune
        .query_one(
            "SELECT job_id FROM polis_queue_jobs WHERE env=$1 AND job_id=$2 FOR UPDATE",
            &[&ENV, &tail.job_id],
        )
        .unwrap();
    let owner = std::thread::spawn(move || late.run_claimed(&lease));
    let until = Instant::now() + Duration::from_secs(4);
    while !prune
        .query_one(
            "SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))",
            &[&writer],
        )
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(
            Instant::now() < until,
            "the former owner never waited for the pruner"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let deleted: String = prune
        .query_one("SELECT math_job_delete($1,$2)", &[&ENV, &tail.job_id])
        .unwrap()
        .get(0);
    assert_eq!(deleted, "deleted");
    prune.commit().unwrap();
    assert_eq!(owner.join().unwrap().unwrap(), Outcome::Fenced);
    let chain = db.chain(root.job_id);
    assert_eq!(chain.last_failure_reason, None);
    assert_eq!(chain.consecutive_failures, 0);
}

// Hold the run, let the real failure transaction lock its job and ask for
// that run, then enter the released cancellation RPC from the run holder.
fn cancel_during_failure(rounds: usize, detector: &str, current_version: bool) {
    let mut db = Db::new();
    db.python(1, &document(1));
    let job = admit_one(&db);
    let old_version: i64 = db.scalar(
        "SELECT mgmt_version FROM polis_queue_jobs WHERE job_id=$1",
        &[&job.job_id],
    );
    db.su
        .batch_execute(&format!(
            "ALTER DATABASE {} SET deadlock_timeout='{detector}'",
            db.name
        ))
        .unwrap();
    let mut worker = db.worker_with(during(|_| {
        Some(StepFailure::permanent("routing_plan_refused"))
    }));
    let lease = worker.claim().unwrap().unwrap();
    let version = if current_version {
        db.scalar(
            "SELECT mgmt_version FROM polis_queue_jobs WHERE job_id=$1",
            &[&job.job_id],
        )
    } else {
        old_version
    };
    let before = queue_row(&mut db.su, job.job_id);
    let pid: i32 = worker
        .db()
        .unwrap()
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut peer = db.su.transaction().unwrap();
    peer.batch_execute("SET LOCAL deadlock_timeout='4s'; SET LOCAL statement_timeout='8s'")
        .unwrap();
    peer.query_one(
        "SELECT run_id FROM polis_queue_runs WHERE env=$1 AND run_id=$2 FOR UPDATE",
        &[&ENV, &lease.run_id],
    )
    .unwrap();
    let owner = std::thread::spawn(move || worker.run_claimed(&lease));
    for round in 1..=rounds {
        let until = Instant::now() + Duration::from_secs(5);
        while !peer
            .query_one("SELECT pg_backend_pid()=ANY(pg_blocking_pids($1))", &[&pid])
            .unwrap()
            .get::<_, bool>(0)
        {
            assert!(
                !owner.is_finished() && Instant::now() < until,
                "failure did not request the run again"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut cancel = peer.transaction().unwrap();
        let answer: Value = cancel
            .query_one("SELECT pq_cancel($1,$2,$3)", &[&ENV, &job.job_id, &version])
            .unwrap()
            .get(0);
        assert_eq!(
            answer["outcome"],
            if current_version {
                "cancelled"
            } else {
                "conflict"
            }
        );
        // Release the job acquired by the stale check. Keep the outer run
        // lock if another cycle is to be forced.
        if round < rounds {
            cancel.rollback().unwrap();
        } else {
            cancel.commit().unwrap();
        }
    }
    peer.commit().unwrap();
    let outcome = owner.join().unwrap().unwrap();
    if current_version {
        assert_eq!(outcome, Outcome::Fenced);
        assert_eq!(db.job_state(job.job_id), "cancelled");
        let chain = db.chain(job.root_job_id);
        assert_eq!(chain.consecutive_failures, 0);
        assert_eq!(chain.last_failure_reason, None);
    } else if rounds == 1 {
        assert_eq!(
            outcome,
            Outcome::Failed {
                code: "routing_plan_refused".into(),
                state: "dead".into()
            }
        );
        let chain = db.chain(job.root_job_id);
        assert_eq!(chain.state, ChainState::Stopped);
        assert_eq!(chain.consecutive_failures, 1);
        assert_eq!(
            chain.last_failure_reason.as_deref(),
            Some("routing_plan_refused")
        );
        assert_eq!(
            chain.state_reason,
            Some(format!("job {} is dead: routing_plan_refused", job.job_id))
        );
        assert!(db.scalar::<bool>("SELECT state='dead' AND last_error_code='routing_plan_refused' FROM polis_queue_jobs WHERE job_id=$1", &[&job.job_id]));
    } else {
        assert_eq!(outcome, Outcome::Uncertain);
        assert_eq!(queue_row(&mut db.su, job.job_id), before);
        let chain = db.chain(job.root_job_id);
        assert_eq!(chain.state, ChainState::Active);
        assert_eq!(chain.consecutive_failures, 0);
        assert_eq!(chain.last_failure_reason, None);
        assert!(db.scalar::<bool>("SELECT outcome='running' AND ended_at IS NULL AND process_exit_confirmed_at IS NULL FROM polis_queue_attempts WHERE job_id=$1", &[&job.job_id]));
        expire(&mut db.su, job.job_id);
        assert!(admit_one(&db).after_a_lost_job);
    }
    let expected = if detector == "5s" { 0 } else { rounds as i64 };
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let count: i64 = db.scalar(
            "SELECT deadlocks FROM pg_stat_database WHERE datname=current_database()",
            &[],
        );
        if count == expected {
            break;
        }
        assert!(
            Instant::now() < until,
            "observed {count} deadlocks, expected {expected}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn routing_failure_retries_a_cancellation_deadlock() {
    let _timer = timing::start();
    cancel_during_failure(1, "40ms", false);
}

#[test]
fn routing_failure_retries_its_own_lock_timeout() {
    let _timer = timing::start();
    cancel_during_failure(1, "5s", false);
}

#[test]
fn repeated_cancellation_deadlocks_leave_the_running_attempt_for_reaping() {
    let _timer = timing::start();
    cancel_during_failure(3, "40ms", false);
}

#[test]
fn routing_failure_retries_and_fences_after_a_current_cancellation() {
    let _timer = timing::start();
    cancel_during_failure(1, "40ms", true);
}

#[test]
fn chain_write_failure_rolls_back_the_queue_failure() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let mut w = db.worker_with(during(|_| {
        Some(StepFailure::permanent("routing_plan_refused"))
    }));
    let lease = w.claim().unwrap().unwrap();
    // Force the increment to fail after the queue accepts the attempt.
    db.su
        .execute(
            "UPDATE math_job_chains SET consecutive_failures=2147483647 WHERE root_job_id=$1",
            &[&first.root_job_id],
        )
        .unwrap();
    let failed = w.run_claimed(&lease);
    assert_eq!(db.job_state(first.job_id), "running");
    assert!(failed.is_err());
    db.su
        .execute(
            "UPDATE math_job_chains SET consecutive_failures=0 WHERE root_job_id=$1",
            &[&first.root_job_id],
        )
        .unwrap();
    assert!(matches!(
        w.run_claimed(&lease).unwrap(),
        Outcome::Failed { .. }
    ));
    assert_eq!(
        db.chain(first.root_job_id).last_failure_reason.as_deref(),
        Some("routing_plan_refused")
    );
    nothing_due(&db);
}

#[test]
fn a_refused_context_uses_the_routing_programs_atomic_failure() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let root = admit_one(&db);
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    let lease = worker.claim().unwrap().unwrap();
    db.su
        .execute(
            "UPDATE math_job_admissions SET source_id='different' WHERE job_id=$1",
            &[&root.job_id],
        )
        .unwrap();
    db.su
        .execute(
            "UPDATE math_job_chains SET consecutive_failures=2147483647 WHERE root_job_id=$1",
            &[&root.root_job_id],
        )
        .unwrap();
    assert!(worker.run_claimed(&lease).is_err());
    assert_eq!(db.job_state(root.job_id), "running");
    db.su
        .execute(
            "UPDATE math_job_chains SET consecutive_failures=0 WHERE root_job_id=$1",
            &[&root.root_job_id],
        )
        .unwrap();
    assert_eq!(
        worker.run_claimed(&lease).unwrap(),
        Outcome::Failed {
            code: "math_admission_frame_mismatch".into(),
            state: "dead".into(),
        }
    );
    let chain = db.chain(root.root_job_id);
    assert_eq!(chain.consecutive_failures, 1);
    assert_eq!(
        chain.last_failure_reason.as_deref(),
        Some("math_admission_frame_mismatch")
    );
}

#[test]
fn stale_rewind_after_queue_failure_keeps_the_failed_root() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(&[RuleConfig::StoredWeights1]);
    db.python(2, &document(2));
    let first = admit_one(&db);
    db.python(1, &document(1));
    let saved = due::due(&mut db.login(), &s).unwrap().remove(0);
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    let lease = w.claim().unwrap().unwrap();
    let epoch: i64 = lease.lease_epoch.parse().unwrap();
    let reply: Value = db.scalar(
        "SELECT pq_end_attempt($1,$2,$3,$4,$5,'permanent','routing_plan_refused',true)",
        &[
            &ENV,
            &first.job_id,
            &lease.owner_id,
            &lease.attempt_id,
            &epoch,
        ],
    );
    assert_eq!(reply["outcome"], "dead");
    let url = url_for(&db.name, LOGIN);
    let capture_url = url.clone();
    let mut pool = ReadPool::new(
        move || Ok(Client::connect(&url, NoTls)?),
        move || Ok(Client::connect(&capture_url, NoTls)?),
    );
    let acted = admission::act(&mut db.login(), &mut pool, &s, &saved).unwrap();
    assert!(
        matches!(acted.outcome, admission::Outcome::Skipped(_)),
        "{acted:?}"
    );
    admit(&db, &s);
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Stopped);
    assert_eq!(
        db.chain(first.root_job_id).last_failure_reason.as_deref(),
        Some("routing_plan_refused")
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
}

#[test]
fn a_job_lost_at_the_last_update_is_done_again_once() {
    let _timer = timing::start();
    // The chain's first job, and a later one; stopped by the sweep first, or
    // by the due query itself.
    for (later, swept) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut db = Db::new();
        let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
        db.python(1, &document(1));
        let mut last = 1;
        if later {
            admit_one(&db);
            run_queued(&mut w);
            last = 2;
            db.python(last, &document(last));
        }
        let lost = admit_one(&db);
        assert_eq!(lose(&mut db, &mut w), lost.job_id);
        if swept {
            w.reap().unwrap();
            assert_eq!(db.chain(lost.root_job_id).state, ChainState::Stopped);
        }
        // Nothing recorded why: nobody lived to.
        assert_eq!(db.chain(lost.root_job_id).last_failure_reason, None);
        // Another process, asked after a restart: the same update, once.
        let again = admit_one(&db);
        assert!(again.after_a_lost_job && !lost.after_a_lost_job);
        assert_eq!(
            (
                again.math_tick,
                again.previous_job_id,
                again.skipped_updates
            ),
            (last, None, 0)
        );
        assert_ne!(again.root_job_id, lost.root_job_id);
        assert_eq!(again.capture_digest, lost.capture_digest);
        assert_eq!(
            again.source_id,
            format!("{};again:{}", lost.source_id, &CODE_DIGEST[..12])
        );
        assert_eq!(db.chain(lost.root_job_id).state, ChainState::Stopped);
        nothing_due(&db);
        assert_eq!(run_queued(&mut w), [again.job_id]);
        let row = db.result(again.job_id);
        assert_eq!(row.order_key, last);
        assert_eq!(stored_scores(&read_plan(&row)), priorities(&document(last)));
        // The record names the update as any job's does.
        assert_eq!(db.record(again.job_id).capture.source_id, lost.source_id);
        nothing_due(&db);
        // And the chain goes on from it.
        db.python(last + 1, &document(last + 1));
        let next = admit_one(&db);
        assert_eq!(next.previous_job_id, Some(again.job_id));
        assert!(!next.source_id.contains("again"));
        assert_eq!(run_queued(&mut w), [next.job_id]);
    }
}

#[test]
fn a_second_loss_at_one_update_waits_for_the_next_input() {
    let _timer = timing::start();
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    for tick in [1, 2] {
        // Lost every time: one repeat for each update, then nothing.
        db.python(tick, &document(tick));
        let first = admit_one(&db);
        assert!(!first.after_a_lost_job);
        lose(&mut db, &mut w);
        assert!(admit_one(&db).after_a_lost_job);
        lose(&mut db, &mut w);
        w.reap().unwrap();
        // Days later, and by another process: the same answer.
        db.su
            .batch_execute(
                "UPDATE math_job_chains SET created_at=created_at-interval '9 days', updated_at=updated_at-interval '9 days'",
            )
            .unwrap();
        let report = admit(&db, &settings(&[RuleConfig::StoredWeights1]));
        assert!(report.acted.is_empty(), "{report:?}");
        nothing_due(&db);
        assert_eq!(
            db.count("SELECT count(*) FROM math_job_admissions"),
            2 * tick
        );
    }
    db.python(3, &document(3));
    let next = admit_one(&db);
    assert_eq!(run_queued(&mut w), [next.job_id]);
}

#[test]
fn a_refused_update_is_not_done_again() {
    let _timer = timing::start();
    for code in [Some("routing_plan_refused"), None] {
        let mut db = Db::new();
        db.python(1, &document(1));
        let job = admit_one(&db);
        let mut w = db.worker_with(during(move |_| match code {
            Some(code) => Some(StepFailure::permanent(code)),
            None => panic!("a step that panics"),
        }));
        assert!(matches!(w.pass().unwrap(), Pass::Ran { .. }));
        assert_eq!(
            db.chain(job.root_job_id).last_failure_reason.as_deref(),
            Some(code.unwrap_or("math_step_panicked"))
        );
        nothing_due(&db);
        // A previous worker may have committed the queue error alone.
        db.su
            .batch_execute("UPDATE math_job_chains SET last_failure_reason=NULL")
            .unwrap();
        let report = admit(&db, &settings(&[RuleConfig::StoredWeights1]));
        assert!(report.admitted().is_empty(), "{report:?}");
        assert_eq!(
            db.chain(job.root_job_id).last_failure_reason.as_deref(),
            Some(code.unwrap_or("math_step_panicked"))
        );
        nothing_due(&db);
        assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 1);
    }
}

#[test]
fn a_job_the_database_went_away_under_is_done_again_once() {
    let _timer = timing::start();
    for reason in due::LOST_REASONS {
        let mut db = Db::new();
        db.python(1, &document(1));
        let job = admit_one(&db);
        let mut w = db.worker_with(during(move |_| Some(StepFailure::retry(reason))));
        assert!(matches!(w.pass().unwrap(), Pass::Ran { .. }));
        assert_eq!(
            db.chain(job.root_job_id).last_failure_reason.as_deref(),
            Some(reason)
        );
        assert!(admit_one(&db).after_a_lost_job);
        assert!(matches!(w.pass().unwrap(), Pass::Ran { .. }));
        nothing_due(&db);
        assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 2);
    }
}

#[test]
fn a_new_build_redoes_a_lost_root() {
    let _timer = timing::start();
    let other = "ab".repeat(32);
    let mut db = Db::new();
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    db.python(1, &document(1));
    admit_one(&db);
    for _ in 0..2 {
        // This build's job, then its one repeat: a new build is due after either.
        lose(&mut db, &mut w);
        w.reap().unwrap();
        assert!(
            matches!(
                decided_by(&db, &other),
                Decision::Act {
                    end: None,
                    start: Some(Start::Root)
                }
            ),
            "{:?}",
            decided_by(&db, &other)
        );
        if matches!(decided_by(&db, CODE_DIGEST), Decision::Act { .. }) {
            admit_one(&db);
        }
    }
    assert!(matches!(decided_by(&db, CODE_DIGEST), Decision::NotDue(_)));
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 2);
}

/// Once the repeat has run and returned a terminal failure it is stopped too.
#[test]
fn a_new_build_does_not_rearm_a_terminal_failure() {
    let _timer = timing::start();
    let other = "ab".repeat(32);
    for lost_first in [false, true] {
        let mut db = Db::new();
        let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
        db.python(1, &document(1));
        admit_one(&db);
        run_queued(&mut w);
        db.python(2, &document(2));
        let mut job = admit_one(&db);
        if lost_first {
            lose(&mut db, &mut w);
            job = admit_one(&db);
            assert!(job.after_a_lost_job);
        }
        let mut refusing = db.worker_with(during(|_| {
            Some(StepFailure::permanent("routing_plan_refused"))
        }));
        assert!(matches!(refusing.pass().unwrap(), Pass::Ran { .. }));
        let chain = db.chain(job.root_job_id);
        assert_eq!(
            chain.last_failure_reason.as_deref(),
            Some("routing_plan_refused")
        );
        nothing_due(&db);
        assert!(matches!(decided_by(&db, &other), Decision::NotDue(_)));
        db.python(3, &document(3));
        assert!(matches!(decided_by(&db, &other), Decision::NotDue(_)));
    }
}

// ---------------------------------------------------------------- the notice

fn stored_key() -> chain::ChainKey {
    routing_chain_key(ZID, LABEL, &RuleConfig::StoredWeights1.digest())
}

/// A session that listens and reads as the web loader does: its role, its
/// channel, its statement and the shared notice type.
struct Listener {
    client: Client,
    statement: String,
}

impl Listener {
    fn new(db: &Db) -> Self {
        let mut client = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        client
            .batch_execute(&format!(
                "SET ROLE polis_routing_latest_reader; LISTEN {NOTIFY_CHANNEL}"
            ))
            .unwrap();
        Self {
            client,
            statement: loader_statement(),
        }
    }

    /// The next notification's payload.
    fn next(&mut self) -> String {
        let n = self
            .client
            .notifications()
            .timeout_iter(Duration::from_secs(30))
            .next()
            .unwrap()
            .expect("a notification");
        assert_eq!(n.channel(), NOTIFY_CHANNEL);
        n.payload().to_owned()
    }

    /// Nothing was sent since the last one read: notifications arrive in the
    /// order their transactions committed, so a mark sent now comes first.
    fn nothing_more(&mut self, db: &mut Db) {
        let mark = Uuid::new_v4().to_string();
        db.su
            .execute("SELECT pg_notify($1,$2)", &[&NOTIFY_CHANNEL, &mark])
            .unwrap();
        assert_eq!(self.next(), mark);
    }

    /// The newest result of the chain, read as the loader reads it.
    fn newest(&mut self) -> (i64, StoredPlan) {
        let row = self
            .client
            .query_one(
                &self.statement,
                &[
                    &ENV,
                    &vec![ZID],
                    &vec![stored_key().to_hex()],
                    &(MAX_STORED_BYTES as i32),
                ],
            )
            .unwrap();
        let output: Vec<u8> = row.get("output");
        (row.get("order_key"), StoredPlan::read(&output).unwrap())
    }
}

fn counts(n: &Notices) -> (u64, u64, u64) {
    (
        n.sent.load(Ordering::Relaxed),
        n.failed.load(Ordering::Relaxed),
        n.unmade.load(Ordering::Relaxed),
    )
}

#[test]
fn completion_notifies_once_after_commit() {
    let _timer = timing::start();
    let mut db = Db::new();
    // A commit that takes a while: a notice sent before it would be read here
    // while the result is not there yet.
    db.su
        .batch_execute(
            "CREATE FUNCTION public.slow_commit() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_sleep(0.3); RETURN NULL; END $$;
             CREATE CONSTRAINT TRIGGER slow_commit AFTER INSERT ON public.math_job_results
               DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.slow_commit();",
        )
        .unwrap();
    let mut listener = Listener::new(&db);
    // The program itself, as a process.
    let running = Running::start(&db.environment(&[RuleConfig::StoredWeights1], &[]));
    for tick in 1..=3 {
        db.python(tick, &document(tick));
        let payload = listener.next();
        let (order_key, plan) = listener.newest();
        assert_eq!(order_key, tick, "the result the notice is of");
        assert_eq!(stored_scores(&plan), priorities(&document(tick)));
        assert_eq!(Notice::parse(&payload).unwrap().chain_key, stored_key());
        listener.nothing_more(&mut db);
    }
    let (code, log) = running.stop();
    assert_eq!(code, Some(0), "{log}");
    assert_eq!(log.matches("notice sent").count(), 3, "{log}");
    listener.nothing_more(&mut db);
}

#[test]
fn the_web_loader_parses_what_the_worker_sends() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut listener = Listener::new(&db);
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    db.python(1, &document(1));
    let job = admit_one(&db);
    run_queued(&mut w);
    let payload = listener.next();
    // The draw crate's reader, which is the loader's.
    assert_eq!(
        Notice::parse(&payload),
        Some(Notice {
            env: ENV.into(),
            zid: ZID,
            chain_key: stored_key(),
        })
    );
    assert_eq!(job.chain_key.as_str(), stored_key().to_hex());
    let source = std::fs::read_to_string(
        repository().join("queue-rs/polis-api/src/routing_weights/load.rs"),
    )
    .unwrap();
    for used in [
        "use polis_routing_draw::chain::{",
        "LISTEN {NOTIFY_CHANNEL}",
        "Notice::parse(n.payload())",
        "notice.env == self.env",
    ] {
        assert!(source.contains(used), "{used}");
    }
    // What it names, and nothing else: no participant, comment or score.
    let fields: BTreeMap<String, Value> = serde_json::from_str(&payload).unwrap();
    assert_eq!(
        fields.keys().collect::<Vec<_>>(),
        ["chain_key", "env", "schema_version", "zid"]
    );
    assert_eq!(program::payload(&db.context(job.job_id)), Some(payload));
    listener.nothing_more(&mut db);
}

#[test]
fn notice_accepts_the_longest_queue_name_and_refuses_oversized_payloads() {
    let mut notice = Notice {
        env: "e".repeat(64),
        zid: ZID,
        chain_key: stored_key(),
    };
    assert_eq!(
        Notice::parse(&notice.payload().unwrap()),
        Some(notice.clone())
    );
    notice.env = "e".repeat(600);
    assert_eq!(notice.payload(), None);
}

#[test]
fn a_lost_lease_write_sends_no_notification() {
    let _timer = timing::start();
    // Found when the finish checks live ownership before writing, and found
    // before, by the heartbeat, so that no result row is inserted on either
    // path.
    for early in [false, true] {
        let mut db = Db::new();
        // Sequences do not roll back: whether a result INSERT was attempted.
        // `track_functions = 'all'` records deterministically whether
        // `store::finish`'s pre-write `pq_job_status` check ran (early=false)
        // or the heartbeat fenced before `store::finish` was entered (early=true).
        db.su
            .batch_execute(&format!(
                "ALTER DATABASE {} SET track_functions = 'all';
                 CREATE SEQUENCE public.finishes;
                 CREATE FUNCTION public.a_finish() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
                 BEGIN PERFORM nextval('public.finishes'); RETURN NULL; END $$;
                 CREATE TRIGGER a_finish AFTER INSERT ON public.math_job_results
                   FOR EACH ROW EXECUTE FUNCTION public.a_finish();",
                db.name
            ))
            .unwrap();
        let mut listener = Listener::new(&db);
        db.python(1, &document(1));
        let job = admit_one(&db);
        let su = url_for(&db.name, "postgres");
        let mut w = db.worker_of(
            during(move |job| {
                expire(&mut Client::connect(&su, NoTls).unwrap(), job.job_id());
                if early {
                    std::thread::sleep(Duration::from_secs(3));
                }
                None
            }),
            &[
                ("POLIS_JOBS_LEASE_SECONDS", "10"),
                (
                    "POLIS_JOBS_HEARTBEAT_SECONDS",
                    if early { "1" } else { "3" },
                ),
            ],
        );
        let told = Arc::new(Notices::default());
        let ran = Arc::new(AtomicBool::new(false));
        let (mut send, called) = (program::notify(told.clone()), ran.clone());
        w.after_commit(Box::new(move |db, job| {
            called.store(true, Ordering::SeqCst);
            send(db, job);
        }));
        assert_eq!(
            w.pass().unwrap(),
            Pass::Ran {
                job_id: job.job_id,
                outcome: Outcome::Fenced
            }
        );
        // Closing the worker connection flushes its per-backend function stats
        // before we read `pg_stat_user_functions`.
        drop(w);
        let status_calls: i64 = db.scalar(
            "SELECT COALESCE((SELECT calls FROM pg_stat_user_functions WHERE funcname = 'pq_job_status'), 0)",
            &[],
        );
        assert_eq!(
            status_calls,
            if early { 0 } else { 1 },
            "expected deterministic branch observation via pq_job_status (early={early})"
        );
        assert!(
            !db.scalar::<bool>("SELECT is_called FROM public.finishes", &[]),
            "lost lease must fence before inserting into math_job_results (early={early})"
        );
        assert!(!ran.load(Ordering::SeqCst), "early: {early}");
        assert_eq!(counts(&told), (0, 0, 0));
        assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
        listener.nothing_more(&mut db);
    }
}

#[test]
fn a_failed_job_sends_no_notification() {
    let _timer = timing::start();
    for fail in ["routing_plan_refused", "routing_reads_failed", "panic"] {
        let mut db = Db::new();
        let mut listener = Listener::new(&db);
        db.python(1, &document(1));
        admit_one(&db);
        let mut w = db.worker_with(during(move |_| match fail {
            "panic" => panic!("a step that panics"),
            "routing_reads_failed" => Some(StepFailure::retry(fail)),
            _ => Some(StepFailure::permanent(fail)),
        }));
        let told = Arc::new(Notices::default());
        w.after_commit(program::notify(told.clone()));
        let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
            panic!("idle")
        };
        assert!(matches!(outcome, Outcome::Failed { .. }), "{outcome:?}");
        assert_eq!(counts(&told), (0, 0, 0));
        listener.nothing_more(&mut db);
    }
}

/// Where a connection between the worker and the database is cut, once.
#[derive(Clone, Copy, PartialEq)]
enum Cut {
    /// The finishing COMMIT reaches the database; its answer does not reach
    /// the worker.
    CommitAnswer,
    /// Lose the COMMIT answer and all further database access by this worker.
    StopAfterCommit,
    /// The finishing COMMIT never reaches the database.
    Commit,
    /// The finishing COMMIT reaches the database, and the worker is cut off
    /// while it is under way.
    DuringCommit,
    /// The finishing COMMIT never reaches the database, which does not learn
    /// that the worker is gone: its session stays open.
    Stranded,
    /// The NOTIFY never reaches the database.
    Notify,
}

/// A connection of the worker's, relayed to the database until the cut.
fn relay(client: TcpStream, server: TcpStream, cut: Cut, done: Arc<AtomicBool>) {
    let has = |bytes: &[u8], what: &[u8]| bytes.windows(what.len()).any(|w| w == what);
    let swallow = Arc::new(AtomicBool::new(false));
    // The worker is cut off and the database is not to notice.
    let alone = Arc::new(AtomicBool::new(false));
    let (answered, answer) = mpsc::channel();
    let (mut from, mut to) = (server.try_clone().unwrap(), client.try_clone().unwrap());
    let (quiet, left_alone) = (swallow.clone(), alone.clone());
    std::thread::spawn(move || {
        let mut buf = vec![0; 1 << 16];
        // A close-statement reply can still be in flight when the worker
        // sends COMMIT. Wait for the server's CommandComplete("COMMIT")
        // before severing this connection, even across TCP read boundaries.
        const COMMITTED: &[u8] = b"C\0\0\0\x0bCOMMIT\0";
        let mut pending = Vec::new();
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 {
                break;
            }
            if quiet.load(Ordering::SeqCst) {
                pending.extend_from_slice(&buf[..n]);
                if has(&pending, COMMITTED) {
                    let _ = answered.send(());
                    break;
                }
                pending.drain(..pending.len().saturating_sub(COMMITTED.len() - 1));
                continue;
            }
            // What was still on its way to a worker cut off is dropped: closing
            // the database's side for it would end the session.
            if to.write_all(&buf[..n]).is_err() && !left_alone.load(Ordering::SeqCst) {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
    let (mut from, mut to) = (client, server);
    std::thread::spawn(move || {
        let mut buf = vec![0; 1 << 16];
        let mut finishing = false;
        while let Ok(n) = from.read(&mut buf) {
            let bytes = &buf[..n];
            finishing |= has(bytes, b"public.pq_finalize") || has(bytes, b"public.pq_end_attempt");
            let here = match cut {
                Cut::Notify => has(bytes, b"pg_notify"),
                _ => finishing && has(bytes, b"COMMIT\0"),
            };
            if here && !done.swap(true, Ordering::SeqCst) {
                match cut {
                    Cut::CommitAnswer | Cut::StopAfterCommit => {
                        swallow.store(true, Ordering::SeqCst);
                        to.write_all(bytes).unwrap();
                        answer
                            .recv_timeout(Duration::from_secs(10))
                            .expect("database COMMIT completion");
                    }
                    Cut::DuringCommit => to.write_all(bytes).unwrap(),
                    Cut::Commit | Cut::Stranded | Cut::Notify => {}
                }
                if matches!(cut, Cut::DuringCommit | Cut::Stranded) {
                    // The other thread still holds the database's side open.
                    alone.store(true, Ordering::SeqCst);
                    let _ = from.shutdown(Shutdown::Both);
                    return;
                }
                break;
            }
            if n == 0 || to.write_all(bytes).is_err() {
                break;
            }
        }
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    });
}

/// The worker's DSN through a relay that cuts one connection once; whether
/// it has.
fn cut_once(db: &Db, cut: Cut) -> (String, Arc<AtomicBool>) {
    let direct = url_for(&db.name, LOGIN);
    let (_, rest) = direct.split_once('@').unwrap();
    let (address, name) = rest.split_once('/').unwrap();
    let address = address.to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let done = Arc::new(AtomicBool::new(false));
    let cutting = done.clone();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            if cut == Cut::StopAfterCommit && cutting.load(Ordering::SeqCst) {
                drop(client);
                continue;
            }
            let (Ok(client), Ok(server)) = (client, TcpStream::connect(&address)) else {
                break;
            };
            relay(client, server, cut, cutting.clone());
        }
    });
    (
        format!("postgresql://{LOGIN}@127.0.0.1:{port}/{name}"),
        done,
    )
}

#[test]
fn uncertain_failure_commit_leaves_only_the_accepted_reason() {
    let _timer = timing::start();
    for (cut, committed) in [(Cut::Commit, false), (Cut::CommitAnswer, true)] {
        let mut db = Db::new();
        db.python(1, &document(1));
        let job = admit_one(&db);
        let (dsn, cut_made) = cut_once(&db, cut);
        let mut w = db.worker_of(
            during(|_| Some(StepFailure::permanent("routing_plan_refused"))),
            &[("QUEUE_DATABASE_URL", &dsn)],
        );
        let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
            panic!("idle")
        };
        assert!(cut_made.load(Ordering::SeqCst));
        let reason = db.chain(job.root_job_id).last_failure_reason;
        if committed {
            assert_eq!(
                outcome,
                Outcome::Failed {
                    code: "routing_plan_refused".into(),
                    state: "dead".into()
                }
            );
            assert_eq!(reason.as_deref(), Some("routing_plan_refused"));
            nothing_due(&db);
        } else {
            assert_eq!(reason, None);
            assert_eq!(outcome, Outcome::Uncertain);
            expire(&mut db.su, job.job_id);
            assert!(admit_one(&db).after_a_lost_job);
        }
    }
}

#[test]
fn pruning_a_terminal_successor_before_the_sweep_keeps_its_stop() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(run_queued(&mut worker), [first.job_id]);
    drop(worker);
    db.python(2, &document(2));
    let tail = admit_one(&db);
    assert_eq!(tail.previous_job_id, Some(first.job_id));

    let (dsn, stopped) = cut_once(&db, Cut::StopAfterCommit);
    let mut writer = db.worker_of(
        during(|_| Some(StepFailure::permanent("routing_plan_refused"))),
        &[("QUEUE_DATABASE_URL", &dsn)],
    );
    assert!(matches!(
        writer.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Uncertain,
            ..
        }
    ));
    assert!(stopped.load(Ordering::SeqCst));
    drop(writer);

    assert_eq!(db.job_state(tail.job_id), "dead");
    assert_eq!(
        db.scalar::<String>("SELECT math_job_delete($1,$2)", &[&ENV, &tail.job_id]),
        "deleted"
    );
    db.python(3, &document(3));
    let (mut program, mut fresh) = db.program(&[RuleConfig::StoredWeights1]);
    program.admit(&mut fresh, &mut Pace::none()).unwrap();
    assert_eq!(fresh.pass().unwrap(), Pass::Idle);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 1);
    let chain = db.chain(first.root_job_id);
    assert_eq!(chain.state, ChainState::Stopped);
    assert_eq!(
        chain.last_failure_reason.as_deref(),
        Some("routing_plan_refused")
    );
    assert_eq!(
        chain.state_reason.unwrap(),
        format!("job {} is dead: routing_plan_refused", tail.job_id)
    );
}

#[test]
fn exhausted_repeat_repairs_its_retained_terminal_error_on_the_next_pass() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    let first = admit_one(&db);
    assert_eq!(lose(&mut db, &mut worker), first.job_id);
    let repeat = admit_one(&db);
    assert!(repeat.after_a_lost_job);
    let lease = worker.claim().unwrap().unwrap();
    assert_eq!(lease.job_id, repeat.job_id);
    let epoch: i64 = lease.lease_epoch.parse().unwrap();
    let reply: Value = db.scalar(
        "SELECT pq_end_attempt($1,$2,$3,$4,$5,'permanent','routing_plan_refused',true)",
        &[
            &ENV,
            &lease.job_id,
            &lease.owner_id,
            &lease.attempt_id,
            &epoch,
        ],
    );
    assert_eq!(reply["outcome"], "dead");
    assert_eq!(worker.sweep_dead_chains().unwrap(), 1);
    let before = db.chain(repeat.root_job_id);
    assert_eq!(before.state, ChainState::Stopped);
    assert_eq!(before.last_failure_reason, None);
    let report = admit(&db, &settings(&[RuleConfig::StoredWeights1]));
    assert!(report.admitted().is_empty());
    let after = db.chain(repeat.root_job_id);
    assert_eq!(after.state, ChainState::Stopped);
    assert_eq!(
        after.last_failure_reason.as_deref(),
        Some("routing_plan_refused")
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 2);
}

#[test]
fn a_budget_deferred_reason_is_reported_and_repaired_on_a_fresh_pass() {
    let _timer = timing::start();
    const TEST: &str = "a_budget_deferred_reason_is_reported_and_repaired_on_a_fresh_pass";
    const FIXTURE: &str = "ROUTING_TEST_REPAIR_DATABASE";
    if let Ok(name) = std::env::var(FIXTURE) {
        // The parent owns this fixture and drops it after both processes.
        let db = std::mem::ManuallyDrop::new(Db {
            su: Client::connect(&url_for(&name, "postgres"), NoTls).unwrap(),
            name,
        });
        let (mut program, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
        let mut pace = Pace::none().with_bounds(Duration::from_nanos(1), Duration::from_secs(60));
        let key: String = db
            .login()
            .query_one("SELECT DISTINCT chain_key FROM math_job_chains", &[])
            .unwrap()
            .get(0);
        let about = admission::about(ZID, &ChainKey::parse(&key).unwrap());
        // Rediscover the same unresolved root across multiple passes. A
        // failure backoff can keep it unresolved through another survey.
        pace.set_aside(about.clone(), "fixture".into());
        for _ in 0..2 {
            program.admit(&mut worker, &mut pace).unwrap();
            program.admit(&mut worker, &mut pace).unwrap();
        }
        pace.is_well(&about);
        program.admit(&mut worker, &mut pace).unwrap();
        if std::env::var_os("ROUTING_TEST_RESUME_REPAIR").is_some() {
            program.admit(&mut worker, &mut pace).unwrap();
        }
        return;
    }
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let (_, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    assert_eq!(lose(&mut db, &mut worker), first.job_id);
    let repeat = admit_one(&db);
    let mut refusing = db.worker_with(during(|_| {
        Some(StepFailure::permanent("routing_plan_refused"))
    }));
    refusing.pass().unwrap();
    db.su
        .execute(
            "UPDATE math_job_chains SET last_failure_reason=NULL WHERE root_job_id=$1",
            &[&repeat.root_job_id],
        )
        .unwrap();
    let signal = format!(
        "terminal reason pending in environment {ENV} for conversation {ZID} (chain key {}, root {})",
        repeat.chain_key.as_str(),
        repeat.root_job_id
    );
    let mut observed = Vec::new();
    for resume in [false, true] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", TEST, "--nocapture"])
            .env(FIXTURE, &db.name);
        if resume {
            child.env("ROUTING_TEST_RESUME_REPAIR", "1");
        }
        let output = child.output().unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let chain = db.chain(repeat.root_job_id);
        assert_eq!(chain.state, ChainState::Stopped);
        observed.push((log.matches(&signal).count(), chain.last_failure_reason));
        assert_eq!(db.count("SELECT count(*) FROM math_job_admissions"), 2);
    }
    assert_eq!(
        observed,
        [(1, None), (1, Some("routing_plan_refused".into()))]
    );
}

#[test]
fn an_unresolved_legacy_stop_defers_after_its_dead_tail_is_pruned() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.python(1, &document(1));
    let first = admit_one(&db);
    let (_, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    run_queued(&mut w);
    db.python(2, &document(2));
    let tail = admit_one(&db);
    let mut refusing = db.worker_with(during(|_| {
        Some(StepFailure::permanent("routing_plan_refused"))
    }));
    refusing.pass().unwrap();
    db.su.execute("UPDATE math_job_chains SET last_failure_reason=NULL, state_reason=$2 WHERE root_job_id=$1",
        &[&first.root_job_id, &format!("job {} is dead", tail.job_id)]).unwrap();
    assert_eq!(
        db.scalar::<String>("SELECT math_job_delete($1,$2)", &[&ENV, &tail.job_id]),
        "deleted"
    );
    db.python(3, &document(3));
    let s = settings(&[RuleConfig::StoredWeights1]);
    let report = admit(&db, &s);
    assert!(report.admitted().is_empty(), "{report:?}");
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Stopped);

    // A second rule completes two updates as a witness that each fresh
    // process made repeated admission passes over the unresolved rule.
    let environment = db.environment(&[RuleConfig::StoredWeights1, RuleConfig::Uniform1], &[]);
    let signal = format!(
        "dead job disposition unavailable in environment {ENV} for conversation {ZID} (chain key {}, root {})",
        first.chain_key.as_str(),
        first.root_job_id
    );
    for start in [4, 6] {
        db.python(start, &document(start));
        let running = Running::start(&environment);
        for tick in [start, start + 1] {
            db.python(tick, &document(tick));
            let until = Instant::now() + Duration::from_secs(30);
            while !db.scalar::<bool>("SELECT EXISTS (SELECT 1 FROM math_job_results WHERE order_key=$1 AND chain_key<>$2)",
                &[&tick, &first.chain_key.as_str()]) {
                assert!(Instant::now() < until, "the other rule did not advance");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let (status, log) = running.stop();
        assert_eq!(status, Some(0));
        assert_eq!(log.matches(&signal).count(), 1, "{log}");
    }
    assert_eq!(db.scalar::<i64>("SELECT count(*) FROM math_job_admissions JOIN math_job_chains USING (env, root_job_id) WHERE chain_key=$1",
        &[&first.chain_key.as_str()]), 1);
}

#[test]
fn an_uncertain_commit_notifies_only_if_it_happened() {
    let _timer = timing::start();
    for (cut, happened) in [(Cut::CommitAnswer, true), (Cut::Commit, false)] {
        let mut db = Db::new();
        let mut listener = Listener::new(&db);
        let (dsn, done) = cut_once(&db, cut);
        let (program, mut w) = db.program_with(
            &[RuleConfig::StoredWeights1],
            &[("QUEUE_DATABASE_URL", &dsn)],
        );
        let told = program.notices();
        db.python(1, &document(1));
        let mut job = admit_one(&db);
        let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
            panic!("idle")
        };
        assert!(done.load(Ordering::SeqCst), "the connection was cut");
        if happened {
            assert_eq!(outcome, Outcome::Succeeded);
        } else {
            // Nothing committed and nothing sent: a lost job, done again.
            assert_eq!(outcome, Outcome::Fenced);
            assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
            assert_eq!(counts(&told), (0, 0, 0));
            listener.nothing_more(&mut db);
            expire(&mut db.su, job.job_id);
            job = admit_one(&db);
            assert!(job.after_a_lost_job);
            assert_eq!(run_queued(&mut w), [job.job_id]);
        }
        assert_eq!(Notice::parse(&listener.next()).unwrap().zid, ZID);
        assert_eq!(listener.newest().0, 1);
        assert_eq!(counts(&told), (1, 0, 0));
        listener.nothing_more(&mut db);
    }
}

/// Makes every finishing COMMIT wait, under way in the server, for as long as
/// the session returned holds its lock, and then land or fail.
fn hold_commits(db: &mut Db, lands: bool) -> Client {
    db.su
        .batch_execute(&format!(
            "CREATE FUNCTION public.held() RETURNS trigger LANGUAGE plpgsql SET lock_timeout='0' AS $$
             BEGIN
               PERFORM pg_advisory_xact_lock(1);
               IF NOT {lands} THEN RAISE EXCEPTION 'a commit that fails'; END IF;
               RETURN NULL;
             END $$;
             CREATE CONSTRAINT TRIGGER held AFTER INSERT ON public.math_job_results
               DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.held();"
        ))
        .unwrap();
    let mut holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    holder.execute("SELECT pg_advisory_lock(1)", &[]).unwrap();
    holder
}

fn let_commits_go(holder: &mut Client) {
    assert!(
        holder
            .query_one("SELECT pg_advisory_unlock(1)", &[])
            .unwrap()
            .get::<_, bool>(0)
    );
}

/// The job's whole row in the queue, as other sessions see it.
fn queue_row(su: &mut Client, job: Uuid) -> String {
    su.query_one(
        "SELECT q::text FROM polis_queue_jobs q WHERE env=$1 AND job_id=$2",
        &[&ENV, &job],
    )
    .unwrap()
    .get(0)
}

/// A lease no renewal is due on while a test of a lost COMMIT runs.
const LONG_LEASE: [(&str, &str); 2] = [
    ("POLIS_JOBS_LEASE_SECONDS", "100"),
    ("POLIS_JOBS_HEARTBEAT_SECONDS", "30"),
];

/// How the finishing transaction ends.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Ends {
    Lands,
    Fails,
    /// The server ends the session that never received its COMMIT.
    WithItsSession,
}

/// The finishing transaction is still open when the worker, connected again,
/// asks how it went. It ends only once the worker is seen waiting for it, and
/// half a second more: an answer given before that is a guess.
fn decided_only_once_it_is_over(ends: Ends) {
    let mut db = Db::new();
    let mut listener = Listener::new(&db);
    let (cut, mut holder) = match ends {
        Ends::WithItsSession => (Cut::Stranded, None),
        _ => (
            Cut::DuringCommit,
            Some(hold_commits(&mut db, ends == Ends::Lands)),
        ),
    };
    let (dsn, done) = cut_once(&db, cut);
    let (program, mut w) = db.program_with(
        &[RuleConfig::StoredWeights1],
        &[&[("QUEUE_DATABASE_URL", dsn.as_str())], &LONG_LEASE[..]].concat(),
    );
    let told = program.notices();
    db.python(1, &document(1));
    let mut job = admit_one(&db);

    let over = Arc::new(AtomicBool::new(false));
    let (ended, url, id) = (over.clone(), url_for(&db.name, "postgres"), job.job_id);
    let ender = std::thread::spawn(move || {
        let mut su = Client::connect(&url, NoTls).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        // A session waiting for one that has finished the job.
        let open: i32 = loop {
            let found = su
                .query_opt(
                    "SELECT b.pid FROM pg_stat_activity w, unnest(pg_blocking_pids(w.pid)) b(pid)
                     JOIN pg_stat_activity o ON o.pid=b.pid
                     WHERE w.datname=current_database() AND w.usename=$1 AND o.usename=$1",
                    &[&LOGIN],
                )
                .unwrap();
            if let Some(row) = found {
                break row.get(0);
            }
            assert!(Instant::now() < until, "nobody waits for the open commit");
            std::thread::sleep(Duration::from_millis(20));
        };
        let row = queue_row(&mut su, id);
        std::thread::sleep(Duration::from_millis(500));
        ended.store(true, Ordering::SeqCst);
        match &mut holder {
            Some(holder) => let_commits_go(holder),
            None => {
                su.execute("SELECT pg_terminate_backend($1)", &[&open])
                    .unwrap();
            }
        }
        row
    });
    let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
        panic!("idle")
    };
    assert!(done.load(Ordering::SeqCst), "the connection was cut");
    assert!(
        over.load(Ordering::SeqCst),
        "{ends:?}: {outcome:?} said of a commit that was still open"
    );
    let row = ender.join().unwrap();
    if ends == Ends::Lands {
        assert_eq!(outcome, Outcome::Succeeded);
        assert_eq!(db.job_state(job.job_id), "succeeded");
    } else {
        assert_eq!(outcome, Outcome::Fenced, "{ends:?}");
        assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
        // Asking renewed no lease and changed nothing else of the job.
        assert_eq!(queue_row(&mut db.su, job.job_id), row);
        assert_eq!(counts(&told), (0, 0, 0));
        listener.nothing_more(&mut db);
        db.su
            .batch_execute("DROP FUNCTION IF EXISTS public.held() CASCADE")
            .unwrap();
        expire(&mut db.su, job.job_id);
        job = admit_one(&db);
        assert!(job.after_a_lost_job);
        assert_eq!(run_queued(&mut w), [job.job_id]);
    }
    assert_eq!(Notice::parse(&listener.next()).unwrap().zid, ZID);
    assert_eq!(listener.newest().0, 1);
    assert_eq!(counts(&told), (1, 0, 0));
    listener.nothing_more(&mut db);
}

#[test]
fn an_unanswered_commit_that_lands_late_is_a_success() {
    let _timer = timing::start();
    decided_only_once_it_is_over(Ends::Lands);
}

#[test]
fn an_unanswered_commit_that_fails_late_is_a_loss() {
    let _timer = timing::start();
    decided_only_once_it_is_over(Ends::Fails);
}

#[test]
fn an_unanswered_commit_whose_session_the_server_ends_is_a_loss() {
    let _timer = timing::start();
    decided_only_once_it_is_over(Ends::WithItsSession);
}

/// A commit that outlasts the wait for it is neither a success nor a loss: the
/// worker says so, sends nothing and goes on, and what is stored decides.
#[test]
fn a_commit_that_outlasts_the_wait_is_uncertain_and_sends_nothing() {
    let _timer = timing::start();
    for lands in [true, false] {
        let mut db = Db::new();
        let mut listener = Listener::new(&db);
        let mut holder = hold_commits(&mut db, lands);
        let (dsn, done) = cut_once(&db, Cut::DuringCommit);
        let (program, mut w) = db.program_with(
            &[RuleConfig::StoredWeights1],
            &[&[("QUEUE_DATABASE_URL", dsn.as_str())], &LONG_LEASE[..]].concat(),
        );
        let wait = Duration::from_secs(1);
        w.settle_within(wait);
        let told = program.notices();
        db.python(1, &document(1));
        let job = admit_one(&db);
        let started = Instant::now();
        let Pass::Ran { outcome, .. } = w.pass().unwrap() else {
            panic!("idle")
        };
        assert!(done.load(Ordering::SeqCst), "the connection was cut");
        assert_eq!(outcome, Outcome::Uncertain);
        assert!(started.elapsed() >= wait);
        assert_eq!(db.job_state(job.job_id), "running");
        // The job is still this attempt's: nobody else is given it.
        assert_eq!(w.pass().unwrap(), Pass::Idle);

        let_commits_go(&mut holder);
        let until = Instant::now() + Duration::from_secs(20);
        while db.count(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname=current_database() AND query='COMMIT' AND state='active'",
        ) > 0
        {
            assert!(Instant::now() < until, "the commit never ended");
            std::thread::sleep(Duration::from_millis(20));
        }
        db.su
            .batch_execute("DROP FUNCTION public.held() CASCADE")
            .unwrap();
        assert_eq!(counts(&told), (0, 0, 0));
        listener.nothing_more(&mut db);
        let next = if lands {
            assert_eq!(db.job_state(job.job_id), "succeeded");
            db.python(2, &document(2));
            let next = admit_one(&db);
            assert_eq!(next.previous_job_id, Some(job.job_id));
            next
        } else {
            assert_eq!(db.job_state(job.job_id), "running");
            assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
            expire(&mut db.su, job.job_id);
            let next = admit_one(&db);
            assert!(next.after_a_lost_job);
            next
        };
        assert_eq!(run_queued(&mut w), [next.job_id]);
        listener.next();
        assert_eq!(counts(&told), (1, 0, 0));
        listener.nothing_more(&mut db);
    }
}

/// A full notification queue cannot be made here: it is the whole server's,
/// so filling it would fail the admissions of every other test (the queue
/// notifies as it enqueues). What the worker meets is the same: the database
/// answers its one statement with an error, after the result has committed.
/// Here it answers so because the login may not call `pg_notify` while the
/// job runs. Sent inside the finishing transaction, that error would undo the
/// result, and this test would fail.
#[test]
fn a_full_notification_queue_never_fails_a_completion() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut listener = Listener::new(&db);
    let (program, mut w) = db.program(&[RuleConfig::StoredWeights1]);
    let told = program.notices();
    for tick in [1, 2] {
        db.python(tick, &document(tick));
        let job = admit_one(&db);
        db.su
            .batch_execute("REVOKE EXECUTE ON FUNCTION pg_notify(text,text) FROM PUBLIC")
            .unwrap();
        assert_eq!(run_queued(&mut w), [job.job_id]);
        db.su
            .batch_execute("GRANT EXECUTE ON FUNCTION pg_notify(text,text) TO PUBLIC")
            .unwrap();
        assert_eq!(db.job_state(job.job_id), "succeeded");
        assert_eq!(db.result(job.job_id).order_key, tick);
    }
    assert_eq!(counts(&told), (0, 2, 0));
    listener.nothing_more(&mut db);
    // The next one that can be sent is, and reading on it gives the newest.
    db.python(3, &document(3));
    admit_one(&db);
    run_queued(&mut w);
    listener.next();
    assert_eq!(listener.newest().0, 3);
    assert_eq!(counts(&told), (1, 2, 0));
    // One chain, never stopped, no failure on it.
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state='active' AND last_failure_reason IS NULL"),
        1
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
}

#[test]
fn a_connection_lost_under_the_notice_changes_nothing() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut listener = Listener::new(&db);
    let (dsn, done) = cut_once(&db, Cut::Notify);
    let (program, mut w) = db.program_with(
        &[RuleConfig::StoredWeights1],
        &[("QUEUE_DATABASE_URL", &dsn)],
    );
    let told = program.notices();
    db.python(1, &document(1));
    let job = admit_one(&db);
    assert_eq!(run_queued(&mut w), [job.job_id]);
    assert!(done.load(Ordering::SeqCst), "the connection was cut");
    assert_eq!(db.job_state(job.job_id), "succeeded");
    assert_eq!(counts(&told), (0, 1, 0));
    listener.nothing_more(&mut db);
    // The worker opens another, and the next job's notice is sent on it.
    db.python(2, &document(2));
    let next = admit_one(&db);
    assert_eq!(next.previous_job_id, Some(job.job_id));
    assert_eq!(run_queued(&mut w), [next.job_id]);
    listener.next();
    assert_eq!(listener.newest().0, 2);
    assert_eq!(counts(&told), (1, 1, 0));
}

// Keep this database alive through the API's cold load, vote and reply.
#[test]
#[ignore = "cross-package test with the API test binary and a disposable Postgres"]
fn published_stored_weights_reach_the_vote_reply() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.su
        .batch_execute(
            "UPDATE conversations SET is_active=true WHERE zid=1;
             INSERT INTO zinvites(zid,zinvite) VALUES (1,'2example00');
             INSERT INTO participants(zid,uid) SELECT zid,owner FROM conversations WHERE zid=1;
             INSERT INTO comments(zid,pid,uid,txt,lang,created)
             SELECT zid,pid,uid,'Comment '||t,'en',10+t
             FROM participants CROSS JOIN generate_series(0,2) t WHERE zid=1 ORDER BY t",
        )
        .unwrap();
    db.python(7, &json!({"comment-priorities":{"1":2.0,"2":1.5}}));
    let (mut program, mut worker) = db.program(&[RuleConfig::StoredWeights1]);
    program.admit(&mut worker, &mut Pace::none()).unwrap();
    let ran = run_queued(&mut worker);
    assert_eq!(ran.len(), 1);
    let latest: Uuid = db.scalar(
        "SELECT job_id FROM math_routing_weights_latest WHERE env=$1 AND zid=$2 AND chain_key=$3",
        &[&ENV, &ZID, &stored_key().to_hex()],
    );
    assert_eq!(latest, ran[0]);

    let reader = format!("{}_reader", db.name);
    db.su
        .batch_execute(&format!(
            "CREATE ROLE {reader} LOGIN IN ROLE polis_routing_latest_reader"
        ))
        .unwrap();
    let child = Command::new(env!("CARGO"))
        .current_dir(repository().join("queue-rs"))
        .args([
            "test",
            "--locked",
            "-j",
            "4",
            "-p",
            "polis-api",
            "--bin",
            "polis-api",
            "--features",
            "db-tests",
            "--",
            "--ignored",
            "--exact",
            "post_votes::tests::stored_reply::vote_with_the_scores_workers_stored_weights",
        ])
        .env(
            "PUBLISHED_STORED_WEIGHTS_TEST_URL",
            url_for(&db.name, "postgres"),
        )
        .env(
            "PUBLISHED_STORED_WEIGHTS_READER_URL",
            url_for(&db.name, &reader),
        )
        .output();
    db.su.batch_execute(&format!("DROP ROLE {reader}")).unwrap();
    let child = child.unwrap();
    let stdout = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
}

// The paired selector, including a cold web read with no notification.
mod paired {
    use super::*;
    use polis_math_routing::settings::{self, ScoreSettings};
    use polis_pca_kmeans::votes::{StorageConvention, VoteChoice};
    use polis_routing_draw::{
        Column, DivisiveGicParams, DivisiveGicSettings, MAX_PREFETCH_BYTES, SourceId,
        cache::{CachedPlan, HeldPlan, StatedUpdate, WeightsKey},
        params::EarlyTerm,
    };

    fn config(db: &Db, early: EarlyTerm) -> ScoreSettings {
        let params = DivisiveGicParams::new(DivisiveGicSettings {
            h: 1,
            d: 10,
            early,
            ..DivisiveGicParams::default().settings()
        })
        .unwrap();
        let rules = params.to_plain();
        let env = db.environment(&[], &[(settings::ENV_RULES, &rules)]);
        let Load::Ready(_, s) = program::load(|k| env.get(k).cloned()).unwrap() else {
            panic!("disabled")
        };
        s
    }

    fn admit_pair(db: &Db, s: &ScoreSettings) -> admission::Admitted {
        let url = url_for(&db.name, LOGIN);
        let again = url.clone();
        let mut pool = ReadPool::new(
            move || Ok(Client::connect(&url, NoTls)?),
            move || Ok(Client::connect(&again, NoTls)?),
        );
        let report = admission::score_pass(&mut db.login(), &mut pool, s).unwrap();
        assert_eq!(report.admitted().len(), 1, "{report:?}");
        report.admitted()[0].clone()
    }

    fn worker(db: &Db, s: &ScoreSettings) -> math::Worker {
        db.worker_with(Box::new(RoutingStep::configured(s)))
    }

    // Two groups of two split on the first comment and agree on the second.
    // The third is metadata. The fourth is hidden but part of the fit.
    fn conversation(db: &mut Db) -> Value {
        db.su
            .batch_execute(
                "INSERT INTO participants(zid,uid) SELECT 1,max(uid) FROM users;
            INSERT INTO comments(zid,pid,uid,txt,mod,active,is_meta)
            SELECT 1,0,(SELECT max(uid) FROM users),'fixture '||i,1,i<3,i=2
            FROM generate_series(0,3) i ORDER BY i",
            )
            .unwrap();
        let votes = StorageConvention::CURRENT;
        let agree = votes.encode(VoteChoice::Agree) as i16;
        let disagree = votes.encode(VoteChoice::Disagree) as i16;
        db.su
            .execute(
                "INSERT INTO votes(zid,pid,tid,vote,created,high_priority)
             VALUES(1,10,0,$1,100,true),(1,11,0,$1,100,false),
                   (1,12,0,$2,100,false),(1,13,0,$2,100,false),
                   (1,10,1,$1,101,false),(1,11,1,$1,101,false),
                   (1,12,1,$1,101,false),(1,13,1,$1,101,false)",
                &[&agree, &disagree],
            )
            .unwrap();
        let unanimous = db
            .su
            .query("SELECT vote::int FROM votes WHERE zid=1 AND tid=1", &[])
            .unwrap();
        assert_eq!(unanimous.len(), 4);
        assert!(
            unanimous
                .iter()
                .all(|r| votes.decode(r.get(0)) == Some(VoteChoice::Agree))
        );
        json!({
            "base-clusters":{"id":[3,4],"members":[[10,11],[12,13]]},
            "group-clusters":[{"id":7,"members":[3]},{"id":8,"members":[4]}],
            "group-votes":{
                "7":{"n-members":2,"votes":{"0":{"A":2,"D":0,"S":2},"1":{"A":2,"D":0,"S":2}}},
                "8":{"n-members":2,"votes":{"0":{"A":0,"D":2,"S":2},"1":{"A":2,"D":0,"S":2}}}
            },
            "tids":[3,0,1],"pca":{"comps":[[0.0,-0.5,1.0],[-1.0,0.0,0.0]]}
        })
    }

    fn load_pair(db: &Db, params: &DivisiveGicParams) -> HeldPlan {
        let mut reader = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        reader
            .batch_execute("SET ROLE polis_routing_latest_reader")
            .unwrap();
        let key = chain::routing_chain_key_of_rule_text(ZID, LABEL, &params.to_plain());
        let row = reader
            .query_one(
                &loader_statement(),
                &[
                    &ENV,
                    &vec![ZID],
                    &vec![key.to_hex()],
                    &(MAX_PREFETCH_BYTES as i32),
                ],
            )
            .unwrap();
        let digest = |field: &str| chain::ChainKey::parse_hex(row.get(field)).unwrap();
        let key = WeightsKey {
            zid: row.get("zid"),
            chain_key: digest("chain_key"),
        };
        let uuid = |field: &str| row.get::<_, &[u8]>(field).try_into().unwrap();
        let update = StatedUpdate {
            job_id: uuid("job_id"),
            root_job_id: uuid("root_job_id"),
            order_key: row.get("order_key"),
            math_tick: Some(row.get::<_, &str>("math_tick").parse().unwrap()),
            skipped_updates: Some(row.get::<_, &str>("skipped_updates").parse().unwrap()),
            output_sha256: *digest("output_sha256").as_bytes(),
            chain_state: chain::ChainState::parse(row.get("chain_state")).unwrap(),
        };
        let source = SourceId::new(digest("plan_source").to_hex()).unwrap();
        HeldPlan::read_pair(key, update, LABEL, row.get("output"), &source, params)
            .expect("web load")
    }

    #[test]
    fn the_program_publishes_stored_weights_or_a_pair_for_the_same_update() {
        let _timer = crate::timing::start();
        use polis_math_routing::{capture::RoutingCapture, decode};
        use polis_routing_plan::Plan;

        fn publish(db: &Db, rule: &str) -> Uuid {
            let (mut program, mut worker) = db.program_with(&[], &[(settings::ENV_RULES, rule)]);
            program.admit(&mut worker, &mut Pace::none()).unwrap();
            let jobs = run_queued(&mut worker);
            assert_eq!(jobs.len(), 1);
            jobs[0]
        }

        let mut db = Db::new();
        let mut data = conversation(&mut db);
        data["comment-priorities"] = json!({"0": 1.5, "1": 2.0});
        db.python(4, &data);

        let rule = RuleConfig::StoredWeights1;
        let job = publish(&db, &rule.to_plain());
        assert_eq!(latest(&mut db), job);
        let record = db.record(job);
        assert_eq!(record.capture.math_tick, 4);
        let capture = RoutingCapture::from_stored(&db.input(&record.capture.sha256)).unwrap();
        let frames = decode::frames(&capture, &rule, &SourceLimits::default()).unwrap();
        let result = db.result(job);
        assert_eq!(
            result.output,
            Plan::build(&frames, &rule).unwrap().to_stored()
        );
        assert_eq!(stored_scores(&read_plan(&result)), priorities(&data));

        // Restart with a different rule, leaving the math row untouched.
        let params = DivisiveGicParams::new(DivisiveGicSettings {
            h: 1,
            ..DivisiveGicParams::default().settings()
        })
        .unwrap();
        let job = publish(&db, &params.to_plain());
        let held = load_pair(&db, &params);
        assert_eq!(held.update().job_id, *job.as_bytes());
        assert_eq!(held.update().math_tick, Some(4));
        let CachedPlan::Pair(pair) = held.plan() else {
            panic!("expected a pair")
        };
        assert_eq!(pair.scores().len(), 3);
        assert_eq!(
            pair.draw(&[0, 1], 0.0, Some(1)).unwrap().column(),
            Column::Later
        );
    }

    // Run separately in check-queue-rs after the other database tests.
    // The child reads our actual publication before Db drops the database.
    #[test]
    #[ignore = "cross-package test with the API test binary and a disposable Postgres"]
    fn published_pair_reaches_the_api_loader() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(7, &data);
        let job = admit_pair(&db, &s);
        assert_eq!(run_queued(&mut worker(&db, &s)), [job.job_id]);
        let child = std::process::Command::new(env!("CARGO"))
            .current_dir(repository().join("queue-rs"))
            .args([
                "test",
                "--locked",
                "-j",
                "4",
                "-p",
                "polis-api",
                "--bin",
                "polis-api",
                "--features",
                "db-tests",
                "--",
                "--ignored",
                "--exact",
                "routing_weights::load::pair_load_tests::read_the_scores_workers_publication",
            ])
            .env("PUBLISHED_PAIR_TEST_URL", url_for(&db.name, "postgres"))
            .env("PUBLISHED_PAIR_TEST_RULE", s.pairs[0].to_plain())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    }

    #[test]
    fn published_source_is_the_full_capture_digest_in_facts_and_bytes() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        for tick in [3, 7] {
            db.python(tick, &data);
            let job = admit_pair(&db, &s);
            assert_eq!(run_queued(&mut worker(&db, &s)), [job.job_id]);
            let row = db.result(job.job_id);
            let digest = row.facts["plan_source"].as_str().unwrap();
            assert_eq!(digest.len(), 64);
            assert!(
                digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert_eq!(digest, sha256_hex(&db.input(&job.capture_digest)));
            assert_eq!(row.facts["math_tick"].as_i64(), Some(tick));
            let record = db.record(job.job_id);
            assert_eq!(record.plan_source, digest);
            assert_eq!(record.capture.source_id, job.source_id);
            let held = load_pair(&db, &s.pairs[0]);
            assert_eq!(held.update().math_tick, Some(tick));
            assert_eq!(held.update().skipped_updates, Some(job.skipped_updates));
            assert_eq!(held.update().job_id, *job.job_id.as_bytes());
            let CachedPlan::Pair(pair) = held.plan() else {
                panic!("wrong format")
            };
            assert_eq!(pair.source().as_str(), digest);
        }
    }

    #[test]
    fn votes_and_a_mark_give_the_hand_counted_draws_under_both_early_terms() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let data = conversation(&mut db);
        // P = 13/16 for both comments. One mark among two responses
        // contributes 2/10 in one group. There is no embedding source.
        let lift = (1.0 + 0.15 * (1.0 - (-0.4_f64).exp())).sqrt();
        // In half units the fitted lengths are 2, 1, 2 in stored order.
        let rms = 3.0_f64.sqrt();
        for (early, x0, x1) in [
            (EarlyTerm::Spread, 0.5, 0.0),
            (
                EarlyTerm::Extremity { n: 2, r: 1.0 },
                1.0 / (1.0 + rms),
                2.0 / (2.0 + rms),
            ),
        ] {
            let s = config(&db, early);
            db.python(4, &data);
            let job = admit_pair(&db, &s);
            // A later update, changed flags and lost live marks must not alter this job.
            db.python(5, &json!({}));
            db.su
                .batch_execute(
                    "UPDATE votes SET high_priority=false; UPDATE comments SET active=false",
                )
                .unwrap();
            assert_eq!(run_queued(&mut worker(&db, &s)), [job.job_id]);
            let held = load_pair(&db, &s.pairs[0]);
            assert_eq!(held.update().math_tick, Some(4));
            let CachedPlan::Pair(pair) = held.plan() else {
                panic!("wrong format")
            };
            assert_eq!(pair.scores().len(), 3);
            let meta = pair.scores()[2].1;
            assert_eq!((meta.early(), meta.later()), (49.0, 1.0));
            // Smoothed side shares are 3/4 and 1/4, then 3/4 twice.
            for (stage, column, a, b) in [
                (0, Column::Early, (0.5 + x0) * lift, 0.5 + x1),
                (1, Column::Later, (0.5 + 3.0_f64.sqrt() / 4.0) * lift, 1.25),
            ] {
                let first = a / (a + b);
                for unit in [0.0, 0.5, 0.9] {
                    let draw = pair.draw(&[0, 1], unit, Some(stage)).unwrap();
                    let (tid, chance) = if unit < first {
                        (0, first)
                    } else {
                        (1, 1.0 - first)
                    };
                    assert_eq!((draw.column(), draw.tid()), (column, tid));
                    assert!((draw.probability() - chance).abs() < 1e-12);
                    assert!((draw.pick().total() - 13.0 / 16.0 * (a + b)).abs() < 1e-12);
                }
            }
            db.su
                .batch_execute(
                    "UPDATE votes SET high_priority=true WHERE pid=10 AND tid=0;
                UPDATE comments SET active=true WHERE tid<3",
                )
                .unwrap();
        }
    }

    #[test]
    fn stored_weight_fixtures_keep_identical_bytes_with_paired_settings() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        for (n, (name, doc)) in documents().into_iter().enumerate() {
            db.python(10 * (n as i64 + 1), &doc);
            let job = admit_one(&db);
            let ctx = db.context(job.job_id);
            let old = RoutingStep::new(SourceLimits::default());
            let expected = old
                .run(&ctx, old.read(&mut db.login(), &ctx).unwrap())
                .unwrap();
            assert_eq!(run_queued(&mut worker(&db, &s)), [job.job_id]);
            let result = db.result(job.job_id);
            assert_eq!(result.output, expected.output, "{name}");
            assert_eq!(
                result.input_digest,
                expected.input.as_deref().map(sha256_hex)
            );
            assert_eq!(result.facts, expected.facts);
            assert_eq!(
                stored_scores(&read_plan(&result)),
                priorities(&doc),
                "{name}"
            );
        }
    }

    #[test]
    fn dropped_notice_still_allows_a_cold_web_load() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(2, &data);
        let job = admit_pair(&db, &s);
        let (dsn, cut) = cut_once(&db, Cut::Notify);
        let mut w = db.worker_of(
            Box::new(RoutingStep::configured(&s)),
            &[("QUEUE_DATABASE_URL", &dsn)],
        );
        let notices = Arc::new(Notices::default());
        w.after_commit(program::notify(notices.clone()));
        assert_eq!(run_queued(&mut w), [job.job_id]);
        assert!(cut.load(Ordering::SeqCst));
        assert_eq!(counts(&notices), (0, 1, 0));
        drop(w);
        let held = load_pair(&db, &s.pairs[0]);
        assert_eq!(held.update().job_id, *job.job_id.as_bytes());
    }

    fn latest(db: &mut Db) -> Uuid {
        db.scalar(
            "SELECT job_id FROM math_routing_latest WHERE env=$1 AND zid=$2",
            &[&ENV, &ZID],
        )
    }

    #[test]
    fn lease_lost_while_scoring_leaves_the_previous_pair_current() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(1, &data);
        let first = admit_pair(&db, &s);
        run_queued(&mut worker(&db, &s));
        db.python(2, &data);
        let second = admit_pair(&db, &s);
        let admin = url_for(&db.name, "postgres");
        let mut w = db.worker_with(Box::new(During {
            inner: RoutingStep::configured(&s),
            with: move |ctx: &JobContext| {
                expire(&mut Client::connect(&admin, NoTls).unwrap(), ctx.job_id());
                None
            },
        }));
        assert_eq!(
            w.pass().unwrap(),
            Pass::Ran {
                job_id: second.job_id,
                outcome: Outcome::Fenced
            }
        );
        assert_eq!(latest(&mut db), first.job_id);
        assert!(
            store::result(&mut db.su, ENV, second.job_id)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.count("SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'"),
            1
        );
    }

    #[test]
    fn restart_after_admission_claim_read_scoring_and_commit_recovers_from_postgres() {
        let _timer = crate::timing::start();
        for stage in ["admission", "claim", "read", "score", "commit"] {
            let mut db = Db::new();
            let s = config(&db, EarlyTerm::Spread);
            let data = conversation(&mut db);
            db.python(2, &data);
            let initial = admit_pair(&db, &s);
            let mut job = initial.clone();
            if stage != "admission" {
                let mut w = worker(&db, &s);
                let lease = w.claim().unwrap().unwrap();
                assert_eq!(lease.job_id, initial.job_id);
                if stage != "claim" {
                    let ctx = store::job_context(w.db().unwrap(), &lease)
                        .unwrap()
                        .unwrap();
                    let step = RoutingStep::configured(&s);
                    let read = step.read(w.db().unwrap(), &ctx).unwrap();
                    if stage != "read" {
                        let out = step.run(&ctx, read).unwrap();
                        if stage == "commit" {
                            assert!(matches!(
                                store::finish(w.db().unwrap(), &lease, &ctx, &out).unwrap(),
                                store::Finish::Succeeded { .. }
                            ));
                        }
                    }
                }
                drop(w);
                if stage != "commit" {
                    expire(&mut db.su, initial.job_id);
                    assert_eq!(db.count("SELECT count(*) FROM math_routing_latest"), 0);
                    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
                    job = admit_pair(&db, &s);
                    assert!(job.after_a_lost_job);
                    assert_eq!(job.capture_digest, initial.capture_digest);
                }
            }
            let mut fresh = worker(&db, &s);
            if stage == "commit" {
                assert!(run_queued(&mut fresh).is_empty());
            } else {
                assert_eq!(run_queued(&mut fresh), [job.job_id]);
            }
            drop(fresh);
            // No after-commit hook ran. A cold loader needs only the pointer.
            assert_eq!(
                load_pair(&db, &s.pairs[0]).update().job_id,
                *job.job_id.as_bytes()
            );
            assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 1);
            let row = db.result(job.job_id);
            db.su
                .batch_execute("DELETE FROM math_main; UPDATE comments SET active=false")
                .unwrap();
            let ctx = db.context(job.job_id);
            let step = RoutingStep::configured(&s);
            let read = step.read(&mut db.login(), &ctx).unwrap();
            let again = step.run(&ctx, read).unwrap();
            assert_eq!(row.output, again.output, "{stage}");
            assert_eq!(row.facts, again.facts);
            assert_eq!(row.input_digest, again.input.as_deref().map(sha256_hex));
        }
    }

    #[test]
    fn competing_finishes_commit_one_result_and_one_pointer() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(4, &data);
        let job = admit_pair(&db, &s);
        let lease = worker(&db, &s).claim().unwrap().unwrap();
        let ctx = db.context(job.job_id);
        let step = RoutingStep::configured(&s);
        let read = step.read(&mut db.login(), &ctx).unwrap();
        let out = step.run(&ctx, read).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let finish = |mut client: Client| {
            barrier.wait();
            store::finish(&mut client, &lease, &ctx, &out).unwrap()
        };
        let (one, two) = (db.login(), db.login());
        let results = std::thread::scope(|scope| {
            let other = scope.spawn(|| finish(one));
            [finish(two), other.join().unwrap()]
        });
        assert!(results.contains(&store::Finish::Succeeded {
            output_sha256: sha256_hex(&out.output)
        }));
        assert!(results.contains(&store::Finish::Fenced));
        assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 1);
        assert_eq!(
            db.count("SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'"),
            1
        );
        assert_eq!(latest(&mut db), job.job_id);
    }

    #[test]
    fn newer_publication_rolls_back_the_entire_finish() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(1, &data);
        let first = admit_pair(&db, &s);
        run_queued(&mut worker(&db, &s));
        db.python(2, &data);
        let second = admit_pair(&db, &s);
        let lease = worker(&db, &s).claim().unwrap().unwrap();
        let ctx = db.context(second.job_id);
        let step = RoutingStep::configured(&s);
        let read = step.read(&mut db.login(), &ctx).unwrap();
        let out = step.run(&ctx, read).unwrap();
        // Inject a higher publication order after the previous result was
        // verified. Keep the view joined to a complete, loadable result.
        db.su
            .batch_execute(
                "BEGIN; UPDATE math_job_results SET order_key=9;
            UPDATE math_routing_latest SET order_key=9; COMMIT",
            )
            .unwrap();
        let before = db.count("SELECT count(*) FROM math_job_inputs");
        assert_eq!(
            store::finish(&mut db.login(), &lease, &ctx, &out).unwrap(),
            store::Finish::Refused("routing_latest_not_advanced".into())
        );
        assert_eq!(db.count("SELECT count(*) FROM math_job_inputs"), before);
        assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 1);
        assert_eq!(
            db.count("SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'"),
            1
        );
        let held = load_pair(&db, &s.pairs[0]);
        assert_eq!(held.update().job_id, *first.job_id.as_bytes());
        assert_eq!(held.update().order_key, 9);
        assert_eq!(db.job_state(second.job_id), "running");
    }

    #[test]
    fn pruned_capture_cannot_be_replaced_by_a_newer_math_update() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let s = config(&db, EarlyTerm::Spread);
        let data = conversation(&mut db);
        db.python(1, &data);
        let job = admit_pair(&db, &s);
        assert_eq!(
            db.su
                .execute(
                    "DELETE FROM math_job_inputs WHERE env=$1 AND zid=$2 AND digest=$3",
                    &[&ENV, &ZID, &job.capture_digest]
                )
                .unwrap(),
            1
        );
        db.python(3, &data);
        assert_eq!(
            worker(&db, &s).pass().unwrap(),
            Pass::Ran {
                job_id: job.job_id,
                outcome: Outcome::Failed {
                    code: "routing_capture_missing".into(),
                    state: "dead".into()
                }
            }
        );
        assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
        assert_eq!(db.count("SELECT count(*) FROM math_routing_latest"), 0);
    }
}
