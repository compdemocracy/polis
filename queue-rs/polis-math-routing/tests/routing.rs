//! The routing weights job's due query and admission against a throwaway
//! PostgreSQL 17 holding the repository's whole release chain, applied by the
//! migration runner. The worker's login is one role granted both
//! `polis_queue_executor` and `polis_math_worker`, as migration 000051's own
//! test grants it. The read pool's sessions read as `polis_math_worker`.
//! The math worker runs a stand-in for admission tests and the real step
//! for pinned batches. Run with `--features jobs-integration` and
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../tests/support/teardown.rs"]
mod teardown;
#[path = "../../tests/support/timing.rs"]
mod timing;

use polis_math_routing::{
    admission::{self, Outcome, PassReport},
    capture::{ROUTING_CAPTURE_SQL, RoutingCapture},
    due::{self, End, Start},
    program::Routing,
    read_pool::{ReadPool, Session},
    settings::RoutingSettings,
};
use polis_queue_adapter::jobs::{
    config::{self, Load},
    math::{
        self, MathKind, Pass, Step, StepFailure, Steps, Stop,
        pace::{FIRST_ASIDE, Pace},
        store::{self, ChainState, JobContext, Output},
    },
};
use polis_routing_plan::{RuleConfig, SourceLimits};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Barrier, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const LOGIN: &str = "polis_routing_worker_test";
const TEMPLATE: &str = "routing_release";
/// This build's code identity: what the admission records and the run reports.
const CODE: &str = polis_math_routing::CODE_DIGEST;
/// An earlier build's code identity.
const OTHER_CODE: &str = "fedcba9876543210fedcba9876543210fedcba98";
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

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The template: the release chain applied by the runner, two conversations
/// and the worker's login (a cluster-wide role).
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
    let release = polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
    let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    drop(runner);
    let mut t = Client::connect(&dsn, NoTls).unwrap();
    t.batch_execute(
        "INSERT INTO users DEFAULT VALUES;
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'fixture one' FROM users;
         INSERT INTO conversations(zid,owner,topic) SELECT 2,max(uid),'fixture two' FROM users;",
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
    /// The table Python's updates are written to.
    rows: &'static str,
}

impl Db {
    fn new() -> Self {
        ensure_template();
        let name = format!("r_{}", Uuid::new_v4().simple());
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
        Db {
            name,
            su,
            rows: "math_main",
        }
    }

    /// The worker's own connection (the admitting transactions).
    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// A fresh read pool, as a worker that just started would open (one
    /// database here: the due session's primary and the capture session's
    /// replica are the same).
    fn pool(&self) -> ReadPool {
        let (due, capture) = (url_for(&self.name, LOGIN), url_for(&self.name, LOGIN));
        ReadPool::new(
            move || Ok(Client::connect(&due, NoTls)?),
            move || Ok(Client::connect(&capture, NoTls)?),
        )
    }

    /// The math worker mode, running routing weights jobs with `step`.
    fn worker(&self, step: impl Step + 'static) -> math::Worker {
        let steps = Steps::routing(Box::new(step));
        math::start(&self.config(), steps).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn config(&self) -> config::Config {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            ("POLIS_JOBS_MATH_KINDS", "routing_weights".to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        }
    }

    /// Conversations 1 to `n`, each with one update whose document takes
    /// `seconds` to fetch.
    fn conversations(&mut self, n: i32, seconds: f64) -> RoutingSettings {
        self.su
            .execute(
                "INSERT INTO conversations(zid,owner,topic)
                 SELECT g,(SELECT max(uid) FROM users),'fixture' FROM generate_series(3,$1::int) g",
                &[&n],
            )
            .unwrap();
        for zid in 1..=n {
            self.slow_tick(zid, 1, seconds);
        }
        let zids: Vec<i32> = (1..=n).collect();
        settings(&zids, &[RuleConfig::StoredWeights1], 1)
    }

    /// Runs the worker's own loop with the scores program's admission and
    /// `step`, until `done` or a minute.
    fn drive(
        &self,
        s: &RoutingSettings,
        step: impl Step + 'static,
        done: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        let mut worker = self.worker(step);
        let mut program = Routing::new(s.clone(), self.pool());
        let started = Instant::now();
        let stop: Stop = Arc::new(move || started.elapsed() > Duration::from_secs(60) || done());
        assert_eq!(
            math::drive(&self.config(), &mut worker, &mut program, &stop),
            0
        );
    }

    /// From here the column is `json`, as production's is, and a document that
    /// names `seconds` takes that long each time it is fetched. The tick and
    /// `modified` beside it are read at once.
    fn slow_documents(&mut self) {
        self.su
            .batch_execute(
                "ALTER TABLE math_main RENAME TO math_main_rows;
                 ALTER TABLE math_main_rows ALTER COLUMN data TYPE json USING data::json;
                 CREATE FUNCTION slow_document(d json) RETURNS json LANGUAGE plpgsql STABLE AS
                   'BEGIN PERFORM pg_sleep((d->>''seconds'')::float8)
                      WHERE d->>''seconds'' IS NOT NULL; RETURN d; END';
                 CREATE VIEW math_main AS SELECT zid, math_env, slow_document(data) AS data,
                   last_vote_timestamp, math_tick, caching_tick, modified FROM math_main_rows;
                 GRANT SELECT ON math_main TO polis_math_worker;",
            )
            .unwrap();
        self.rows = "math_main_rows";
    }

    /// Python's update whose document takes `seconds` to fetch.
    fn slow_tick(&mut self, zid: i32, tick: i64, seconds: f64) {
        let mut data = document(tick);
        data["seconds"] = json!(seconds);
        self.math(zid, LABEL, tick, 100 + tick, &data);
    }

    /// Python's update of one conversation under a label: the row is
    /// written whole, as the engine's writer does.
    fn math(&mut self, zid: i32, label: &str, tick: i64, modified: i64, data: &Value) {
        self.su
            .execute(
                &format!(
                    "INSERT INTO {}(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                     VALUES($1,$2,$3,$4,$5,7,$6)
                     ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
                       last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
                       modified=EXCLUDED.modified",
                    self.rows
                ),
                &[&zid, &label, data, &(1000 + tick), &tick, &modified],
            )
            .unwrap();
    }

    fn tick(&mut self, zid: i32, tick: i64) {
        let data = document(tick);
        self.math(zid, LABEL, tick, 100 + tick, &data);
    }

    fn scalar<T: for<'a> postgres::types::FromSql<'a>>(
        &mut self,
        sql: &str,
        args: &[&(dyn postgres::types::ToSql + Sync)],
    ) -> T {
        self.su.query_one(sql, args).unwrap().get(0)
    }

    fn job_state(&mut self, job: Uuid) -> String {
        self.scalar(
            "SELECT state FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &job],
        )
    }

    fn jobs(&mut self) -> i64 {
        self.scalar(
            "SELECT count(*) FROM polis_queue_jobs WHERE env=$1 AND stage='math_compute'",
            &[&ENV],
        )
    }

    fn chain(&mut self, root: Uuid) -> store::Chain {
        store::chain(&mut self.su, ENV, root).unwrap().unwrap()
    }

    fn manifest(&mut self, job: Uuid) -> Value {
        // The manifest is the run's input, named by its digest.
        let digest: String = self.scalar(
            "SELECT r.input_sha256 FROM polis_queue_runs r JOIN polis_queue_jobs q
             ON q.env=r.env AND q.run_id=r.run_id WHERE q.env=$1 AND q.job_id=$2",
            &[&ENV, &job],
        );
        let body: Vec<u8> = self.scalar(
            "SELECT body FROM math_job_inputs WHERE env=$1 AND digest=$2",
            &[&ENV, &digest],
        );
        serde_json::from_slice(&body).unwrap()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        teardown::database(Client::connect(&admin_url(), NoTls), &self.name, None);
    }
}

/// A document as the Python engine writes it, every field consistent: one
/// group of three participants in one base cluster, three comments.
fn document(tick: i64) -> Value {
    json!({
        "zid": 1, "math_tick": tick, "n": 3,
        "tids": [3, 7, 1],
        "mod-out": [7], "mod-in": [], "meta-tids": [1],
        "in-conv": [11, 12, 15],
        "pca": {"center": [0.25, 0.5], "comps": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                "comment-projection": [[0.0]], "comment-extremity": [0.5, 0.0, 1.25]},
        "base-clusters": {"x": [0.5], "y": [-0.5], "id": [0], "count": [3], "members": [[11, 12, 15]]},
        "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
        "user-vote-counts": {"11": 2, "12": 1, "15": tick},
        "votes-base": null,
        "repness": {"0": []},
        "consensus": {"agree": [], "disagree": []},
        "comment-priorities": {"3": 1.5, "7": 0.25, "1": 2.0},
        "group-votes": {"0": {"n-members": 3, "votes": {
            "3": {"A": 1, "D": 1, "S": 3}, "7": {"A": 0, "D": 0, "S": 1},
            "1": {"A": 2, "D": 0, "S": 2}}}}
    })
}

fn settings(zids: &[i32], rules: &[RuleConfig], k: u32) -> RoutingSettings {
    let s = RoutingSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: zids.iter().copied().collect(),
        rules: rules.to_vec(),
        every_updates: k,
        max_capture_bytes: 4 * 1024 * 1024,
        source_limits: SourceLimits::default(),
    };
    s.check().unwrap();
    s
}

fn one() -> RoutingSettings {
    settings(&[1], &[RuleConfig::StoredWeights1], 1)
}

/// A stand-in for the run: a fixed output, or a failure.
struct Fixed {
    fail: Option<StepFailure>,
    code: &'static str,
}

impl Step for Fixed {
    fn kind(&self) -> MathKind {
        MathKind::RoutingWeights
    }

    fn run(
        &self,
        job: &JobContext,
        _read: polis_queue_adapter::jobs::math::Read,
    ) -> Result<Output, StepFailure> {
        if let Some(f) = &self.fail {
            return Err(f.clone());
        }
        Ok(Output {
            output: format!("weights for {}", job.source_id()).into_bytes(),
            input: Some(job.manifest().to_vec()),
            facts: json!({"order_key": job.order_key()}),
            code_digest: self.code.into(),
        })
    }
}

fn ok_step() -> Fixed {
    Fixed {
        fail: None,
        code: CODE,
    }
}

/// Runs the math worker until no routing job is ready.
fn finish_all(db: &Db, step: Fixed) -> usize {
    let mut w = db.worker(step);
    let mut n = 0;
    loop {
        match w.pass().unwrap() {
            Pass::Idle => return n,
            Pass::Ran { .. } => n += 1,
        }
    }
}

fn pass(db: &Db, s: &RoutingSettings) -> PassReport {
    let report = admission::pass(&mut db.login(), &mut db.pool(), s).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report
}

fn the_one_admitted(r: &PassReport) -> admission::Admitted {
    let a = r.admitted();
    assert_eq!(a.len(), 1, "{r:?}");
    a[0].clone()
}

#[test]
fn due_admits_when_math_tick_moved() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    assert_eq!(
        (
            first.math_tick,
            first.previous_job_id,
            first.skipped_updates,
            first.new
        ),
        (1, None, 0, true)
    );
    assert_eq!(first.root_job_id, first.job_id);
    // The source id names the tick and the stored capture.
    assert_eq!(
        first.source_id,
        format!("tick:1;capture:{}", first.capture_digest)
    );
    let stored: Vec<u8> = db.scalar(
        "SELECT body FROM math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
        &[&ENV, &first.capture_digest],
    );
    let stored: Value = serde_json::from_slice(&stored).unwrap();
    assert_eq!(
        (stored["math_tick"].clone(), stored["schema"].clone()),
        (json!(1), json!("polis-math.routing-capture/1"))
    );
    assert!(stored["projection"]["group-votes"].is_object());
    // The manifest names the capture, the rule, the code and no previous job.
    let m = db.manifest(first.job_id);
    assert_eq!(m["capture"]["sha256"], json!(first.capture_digest));
    assert_eq!(m["capture"]["math_tick"], json!(1));
    assert_eq!(m["capture"]["t"], json!(1001));
    assert_eq!(m["previous"], Value::Null);
    assert_eq!(m["code_digest"], json!(CODE));
    assert_eq!(
        m["rule"]["text"],
        json!(RuleConfig::StoredWeights1.to_plain())
    );
    assert_eq!(m["kind"], json!("routing_weights"));
    // Finished, then Python moves: the next job continues from the first.
    assert_eq!(finish_all(&db, ok_step()), 1);
    db.tick(1, 2);
    let second = the_one_admitted(&pass(&db, &s));
    assert_eq!(
        (second.math_tick, second.previous_job_id, second.root_job_id),
        (2, Some(first.job_id), first.job_id)
    );
    let m = db.manifest(second.job_id);
    let out: String = db.scalar(
        "SELECT output_sha256 FROM math_job_results WHERE env=$1 AND job_id=$2",
        &[&ENV, &first.job_id],
    );
    assert_eq!(
        m["previous"],
        json!({"job_id": first.job_id.to_string(), "output_sha256": out, "math_tick": 1, "order_key": 1})
    );
    assert_eq!(m["skipped_updates"], json!(0));
}

#[test]
fn due_admits_nothing_when_tick_unchanged() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    let r = pass(&db, &s);
    assert!(r.acted.is_empty(), "{r:?}");
    // Python rewrote the row with the same tick (a new modified): still nothing.
    let data = document(1);
    db.math(1, LABEL, 1, 999, &data);
    assert!(pass(&db, &s).acted.is_empty());
    assert_eq!(db.jobs(), 1);
}

#[test]
fn due_ignores_math_tick_minus_one() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    // No row at all.
    assert!(pass(&db, &s).acted.is_empty());
    // A row before any math committed (the column's default).
    db.su
        .execute(
            "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) VALUES(1,$1,$2,1000)",
            &[&LABEL, &document(0)],
        )
        .unwrap();
    assert!(pass(&db, &s).acted.is_empty());
    assert_eq!(db.jobs(), 0);
}

#[test]
fn due_reads_only_the_served_label() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    let data = document(9);
    db.math(1, "staging", 9, 109, &data);
    assert!(pass(&db, &s).acted.is_empty());
    db.tick(1, 2);
    let a = the_one_admitted(&pass(&db, &s));
    assert_eq!(a.math_tick, 2);
}

#[test]
fn due_admits_one_job_in_flight_per_chain() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    for t in 2..5 {
        db.tick(1, t);
        let r = pass(&db, &s);
        assert!(r.acted.is_empty(), "tick {t}: {r:?}");
    }
    assert_eq!(db.jobs(), 1);
    assert_eq!(db.job_state(first.job_id), "queued");
}

#[test]
fn due_coalesces_a_burst_into_one_job_on_the_newest_tick_and_records_the_skipped() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    for t in 2..=6 {
        db.tick(1, t);
        pass(&db, &s);
    }
    finish_all(&db, ok_step());
    let next = the_one_admitted(&pass(&db, &s));
    assert_eq!(
        (next.math_tick, next.skipped_updates, next.previous_job_id),
        (6, 4, Some(first.job_id))
    );
    assert_eq!(db.manifest(next.job_id)["skipped_updates"], json!(4));
    assert_eq!(db.jobs(), 2);
}

#[test]
fn due_waits_for_k_updates() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(&[1], &[RuleConfig::StoredWeights1], 3);
    db.tick(1, 1);
    the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    for t in 2..=3 {
        db.tick(1, t);
        assert!(pass(&db, &s).acted.is_empty(), "tick {t}");
    }
    db.tick(1, 4);
    let a = the_one_admitted(&pass(&db, &s));
    assert_eq!((a.math_tick, a.skipped_updates), (4, 2));
    assert_eq!(db.manifest(a.job_id)["every_updates"], json!(3));
}

#[test]
fn due_orders_chains_by_oldest_captured_input() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(&[1, 2], &[RuleConfig::StoredWeights1], 1);
    let (d1, d2) = (document(1), document(1));
    db.math(1, LABEL, 1, 500, &d1);
    db.math(2, LABEL, 1, 200, &d2);
    let order: Vec<i32> = due::due(db.pool().session(Session::Due).unwrap(), &s)
        .unwrap()
        .iter()
        .map(|d| d.view.zid)
        .collect();
    assert_eq!(order, vec![2, 1]);
    let r = pass(&db, &s);
    let zids: Vec<i32> = r.admitted().iter().map(|a| a.zid).collect();
    assert_eq!(zids, vec![2, 1]);
}

#[test]
fn due_supersedes_a_chain_when_tick_goes_down() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 5);
    let old = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    // The database was refreshed: Python's tick starts again lower.
    db.tick(1, 2);
    let r = pass(&db, &s);
    let acted = &r.acted[0];
    assert!(
        matches!(&acted.ended, Some(End::Supersede { reason, .. }) if reason.contains("went down from 5 to 2")),
        "{r:?}"
    );
    let new = the_one_admitted(&r);
    assert_eq!((new.math_tick, new.previous_job_id), (2, None));
    assert_ne!(new.root_job_id, old.root_job_id);
    let c = db.chain(old.root_job_id);
    assert_eq!(c.state, ChainState::Superseded);
    assert_eq!(db.chain(new.root_job_id).state, ChainState::Active);
}

#[test]
fn a_superseded_chains_queued_job_is_never_started() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 5);
    let old = the_one_admitted(&pass(&db, &s));
    // Python's tick went down while the job waited.
    db.tick(1, 1);
    let r = pass(&db, &s);
    let new = the_one_admitted(&r);
    assert_eq!(db.chain(old.root_job_id).state, ChainState::Superseded);
    // Only the new chain's job runs; the old one is cancelled by the sweep.
    let mut w = db.worker(ok_step());
    let Pass::Ran { job_id, .. } = w.pass().unwrap() else {
        panic!("idle")
    };
    assert_eq!(job_id, new.job_id);
    w.reap().unwrap();
    assert_eq!(db.job_state(old.job_id), "cancelled");
}

fn saved_start_after_stop(oversized: bool) {
    let mut db = Db::new();
    let mut s = one();
    db.tick(1, 1);
    let saved = due::due(db.pool().session(Session::Due).unwrap(), &s)
        .unwrap()
        .remove(0);
    let first = the_one_admitted(&pass(&db, &s));
    finish_all(
        &db,
        Fixed {
            fail: Some(StepFailure::permanent("routing_plan_refused")),
            code: CODE,
        },
    );
    db.tick(1, 2);
    if oversized {
        s.max_capture_bytes = 1;
    }
    let acted = admission::act(&mut db.login(), &mut db.pool(), &s, &saved).unwrap();
    assert!(matches!(acted.outcome, Outcome::Skipped(_)), "{acted:?}");
    let current = due::read_views(&mut db.login(), &s)
        .unwrap()
        .remove(0)
        .chain
        .unwrap();
    assert_eq!(current.root_job_id, first.root_job_id);
    assert_eq!(current.state, ChainState::Stopped);
    assert_eq!(
        db.scalar::<i64>("SELECT count(*) FROM math_job_chains", &[]),
        1
    );
    assert_eq!(db.jobs(), 1);
}

#[test]
fn stale_root_after_terminal_stop() {
    let _timer = timing::start();
    saved_start_after_stop(false);
}

#[test]
fn stale_refusal_after_terminal_stop() {
    let _timer = timing::start();
    saved_start_after_stop(true);
}

#[test]
fn failed_routing_job_stays_stopped_on_a_new_or_rewound_input() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    let failing = Fixed {
        fail: Some(StepFailure::permanent("routing_plan_refused")),
        code: CODE,
    };
    finish_all(&db, failing);
    assert_eq!(db.job_state(first.job_id), "dead");
    let c = db.chain(first.root_job_id);
    assert_eq!(c.state, ChainState::Stopped);
    assert!(c.state_reason.unwrap().contains("routing_plan_refused"));
    // No input changed: nothing, however often it is asked.
    for _ in 0..3 {
        assert!(pass(&db, &s).acted.is_empty());
    }
    for tick in [2, 0] {
        db.tick(1, tick);
        assert!(pass(&db, &s).acted.is_empty());
    }
    assert_eq!(db.jobs(), 1);
}

#[test]
fn a_cancelled_or_reaped_newest_job_ends_its_chain_in_the_due_query() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    // Cancelled from outside the worker (an operator): the chain record
    // still says active; the due query reads the job's state.
    let v: Value = db.scalar("SELECT pd_job_view($1,$2::uuid)", &[&ENV, &first.job_id]);
    let version: i64 = v["mgmt_version"]
        .as_i64()
        .or_else(|| v["mgmt_version"].as_str().and_then(|s| s.parse().ok()))
        .unwrap();
    let reply: Value = db.scalar(
        "SELECT pq_cancel($1,$2::uuid,$3::bigint)",
        &[&ENV, &first.job_id, &version],
    );
    assert_eq!(reply["outcome"], json!("cancelled"), "{reply}");
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Active);
    let r = pass(&db, &s);
    assert!(
        matches!(&r.acted[0].ended, Some(End::Stop { reason, .. }) if reason.contains("cancelled")),
        "{r:?}"
    );
    assert!(matches!(r.acted[0].outcome, Outcome::Ended));
    let c = db.chain(first.root_job_id);
    assert_eq!(c.state, ChainState::Stopped);
    // A new chain at the next update.
    db.tick(1, 2);
    let next = the_one_admitted(&pass(&db, &s));
    assert_ne!(next.root_job_id, first.root_job_id);
}

#[test]
fn a_new_compatible_code_identity_leaves_a_quiet_conversation_alone() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(&[1], &[RuleConfig::StoredWeights1, RuleConfig::Uniform1], 1);
    db.tick(1, 5);
    let first = pass(&db, &s);
    assert_eq!(first.admitted().len(), 2);
    finish_all(
        &db,
        Fixed {
            fail: None,
            code: OTHER_CODE,
        },
    );
    // Polling with a different compatible code digest on unchanged tick 5 creates zero churn.
    let r = pass(&db, &s);
    assert!(r.acted.is_empty(), "{r:?}");
    assert_eq!(db.jobs(), 2);
    // On the next update (tick 6), this build continues the same active chains.
    db.tick(1, 6);
    let next = pass(&db, &s);
    assert_eq!(next.admitted().len(), 2, "{next:?}");
    for a in next.admitted() {
        let old = first
            .admitted()
            .into_iter()
            .find(|o| o.chain_key == a.chain_key)
            .unwrap();
        assert_eq!(a.root_job_id, old.root_job_id);
        assert_eq!(a.previous_job_id, Some(old.job_id));
    }
    assert_eq!(finish_all(&db, ok_step()), 2);
    assert!(pass(&db, &s).acted.is_empty());
}

#[test]
fn the_due_query_reads_only_the_newest_chain_of_a_key() {
    let _timer = timing::start();
    // Retention (which deletes older stopped chains) is the run's piece; the
    // due query never reads past the newest chain of a key.
    let mut db = Db::new();
    let s = one();
    let fail = |failure| Fixed {
        fail: Some(failure),
        code: CODE,
    };
    db.tick(1, 4);
    let older = the_one_admitted(&pass(&db, &s));
    finish_all(&db, fail(StepFailure::retry("routing_reads_failed")));
    db.tick(1, 5);
    let newer = the_one_admitted(&pass(&db, &s));
    finish_all(&db, fail(StepFailure::permanent("routing_plan_refused")));
    assert_eq!(db.chain(older.root_job_id).state, ChainState::Stopped);
    assert_eq!(db.chain(newer.root_job_id).state, ChainState::Stopped);
    // Tick 5: due by the older stopped chain (4), not by the newer (5).
    let views = due::read_views(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    assert_eq!(
        views[0].chain.as_ref().unwrap().root_job_id,
        newer.root_job_id
    );
    assert!(pass(&db, &s).acted.is_empty());
}

#[test]
fn no_stop_ends_because_time_passed() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    finish_all(
        &db,
        Fixed {
            fail: Some(StepFailure::permanent("routing_plan_refused")),
            code: CODE,
        },
    );
    // A day passes on every stored time.
    db.su
        .batch_execute(
            "UPDATE math_job_chains SET created_at=created_at-interval '1 day', updated_at=updated_at-interval '1 day';
             UPDATE math_job_admissions SET created_at=created_at-interval '1 day';",
        )
        .unwrap();
    assert!(pass(&db, &s).acted.is_empty());
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Stopped);
    // An in-flight job on the other rule still holds its chain a day later.
    let s = settings(&[1], &[RuleConfig::Uniform1], 1);
    db.tick(1, 2);
    let second = the_one_admitted(&pass(&db, &s));
    db.su
        .batch_execute("UPDATE math_job_admissions SET created_at=created_at-interval '1 day';")
        .unwrap();
    db.tick(1, 3);
    assert!(pass(&db, &s).acted.is_empty());
    assert_eq!(db.job_state(second.job_id), "queued");
}

#[test]
fn capture_shared_by_two_chains_is_stored_once_and_is_the_same_for_every_rule() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(&[1], &[RuleConfig::StoredWeights1, RuleConfig::Uniform1], 1);
    db.tick(1, 3);
    let r = pass(&db, &s);
    let a = r.admitted();
    assert_eq!(a.len(), 2);
    assert_ne!(a[0].chain_key, a[1].chain_key);
    assert_eq!(a[0].capture_digest, a[1].capture_digest);
    assert_eq!(a[0].source_id, a[1].source_id);
    let n: i64 = db.scalar(
        "SELECT count(*) FROM math_job_inputs WHERE env=$1 AND digest=$2",
        &[&ENV, &a[0].capture_digest],
    );
    assert_eq!(n, 1);
    assert_ne!(
        db.manifest(a[0].job_id)["rule"],
        db.manifest(a[1].job_id)["rule"]
    );
}

#[test]
fn capture_newer_than_due_tick_admits_the_captured_tick() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    db.tick(1, 2);
    let due = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    assert_eq!(due[0].view.math_tick, Some(2));
    // Python writes between the due query and the capture.
    db.tick(1, 4);
    let acted = admission::act(&mut db.login(), &mut db.pool(), &s, &due[0]).unwrap();
    let Outcome::Admitted(a) = acted.outcome else {
        panic!("{acted:?}")
    };
    assert_eq!(
        (a.math_tick, a.skipped_updates, a.previous_job_id),
        (4, 2, Some(first.job_id))
    );
}

#[test]
fn replica_capture_no_newer_than_last_is_refused() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 3);
    the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    db.tick(1, 4);
    let due = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    // The capture reads a row no newer than the chain's newest job (a
    // replica behind the due query's view).
    db.tick(1, 3);
    let acted = admission::act(&mut db.login(), &mut db.pool(), &s, &due[0]).unwrap();
    assert!(matches!(acted.outcome, Outcome::Skipped(_)), "{acted:?}");
    assert_eq!(db.jobs(), 1);
    let refused: i64 = db.scalar(
        "SELECT count(*) FROM math_job_chains WHERE refused_order_key IS NOT NULL",
        &[],
    );
    assert_eq!(refused, 0);
}

#[test]
fn refused_capture_is_stored_and_never_read_twice() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    // The stored map is in the legacy array shape, which the plan crate refuses.
    let mut bad = document(1);
    bad["comment-priorities"] = json!([1.5, 0.25, 2.0]);
    db.math(1, LABEL, 1, 101, &bad);
    let r = pass(&db, &s);
    let refused = r.refused();
    assert_eq!(refused.len(), 1, "{r:?}");
    assert_eq!(refused[0].reason, "capture_refused: array_priorities");
    // With no chain, the refusal is a new chain stopped from the start.
    let c = db.chain(refused[0].root_job_id);
    assert_eq!(c.state, ChainState::Stopped);
    let (tick, reason): (Option<i64>, Option<String>) = {
        let row = db.su.query_one("SELECT refused_order_key, refused_reason FROM math_job_chains WHERE env=$1 AND root_job_id=$2", &[&ENV, &refused[0].root_job_id]).unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(
        (tick, reason.as_deref()),
        (Some(1), Some("capture_refused: array_priorities"))
    );
    // Its job is never started, and the sweep cancels it.
    let mut w = db.worker(ok_step());
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    w.reap().unwrap();
    // Read again: nothing, by the stored refusal.
    for _ in 0..3 {
        assert!(pass(&db, &s).acted.is_empty());
    }
    let chains: i64 = db.scalar("SELECT count(*) FROM math_job_chains", &[]);
    assert_eq!(chains, 1);
    // A good update starts the chain; a bad one after it is stored on the
    // active chain's record; the next good one continues past it.
    db.tick(1, 2);
    let root = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    let mut bad3 = document(3);
    bad3["comment-priorities"] = json!([1.0]);
    db.math(1, LABEL, 3, 103, &bad3);
    let r = pass(&db, &s);
    assert_eq!(r.refused().len(), 1, "{r:?}");
    assert_eq!(r.refused()[0].root_job_id, root.root_job_id);
    assert_eq!(db.chain(root.root_job_id).state, ChainState::Active);
    assert!(pass(&db, &s).acted.is_empty());
    db.tick(1, 4);
    let next = the_one_admitted(&pass(&db, &s));
    assert_eq!(
        (next.previous_job_id, next.skipped_updates),
        (Some(root.job_id), 1)
    );
}

#[test]
fn capture_over_the_size_limit_is_a_refused_capture() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut s = one();
    s.max_capture_bytes = 64;
    db.tick(1, 1);
    let r = pass(&db, &s);
    let refused = r.refused();
    assert_eq!(refused.len(), 1, "{r:?}");
    assert!(
        refused[0].reason.starts_with("capture_too_large"),
        "{}",
        refused[0].reason
    );
    assert_eq!(refused[0].math_tick, 1);
    assert!(pass(&db, &s).acted.is_empty());
    // A larger limit is picked up at the next update.
    s.max_capture_bytes = 4 * 1024 * 1024;
    assert!(pass(&db, &s).acted.is_empty());
    db.tick(1, 2);
    assert_eq!(the_one_admitted(&pass(&db, &s)).math_tick, 2);
}

#[test]
fn capture_casts_every_value_to_json_and_names_every_column() {
    let _timer = timing::start();
    // The same update on a jsonb column and on a json column of a table
    // whose columns are in another order gives the same capture.
    let mut a = Db::new();
    a.tick(1, 3);
    let on_jsonb = the_one_admitted(&pass(&a, &one()));
    let mut b = Db::new();
    b.su.batch_execute(
        "ALTER TABLE math_main RENAME TO math_main_before;
             CREATE TABLE math_main(modified bigint, data json NOT NULL, math_tick bigint NOT NULL,
               caching_tick bigint, last_vote_timestamp bigint NOT NULL, math_env text NOT NULL,
               zid integer NOT NULL, PRIMARY KEY (zid, math_env));
             GRANT SELECT ON math_main TO polis_math_worker;",
    )
    .unwrap();
    b.tick(1, 3);
    let on_json = the_one_admitted(&pass(&b, &one()));
    assert_eq!(on_json.capture_digest, on_jsonb.capture_digest);
    assert_eq!(on_json.source_id, on_jsonb.source_id);
}

#[test]
fn two_admitters_of_one_update_leave_one_queued_job_and_no_orphan() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let barrier = Arc::new(Barrier::new(2));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let (url, barrier, s) = (url_for(&db.name, LOGIN), barrier.clone(), s.clone());
            std::thread::spawn(move || {
                let mut c = Client::connect(&url, NoTls).unwrap();
                let (due_url, capture_url) = (url.clone(), url.clone());
                let mut pool = ReadPool::new(
                    move || Ok(Client::connect(&due_url, NoTls)?),
                    move || Ok(Client::connect(&capture_url, NoTls)?),
                );
                let due = due::due(pool.session(Session::Due).unwrap(), &s).unwrap();
                barrier.wait();
                admission::act(&mut c, &mut pool, &s, &due[0]).unwrap()
            })
        })
        .collect();
    let outcomes: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().unwrap().outcome)
        .collect();
    let jobs: BTreeSet<Uuid> = outcomes
        .iter()
        .filter_map(|o| match o {
            Outcome::Admitted(a) => Some(a.job_id),
            _ => None,
        })
        .collect();
    assert_eq!(jobs.len(), 1, "{outcomes:?}");
    assert_eq!(db.jobs(), 1);
    let admissions: i64 = db.scalar("SELECT count(*) FROM math_job_admissions", &[]);
    assert_eq!(admissions, 1);
    // Every stored input is named by the one job's manifest or is its capture.
    let inputs: i64 = db.scalar("SELECT count(*) FROM math_job_inputs", &[]);
    assert_eq!(inputs, 3, "capture, manifest, admission frame");
}

#[test]
fn an_admission_never_lands_in_a_superseded_chain() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    db.tick(1, 2);
    let due = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    assert!(matches!(due[0].start, Some(Start::After(_))));
    // Another worker supersedes the chain between the due query and the admission.
    let end = End::Supersede {
        root_job_id: first.root_job_id,
        tail_job_id: first.job_id,
        reason: "superseded by another worker".into(),
    };
    assert!(admission::end_chain(&mut db.login(), ENV, &end).unwrap());
    let acted = admission::act(&mut db.login(), &mut db.pool(), &s, &due[0]).unwrap();
    assert!(matches!(acted.outcome, Outcome::Skipped(_)), "{acted:?}");
    let in_old: i64 = db.scalar(
        "SELECT count(*) FROM math_job_admissions WHERE root_job_id=$1",
        &[&first.root_job_id],
    );
    assert_eq!(in_old, 1);
}

#[test]
fn second_successor_of_a_job_is_refused() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = one();
    db.tick(1, 1);
    let first = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    db.tick(1, 2);
    let due_two = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    let a = admission::act(&mut db.login(), &mut db.pool(), &s, &due_two[0]).unwrap();
    assert!(matches!(a.outcome, Outcome::Admitted(_)));
    // The same view, acted on again after Python moved: a second job after
    // the same previous job is refused by the chain link's key.
    db.tick(1, 3);
    let b = admission::act(&mut db.login(), &mut db.pool(), &s, &due_two[0]).unwrap();
    assert!(matches!(b.outcome, Outcome::Skipped(_)), "{b:?}");
    let successors: i64 = db.scalar(
        "SELECT count(*) FROM math_job_admissions WHERE previous_job_id=$1",
        &[&first.job_id],
    );
    assert_eq!(successors, 1);
}

#[test]
fn due_gives_the_same_answer_after_a_worker_restart() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(
        &[1, 2],
        &[RuleConfig::StoredWeights1, RuleConfig::Uniform1],
        2,
    );
    db.tick(1, 1);
    db.tick(2, 4);
    let before = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    // A different worker, fresh connections: the same answer.
    let after = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    assert_eq!(before, after);
    assert_eq!(before.len(), 4);
    pass(&db, &s);
    finish_all(&db, ok_step());
    db.tick(1, 2);
    db.tick(2, 6);
    let one_pool = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    let other_pool = due::due(db.pool().session(Session::Due).unwrap(), &s).unwrap();
    assert_eq!(one_pool, other_pool);
    // Conversation 1 moved one update (k is 2): only conversation 2's chains.
    assert_eq!(
        one_pool.iter().map(|d| d.view.zid).collect::<Vec<_>>(),
        vec![2, 2]
    );
}

#[test]
fn the_read_pool_reads_as_the_math_worker_and_writes_nothing() {
    let _timer = timing::start();
    let db = Db::new();
    let mut pool = db.pool();
    let c = pool.session(Session::Capture).unwrap();
    let user: String = c
        .query_one("SELECT current_user::text", &[])
        .unwrap()
        .get(0);
    assert_eq!(user, "polis_math_worker");
    let err = c
        .batch_execute(
            "INSERT INTO math_job_inputs(env,zid,digest,body) VALUES('x',1,repeat('0',64),'')",
        )
        .unwrap_err();
    assert_eq!(
        err.code(),
        Some(&postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION),
        "{err:?}"
    );
    // A session the server ended is opened again.
    let pid: i32 = pool
        .session(Session::Due)
        .unwrap()
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut su = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    su.execute("SELECT pg_terminate_backend($1)", &[&pid])
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let again: i32 = pool
        .session(Session::Due)
        .unwrap()
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    assert_ne!(again, pid);
}

#[test]
fn capture_stores_no_participant_id() {
    let _timer = timing::start();
    // The document carries participant ids (`in-conv`, the base clusters'
    // members, `user-vote-counts`); nothing a routing admission stores does.
    let mut db = Db::new();
    let s = settings(&[1], &[RuleConfig::StoredWeights1, RuleConfig::Uniform1], 1);
    db.tick(1, 1);
    assert_eq!(pass(&db, &s).admitted().len(), 2);
    // A refused update with no chain is stored too (a stopped root's manifest).
    let mut bad = document(1);
    bad["comment-priorities"] = json!([1.0]);
    db.math(2, LABEL, 1, 101, &bad);
    let s2 = settings(&[2], &[RuleConfig::StoredWeights1], 1);
    assert_eq!(pass(&db, &s2).refused().len(), 1);
    let rows = db
        .su
        .query("SELECT body FROM math_job_inputs WHERE env=$1", &[&ENV])
        .unwrap();
    assert!(rows.len() >= 4, "{}", rows.len());
    let mut captures = 0;
    for row in rows {
        let body: Vec<u8> = row.get(0);
        let text = String::from_utf8_lossy(&body).into_owned();
        for key in [
            "in-conv",
            "user-vote-counts",
            "votes-base",
            "repness",
            "consensus",
            "mod-out",
            "comps",
        ] {
            assert!(!text.contains(&format!("\"{key}\"")), "{key} in {text}");
        }
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            continue;
        };
        if v["schema"] == json!("polis-math.routing-capture/1") {
            captures += 1;
            // The members are counted, never named: three participants.
            assert_eq!(
                v["projection"]["base-clusters"],
                json!({"id": [0], "members": [[0, 0, 0]]})
            );
            assert_eq!(
                v["projection"]["pca"],
                json!({"comment-extremity": [0.5, 0.0, 1.25]})
            );
            let mut keys: Vec<&str> = v["projection"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            let mut want = polis_math_routing::capture::ROUTING_KEYS.to_vec();
            want.sort_unstable();
            assert_eq!(keys, want);
        }
    }
    // One capture, shared by the two chains of conversation 1.
    assert_eq!(captures, 1);
}

#[test]
fn repeated_refusals_after_an_ended_chain_add_no_chain_and_no_queue_job() {
    let _timer = timing::start();
    let mut db = Db::new();
    let mut s = one();
    s.max_capture_bytes = 64;
    let chains = |db: &mut Db| -> i64 { db.scalar("SELECT count(*) FROM math_job_chains", &[]) };
    let refused_key = |db: &mut Db, root: Uuid| -> Option<i64> {
        db.scalar(
            "SELECT refused_order_key FROM math_job_chains WHERE env=$1 AND root_job_id=$2",
            &[&ENV, &root],
        )
    };
    // With no chain, the first refusal is a stopped root.
    db.tick(1, 1);
    let r = pass(&db, &s);
    assert_eq!(r.refused().len(), 1, "{r:?}");
    let root = r.refused()[0].root_job_id;
    assert_eq!((chains(&mut db), db.jobs()), (1, 1));
    // Every later refusal is recorded on that chain's own record.
    for tick in 2..=4 {
        db.tick(1, tick);
        let r = pass(&db, &s);
        let refused = r.refused();
        assert_eq!(refused.len(), 1, "{r:?}");
        assert_eq!((refused[0].root_job_id, refused[0].math_tick), (root, tick));
        assert_eq!((chains(&mut db), db.jobs()), (1, 1));
        assert_eq!(refused_key(&mut db, root), Some(tick));
        assert!(pass(&db, &s).acted.is_empty());
    }
    assert_eq!(db.chain(root).state, ChainState::Stopped);
    // After a chain whose job was lost, the same.
    s.max_capture_bytes = 4 * 1024 * 1024;
    db.tick(1, 5);
    let second = the_one_admitted(&pass(&db, &s));
    assert_ne!(second.root_job_id, root);
    finish_all(
        &db,
        Fixed {
            fail: Some(StepFailure::retry("routing_reads_failed")),
            code: CODE,
        },
    );
    assert_eq!(db.chain(second.root_job_id).state, ChainState::Stopped);
    s.max_capture_bytes = 64;
    for tick in 6..=7 {
        db.tick(1, tick);
        let r = pass(&db, &s);
        let refused = r.refused();
        assert_eq!(refused.len(), 1, "{r:?}");
        assert_eq!(refused[0].root_job_id, second.root_job_id);
        assert_eq!(refused_key(&mut db, second.root_job_id), Some(tick));
    }
    assert_eq!((chains(&mut db), db.jobs()), (2, 2));
    // A good update after them starts a new chain.
    s.max_capture_bytes = 4 * 1024 * 1024;
    db.tick(1, 8);
    let third = the_one_admitted(&pass(&db, &s));
    assert_eq!((third.math_tick, third.previous_job_id), (8, None));
}

#[test]
fn a_completed_chain_is_not_due_again_on_the_same_tick() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings(
        &[1, 2],
        &[RuleConfig::StoredWeights1, RuleConfig::Uniform1],
        1,
    );
    db.tick(1, 3);
    db.tick(2, 8);
    assert_eq!(pass(&db, &s).admitted().len(), 4);
    // The run reports the build's code identity, the constant the admission
    // recorded and the due rule compares with.
    assert_eq!(finish_all(&db, ok_step()), 4);
    let recorded: Vec<String> = db
        .su
        .query(
            "SELECT DISTINCT code_digest FROM math_job_results WHERE env=$1",
            &[&ENV],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(recorded, vec![CODE.to_owned()]);
    assert!(
        CODE.len() == 64
            && CODE
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    // However often it is asked on the same updates: nothing.
    for _ in 0..3 {
        assert!(pass(&db, &s).acted.is_empty());
    }
    assert_eq!(db.jobs(), 4);
}

#[test]
fn a_capture_that_times_out_is_refused_for_that_update_and_not_tried_again_until_the_next() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.slow_documents();
    let s = settings(&[1, 2], &[RuleConfig::StoredWeights1], 1);
    // Conversation 2 has a chain; conversation 1 has none.
    db.tick(2, 1);
    let two = the_one_admitted(&pass(&db, &s));
    finish_all(&db, ok_step());
    db.slow_tick(1, 5, 30.0);
    db.slow_tick(2, 2, 30.0);
    // One a pass: the pass ends at a document that ran out of its time.
    let passes = [pass(&db, &s), pass(&db, &s)];
    for r in &passes {
        assert_eq!(r.refused().len(), 1, "{r:?}");
        assert_eq!(r.database.as_deref(), Some("SQLSTATE 57014"), "{r:?}");
    }
    let refused: Vec<_> = passes.iter().flat_map(PassReport::refused).collect();
    for (zid, tick) in [(1, 5), (2, 2)] {
        let x = refused.iter().find(|x| x.zid == zid).unwrap();
        assert_eq!(
            (x.math_tick, x.source_id.as_str(), x.reason.as_str()),
            (
                tick,
                format!("tick:{tick};unread:57014").as_str(),
                "capture_unreadable: SQLSTATE 57014"
            )
        );
        let stored: Option<i64> = db.scalar(
            "SELECT refused_order_key FROM math_job_chains WHERE env=$1 AND root_job_id=$2",
            &[&ENV, &x.root_job_id],
        );
        assert_eq!(stored, Some(tick));
    }
    let one = refused.iter().find(|x| x.zid == 1).unwrap().root_job_id;
    assert_eq!(db.chain(one).state, ChainState::Stopped);
    assert_eq!(db.chain(two.root_job_id).state, ChainState::Active);
    for _ in 0..5 {
        assert!(pass(&db, &s).acted.is_empty(), "not tried again");
    }
    // The next updates are tried.
    db.tick(1, 6);
    db.tick(2, 3);
    let r = pass(&db, &s);
    let admitted = r.admitted();
    assert_eq!(admitted.len(), 2, "{r:?}");
    let next = admitted.iter().find(|a| a.zid == 2).unwrap();
    assert_eq!(
        (next.previous_job_id, next.skipped_updates),
        (Some(two.job_id), 1)
    );
}

#[test]
fn a_lost_connection_is_not_a_refusal() {
    let _timer = timing::start();
    let mut db = Db::new();
    db.slow_documents();
    let s = one();
    db.slow_tick(1, 1, 1.5);
    let url = url_for(&db.name, "postgres");
    let killer = std::thread::spawn(move || {
        let mut su = Client::connect(&url, NoTls).unwrap();
        for _ in 0..200 {
            let n = su
                .execute(
                    "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                     WHERE datname=current_database() AND usename=$1 AND wait_event='PgSleep'",
                    &[&LOGIN],
                )
                .unwrap();
            if n > 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("no session was reading a document");
    });
    let r = admission::pass(&mut db.login(), &mut db.pool(), &s).unwrap();
    killer.join().unwrap();
    // The driver can observe EOF before the query consumes the shutdown response.
    assert!(
        matches!(
            r.database.as_deref(),
            Some("SQLSTATE 57P01" | "connection closed")
        ),
        "{r:?}"
    );
    assert!(r.acted.is_empty() && r.failed.is_empty(), "{r:?}");
    let chains: i64 = db.scalar("SELECT count(*) FROM math_job_chains", &[]);
    assert_eq!(chains, 0);
    // The same update is admitted at the next pass.
    assert_eq!(the_one_admitted(&pass(&db, &s)).math_tick, 1);
}

/// A step whose reads take `seconds` in the database; it writes down when each
/// began.
struct SlowRead {
    seconds: f64,
    began: Arc<Mutex<Vec<Instant>>>,
}

impl Step for SlowRead {
    fn kind(&self) -> MathKind {
        MathKind::RoutingWeights
    }
    fn read(&self, db: &mut Client, _job: &JobContext) -> Result<math::Read, StepFailure> {
        self.began.lock().unwrap().push(Instant::now());
        db.execute("SELECT pg_sleep($1)", &[&self.seconds]).unwrap();
        Ok(math::Read::nothing())
    }
    fn run(&self, job: &JobContext, read: math::Read) -> Result<Output, StepFailure> {
        ok_step().run(job, read)
    }
}

#[test]
fn the_loop_waits_after_each_admission_of_the_scores_program() {
    let _timer = timing::start();
    // Six conversations due at once, each with a document that takes 100 ms to
    // fetch: the program's first pass over its list.
    const LISTED: i32 = 6;
    const FETCH: f64 = 0.1;
    let mut db = Db::new();
    db.slow_documents();
    let s = db.conversations(LISTED, FETCH);
    let su = Mutex::new(Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap());
    db.drive(&s, ok_step(), move || {
        let roots = "SELECT count(*) FROM math_job_chains";
        let n: i64 = su.lock().unwrap().query_one(roots, &[]).unwrap().get(0);
        n >= i64::from(LISTED)
    });
    let at: Vec<f64> = db
        .su
        .query(
            "SELECT extract(epoch FROM created_at)::float8 FROM math_job_chains ORDER BY created_at",
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(at.len() as i32, LISTED);
    for two in at.windows(2) {
        let gap = two[1] - two[0];
        assert!(gap >= 4.0 * FETCH * 0.98, "{gap:.3} s: {at:?}");
    }
}

#[test]
fn the_loop_waits_after_each_job_of_the_scores_program() {
    let _timer = timing::start();
    // Three jobs are ready at once, each with reads of 200 ms; nothing more is
    // due.
    const READ: f64 = 0.2;
    let mut db = Db::new();
    let s = db.conversations(3, 0.0);
    assert_eq!(pass(&db, &s).admitted().len(), 3);
    let began: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let step = SlowRead {
        seconds: READ,
        began: began.clone(),
    };
    let seen = began.clone();
    db.drive(&s, step, move || seen.lock().unwrap().len() >= 3);
    let began = began.lock().unwrap();
    assert_eq!(began.len(), 3);
    for two in began.windows(2) {
        let gap = (two[1] - two[0]).as_secs_f64();
        assert!(gap >= 4.0 * READ * 0.98, "{gap:.3} s: {began:?}");
    }
}

#[test]
fn a_scores_pass_waits_after_a_failure_and_is_bounded_in_database_time() {
    let _timer = timing::start();
    let waits: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let recorded = || {
        let seen = waits.clone();
        Pace::new(
            3,
            Box::new(move |wait| {
                seen.lock().unwrap().push(wait);
                true
            }),
        )
    };
    let mut db = Db::new();
    db.slow_documents();
    let s = db.conversations(8, 0.3);
    let (mut c, mut pool) = (db.login(), db.pool());
    // A pass begins no admission once it has used its time.
    let mut pace = recorded().with_bounds(Duration::from_secs(1), FIRST_ASIDE);
    let r = admission::pass_paced(&mut c, &mut pool, &s, &mut pace).unwrap();
    assert!((1..=4).contains(&r.admitted().len()), "{r:?}");
    assert!(r.database.is_none() && r.failed.is_empty(), "{r:?}");
    let left = 8 - r.admitted().len();
    // An admission that fails is waited after and set aside: the next pass
    // gets past it. (The worker may not write a chain for a moment.)
    db.su
        .batch_execute("REVOKE INSERT ON math_job_chains FROM polis_math_worker")
        .unwrap();
    waits.lock().unwrap().clear();
    let mut pace = recorded();
    let r = admission::pass_paced(&mut c, &mut pool, &s, &mut pace).unwrap();
    assert_eq!((r.failed.len(), r.acted.len()), (left, 0), "{r:?}");
    assert_eq!(waits.lock().unwrap().len(), 1 + left);
    assert_eq!(pace.failing().len(), left);
    waits.lock().unwrap().clear();
    let r = admission::pass_paced(&mut c, &mut pool, &s, &mut pace).unwrap();
    assert!(r.failed.is_empty() && r.acted.is_empty(), "{r:?}");
    assert_eq!(waits.lock().unwrap().len(), 1);
    // The due query that fails is waited after too. (A migration's lock.)
    let mut other = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let mut held = other.transaction().unwrap();
    held.batch_execute("LOCK TABLE math_job_chains IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    waits.lock().unwrap().clear();
    admission::pass_paced(&mut c, &mut pool, &s, &mut pace).unwrap_err();
    let waited = waits.lock().unwrap().clone();
    assert!(
        waited.len() == 1 && waited[0] >= Duration::from_secs(3),
        "{waited:?}"
    );
}

/// The statement as it was before it read the document once, kept here only to
/// hold the one that replaced it to it.
const FIRST_CAPTURE_SQL: &str = "\
SELECT m.math_tick, m.last_vote_timestamp, m.modified, \
       octet_length(p.doc)::bigint AS doc_bytes, \
       CASE WHEN m.math_tick >= 0 AND octet_length(p.doc) <= $3::integer \
            THEN p.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT (m.data -> 'base-clusters')::json AS v) b \
CROSS JOIN LATERAL (SELECT json_build_object( \
    'group-votes', (m.data -> 'group-votes')::json, \
    'pca', json_build_object( \
        'comment-extremity', (m.data -> 'pca' -> 'comment-extremity')::json), \
    'tids', (m.data -> 'tids')::json, \
    'meta-tids', (m.data -> 'meta-tids')::json, \
    'comment-priorities', (m.data -> 'comment-priorities')::json, \
    'group-clusters', (m.data -> 'group-clusters')::json, \
    'base-clusters', CASE WHEN json_typeof(b.v) = 'object' THEN json_build_object( \
        'id', b.v -> 'id', \
        'members', CASE WHEN json_typeof(b.v -> 'members') = 'array' THEN ( \
            SELECT coalesce(json_agg(CASE WHEN json_typeof(e.v) = 'array' \
                THEN array_to_json(array_fill(0, ARRAY[json_array_length(e.v)])) \
                ELSE e.v END ORDER BY e.o), '[]'::json) \
            FROM json_array_elements(b.v -> 'members') WITH ORDINALITY AS e(v, o)) \
          ELSE b.v -> 'members' END) \
      ELSE b.v END \
  )::text AS doc) p \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

#[test]
fn the_old_and_new_statement_give_the_same_capture() {
    let _timer = timing::start();
    let repository = root().join("..");
    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    let row: Value = serde_json::from_str(&read(
        repository.join("delphi/tests/poller/fixtures/math-main-priorities.json"),
    ))
    .unwrap();
    let mut documents = vec![row["math_main"].to_string(), document(3).to_string()];
    for folder in std::fs::read_dir(repository.join("delphi/real_data")).unwrap() {
        let folder = folder.unwrap().path();
        for path in folder
            .is_dir()
            .then(|| std::fs::read_dir(folder).unwrap())
            .into_iter()
            .flatten()
        {
            let path = path.unwrap().path();
            if path.to_string_lossy().ends_with("_math_blob.json") {
                documents.push(read(path));
            }
        }
    }
    assert_eq!(documents.len(), 4, "both public documents are read");
    let numbers = "0, -0.0, 1e+16, 1.50, -1.5e-05, 4.9e-324, 18446744073709551615";
    for base in [
        r#"{"id": [0, 1], "members": [[1, 2], [3]], "x": [1.5]}"#,
        r#"{"id": [0, 1], "members": [[1, 2], null, 7, "a", []]}"#,
        r#"{"members": {"a": 1}}"#,
        "{}",
        "[[1, 2]]",
        "null",
        "\"text\"",
        "5",
    ] {
        documents.push(format!(
            r#"{{"base-clusters": {base}, "tids": [1], "pca": {{"comment-extremity": [{numbers}]}},
                "comment-priorities": {{"1": 1e+16}}, "group-votes": {{"0": {{"votes": {{}}}}}}, "votes-base": [{numbers}]}}"#
        ));
    }
    documents.push("{}".into());
    documents.push(r#"{"pca": [1], "tids": [1], "tids": [2]}"#.into());
    let mut db = Db::new();
    for column in ["jsonb", "json"] {
        db.su.batch_execute("TRUNCATE math_main").unwrap();
        db.su
            .batch_execute(&format!(
                "ALTER TABLE math_main ALTER COLUMN data TYPE {column} USING data::{column}"
            ))
            .unwrap();
        for data in &documents {
            db.su.batch_execute("TRUNCATE math_main").unwrap();
            db.su
                .execute(
                    &format!(
                        "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                         VALUES(1,$1,$2::text::{column},1000,4,7,99)"
                    ),
                    &[&LABEL, data],
                )
                .unwrap();
            let mut read = |sql: &str| {
                let limit = 4 * 1024 * 1024;
                let row = db.su.query_one(sql, &[&1, &LABEL, &limit]).unwrap();
                let doc: String = row.get("doc");
                let capture = RoutingCapture::from_row(1, LABEL, 4, 1000, Some(99), &doc).unwrap();
                (capture.canonical_bytes(), row.get::<_, i64>("doc_bytes"))
            };
            let (before, now) = (read(FIRST_CAPTURE_SQL), read(ROUTING_CAPTURE_SQL));
            assert_eq!(now, before, "{column}: {}", &data[..data.len().min(300)]);
        }
    }
}

mod paired {
    use super::*;
    use polis_math_routing::{
        capture, decode,
        embeddings::{Absence, EmbeddingInput},
        settings::{self, ScoreSettings},
    };
    use polis_pca_kmeans::votes::{StorageConvention, VoteChoice};
    use polis_routing_plan::DivisiveGicParams;

    #[test]
    fn worker_reads_only_the_eight_columns_and_down_removes_them() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let mut pool = db.pool();
        let worker = pool.session(Session::Capture).unwrap();
        let allowed = [
            "SELECT zid,tid,active,mod,velocity,is_meta FROM public.comments LIMIT 0",
            "SELECT zid,strict_moderation FROM public.conversations LIMIT 0",
        ];
        for sql in allowed {
            worker.query(sql, &[]).unwrap();
        }
        let role=worker.query_one("SELECT current_user::text, count(*) FROM pg_attribute
            WHERE attrelid IN ('public.comments'::regclass,'public.conversations'::regclass)
            AND attnum>0 AND NOT attisdropped AND has_column_privilege(current_user,attrelid,attnum,'SELECT')",&[]).unwrap();
        assert_eq!(role.get::<_, String>(0), "polis_math_worker");
        assert_eq!(role.get::<_, i64>(1), 8);
        let denied = |worker: &mut Client, sql: &str| {
            let e = worker.query(sql, &[]).unwrap_err();
            assert_eq!(
                e.code(),
                Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
            );
        };
        denied(worker, "SELECT txt FROM public.comments LIMIT 0");
        denied(worker, "SELECT topic FROM public.conversations LIMIT 0");
        db.su.batch_execute(include_str!("../../../server/postgres/migrations/down/000062_remove_math_routing_read_grants.sql")).unwrap();
        for sql in allowed {
            denied(worker, sql);
        }
    }

    fn settings_for(params: &DivisiveGicParams, limit: i32) -> ScoreSettings {
        ScoreSettings::from_env(ENV, |key| match key {
            settings::ENV_CONVERSATIONS => Some("1".into()),
            settings::ENV_MATH_ENV => Some(LABEL.into()),
            settings::ENV_RULES => Some(params.to_plain()),
            settings::ENV_SHADOW => Some("shadow-test".into()),
            settings::ENV_MAX_CAPTURE_BYTES => Some(limit.to_string()),
            _ => None,
        })
        .unwrap()
    }

    fn run_pass(db: &Db, s: &ScoreSettings) -> PassReport {
        let report = admission::score_pass(&mut db.login(), &mut db.pool(), s).unwrap();
        assert!(
            report.failed.is_empty() && report.database.is_none(),
            "{report:?}"
        );
        report
    }

    fn grouped(db: &mut Db) -> Value {
        db.su.batch_execute("INSERT INTO participants(zid,uid) SELECT 1,max(uid) FROM users;
            INSERT INTO comments(zid,pid,uid,txt,mod,velocity,active,is_meta)
            SELECT 1,0,(SELECT max(uid) FROM users),'fixture '||i,1,1,true,i=2 FROM generate_series(0,2) i;").unwrap();
        db.su
            .execute(
                "INSERT INTO votes(zid,pid,tid,vote,created,high_priority)
            VALUES (1,81000001,0,$1,100,true),(1,81000002,0,$1,100,false)",
                &[&(StorageConvention::CURRENT.encode(VoteChoice::Agree) as i16)],
            )
            .unwrap();
        json!({
            "base-clusters":{"id":[10,11],"members":[[81000001],[81000002]]},
            "group-clusters":[{"id":7,"members":[10]},{"id":8,"members":[11]}],
            "group-votes":{
                "7":{"n-members":1,"votes":{"0":{"A":1,"D":0,"S":1}}},
                "8":{"n-members":1,"votes":{"0":{"A":1,"D":0,"S":1}}}
            },
            "tids":[2,0],"pca":{"comps":[[0.25,-0.5],[0.5,0.75]]}
        })
    }

    fn stored_frames(
        db: &mut Db,
        a: &admission::Admitted,
        params: &DivisiveGicParams,
    ) -> decode::PairFrames {
        let bytes = store::input(&mut db.su, ENV, 1, &a.capture_digest)
            .unwrap()
            .unwrap();
        assert!(!std::str::from_utf8(&bytes).unwrap().contains("8100000"));
        let frames = decode::pair_frames(&bytes, params, &SourceLimits::default()).unwrap();
        assert_eq!(frames.groups.source().as_str(), a.capture_digest);
        assert_eq!(
            (frames.math_tick, frames.t),
            (a.math_tick, 1000 + a.math_tick)
        );
        assert_eq!(
            db.manifest(a.job_id)["capture"]["schema"],
            capture::PAIR_SCHEMA
        );
        frames
    }

    #[test]
    fn newest_update_reset_rule_change_and_restart_use_the_full_snapshot() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let s = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        assert!(run_pass(&db, &s).acted.is_empty());
        let data = grouped(&mut db);
        db.math(1, LABEL, 4, 30, &data);
        db.math(1, "other", 50, 30, &json!({}));
        let first = the_one_admitted(&run_pass(&db, &s));
        assert_eq!(first.math_tick, 4);
        assert_eq!(finish_all(&db, ok_step()), 1);
        db.su.batch_execute("UPDATE votes SET high_priority=false; UPDATE comments SET active=false WHERE tid=2").unwrap();
        assert!(run_pass(&db, &s).acted.is_empty());
        for tick in 5..=9 {
            db.math(1, LABEL, tick, 31, &data);
        }
        let next = the_one_admitted(&run_pass(&db, &s));
        assert_eq!((next.math_tick, next.skipped_updates), (9, 4));
        assert_eq!(finish_all(&db, ok_step()), 1);
        for _ in 0..2 {
            let frames = stored_frames(&mut db, &first, &params);
            assert!(matches!(
                frames.embedding,
                EmbeddingInput::Absent(Absence::NoSet)
            ));
            frames
                .with_inputs(None, |i| {
                    assert_eq!(i.marks.len(), 1);
                    assert_eq!(i.visible.len(), 3);
                    let fit = i.components.unwrap();
                    assert_eq!(fit.participants(), 2);
                    assert_eq!(fit.ids()[0].get(), 2);
                    assert_eq!(fit.rows()[0][0], 0.25);
                })
                .unwrap();
        }
        let frames = stored_frames(&mut db, &next, &params);
        assert!(matches!(
            frames.embedding,
            EmbeddingInput::Absent(Absence::NotNeeded)
        ));
        assert_eq!(frames.visible.len(), 2);
        db.math(
            1,
            LABEL,
            1,
            32,
            &json!({"tids":[],"pca":{"comps":[[0],[0]]}}),
        );
        let reset = the_one_admitted(&run_pass(&db, &s));
        assert_ne!(reset.root_job_id, first.root_job_id);
        stored_frames(&mut db, &reset, &params)
            .with_inputs(None, |i| {
                assert!(i.components.is_none());
                assert_eq!(i.pooled.unwrap().source(), i.groups.source());
            })
            .unwrap();
        let other = DivisiveGicParams::new(polis_routing_draw::DivisiveGicSettings {
            h: 9,
            ..params.settings()
        })
        .unwrap();
        let changed = the_one_admitted(&run_pass(
            &db,
            &settings_for(&other, capture::DEFAULT_MAX_CAPTURE_BYTES),
        ));
        assert_ne!(reset.capture_digest, changed.capture_digest);
        assert_ne!(reset.chain_key, changed.chain_key);
    }

    #[test]
    fn undecodable_history_keeps_group_scores_across_updates() {
        let _timer = crate::timing::start();
        use polis_math_routing::step::RoutingStep;
        use polis_routing_plan::CommentId;

        // Corrupt vote fixture only. No vote convention can encode NULL.
        fn corrupt_vote_fixture(db: &mut Db) {
            assert_eq!(
                db.su
                    .execute(
                        "INSERT INTO votes(zid,pid,tid,created) VALUES(1,81000003,1,100)",
                        &[]
                    )
                    .unwrap(),
                1
            );
        }

        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let settings = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        let data = grouped(&mut db);
        corrupt_vote_fixture(&mut db);
        for tick in [1, 2] {
            db.math(1, LABEL, tick, tick, &data);
            let report = run_pass(&db, &settings);
            assert_eq!(report.availability.0.get("undecodable"), Some(&1));
            let job = the_one_admitted(&report);
            let frames = stored_frames(&mut db, &job, &params);
            assert_eq!(frames.embedding, EmbeddingInput::Absent(Absence::NotNeeded));
            frames
                .with_inputs(None, |i| {
                    assert_eq!(i.groups.summed(CommentId::new(0)), [2, 0, 0]);
                    assert!(i.marks.is_empty() && i.pooled.is_none());
                    assert!(i.components.is_some());
                })
                .unwrap();
            assert_eq!(
                db.worker(RoutingStep::configured(&settings))
                    .pass()
                    .unwrap(),
                Pass::Ran {
                    job_id: job.job_id,
                    outcome: math::Outcome::Succeeded
                }
            );
            let result = store::result(&mut db.su, ENV, job.job_id).unwrap().unwrap();
            assert_eq!(result.facts["weights"], 3);
        }
    }

    #[test]
    fn conflicting_choice_keeps_counts_and_a_lost_read_sheds_vectors() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let s = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        let data = grouped(&mut db);
        db.math(1, LABEL, 1, 1, &data);
        the_one_admitted(&run_pass(&db, &s));
        finish_all(
            &db,
            Fixed {
                fail: Some(StepFailure::retry(capture::EMBEDDING_FAILURE)),
                code: CODE,
            },
        );
        db.math(1, LABEL, 2, 2, &data);
        let next = the_one_admitted(&run_pass(&db, &s));
        assert!(matches!(
            stored_frames(&mut db, &next, &params).embedding,
            EmbeddingInput::Absent(Absence::PreviousFailure)
        ));
        finish_all(&db, ok_step());
        db.su.execute("INSERT INTO votes(zid,pid,tid,vote,created,high_priority) VALUES (1,81000001,0,$1,100,true)",
            &[&(StorageConvention::CURRENT.encode(VoteChoice::Disagree) as i16)]).unwrap();
        db.math(1, LABEL, 3, 3, &data);
        let pass = run_pass(&db, &s);
        assert_eq!(pass.availability.0.get("conflicting_choices"), Some(&1));
        let a = the_one_admitted(&pass);
        stored_frames(&mut db, &a, &params)
            .with_inputs(None, |i| {
                assert_eq!(i.groups.group_count(), 2);
                assert!(i.marks.is_empty());
            })
            .unwrap();
    }

    #[test]
    fn failed_embedding_probe_and_unknown_receipt_omit_only_vectors() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let s = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        let data = grouped(&mut db);
        db.math(1, LABEL, 1, 1, &data);
        let mut holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        let mut lock = holder.transaction().unwrap();
        lock.batch_execute("LOCK TABLE public.delphi_graph_served IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        let a = the_one_admitted(&run_pass(&db, &s));
        lock.rollback().unwrap();
        let frames = stored_frames(&mut db, &a, &params);
        assert!(matches!(
            frames.embedding,
            EmbeddingInput::Absent(Absence::Unavailable)
        ));
        frames
            .with_inputs(None, |i| assert_eq!(i.marks.len(), 1))
            .unwrap();
        finish_all(&db, ok_step());
        // Simulate a newer receipt schema in this disposable database.
        db.su
            .batch_execute(
                r#"CREATE OR REPLACE FUNCTION public.pd_embedding_served(
            p_env text,p_zid integer,p_scope text,p_model text) RETURNS jsonb LANGUAGE sql STABLE
            AS $$SELECT '{"unknown":true}'::jsonb$$"#,
            )
            .unwrap();
        db.math(1, LABEL, 2, 2, &data);
        let a = the_one_admitted(&run_pass(&db, &s));
        let frames = stored_frames(&mut db, &a, &params);
        assert!(matches!(
            frames.embedding,
            EmbeddingInput::Absent(Absence::InvalidReceipt)
        ));
        frames
            .with_inputs(None, |i| assert_eq!(i.marks.len(), 1))
            .unwrap();
    }

    // Use the shared graph admission and a claimed embedding node. The test
    // supplies the served pointer directly to isolate the pinned batch.
    fn closed_batch(db: &mut Db, ids: Vec<i32>) {
        use polis_math_routing::embeddings::GRANITE;
        use polis_queue_adapter::{
            job_graph_contract::{Capability, Image, Step},
            jobs::admission::admit,
            math::sha256_hex,
            shadow::graph,
        };
        let env = "shadow-test";
        let scope = graph::scope(1);
        let data = json!({"texts":["one","two","three"]});
        let hash: String = db.scalar("SELECT public.pd_graph_hash($1)", &[&data]);
        let adapter_sha256 = "b".repeat(64);
        let image = Image {
            code: "a".repeat(40),
            runtime: "test".into(),
            implementations: vec![Capability {
                step: Step::Embeddings,
                model: GRANITE.into(),
                adapter_sha256: adapter_sha256.clone(),
            }],
        };
        let spec = json!({"schema":"polis-job-graph/1","nodes":[{
            "key":"embed","stage":"graph_embed","class":"delphi","inputs":[],"max_attempts":1,
            "declared":{"snapshot":{"data":data,"sha256":hash},"code":image.code,
            "model":GRANITE,"runtime":image.runtime,"seed":0,
            "config":{"adapter_sha256":adapter_sha256},"mode":"full",
            "memory_bytes":1048576,"work_units":100}
        }]});
        admit(&mut db.su, env, 1, &scope, "test", spec, &image, None).unwrap();
        let (owner, batch) = (Uuid::new_v4(), Uuid::new_v4());
        let claim: Value = db.scalar(
            "SELECT public.pd_graph_claim($1,1::smallint,$2,$3,900,'delphi','graph_embed')",
            &[&env, &owner, &batch],
        );
        assert_eq!(claim["outcome"], "owned");
        let job = Uuid::parse_str(claim["job_id"].as_str().unwrap()).unwrap();
        let epoch: i64 = claim["lease_epoch"].as_str().unwrap().parse().unwrap();
        let token: &[&(dyn postgres::types::ToSql + Sync)] = &[&env, &job, &owner, &batch, &epoch];
        db.su
            .query_one(
                "SELECT public.pd_embedding_put($1,$2,$3,$4,$5,$6,$7::int[],
            ARRAY[sha256('a'),sha256('b'),sha256('c')],array_fill(1::real,ARRAY[3,384]))",
                &[&env, &job, &owner, &batch, &epoch, &GRANITE, &ids],
            )
            .unwrap();
        db.su
            .query_one(
                "SELECT public.pd_embedding_close($1,$2,$3,$4,$5,$6)",
                &[&env, &job, &owner, &batch, &epoch, &GRANITE],
            )
            .unwrap();
        let results: Value = db.scalar("SELECT public.pd_result_seal($1,$2,$3,$4,$5)", token);
        let payload = json!({"results":results}).to_string();
        let line = json!({"schema":"polis-job-artifact-manifest/1","job_id":job.to_string(),
            "run_id":claim["run_id"],"attempt_id":batch.to_string(),"stage":"graph_embed",
            "input_sha256":claim["graph_input_sha"],"outcome":"succeeded",
            "output":{"role":"result","schema":"graph_embed/1","payload":payload,
                      "sha256":sha256_hex(payload.as_bytes())}})
        .to_string();
        db.su
            .execute(
                "INSERT INTO public.polis_queue_logs(env,attempt_id,seq,stream,line)
            VALUES($1,$2,0,'manifest',$3)",
                &[&env, &batch, &line],
            )
            .unwrap();
        db.su
            .query_one(
                "SELECT public.pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL,true)",
                token,
            )
            .unwrap();
        let done: Value = db.scalar(
            "SELECT public.pd_graph_finalize($1,$2,$3,$4,$5,'test',$6)",
            &[
                &env,
                &job,
                &owner,
                &batch,
                &epoch,
                &sha256_hex(line.as_bytes()),
            ],
        );
        assert_eq!(done["outcome"], "succeeded");
        assert_eq!(db.su.execute("INSERT INTO public.delphi_graph_served(env,zid,scope_key,generation,artifact_id)
            SELECT env,1,$3,1,artifact_id FROM public.delphi_artifacts WHERE env=$1 AND job_id=$2",
            &[&env,&job,&scope]).unwrap(),1);
    }

    #[test]
    fn cold_batch_survives_a_pointer_change_and_partial_coverage_keeps_own_marks() {
        let _timer = crate::timing::start();
        use polis_math_routing::step::RoutingStep;
        let params = DivisiveGicParams::new(polis_routing_draw::DivisiveGicSettings {
            k: 1,
            ..DivisiveGicParams::default().settings()
        })
        .unwrap();
        let settings = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        for (ids, complete) in [(vec![0, 1, 2], true), (vec![0, 2, 3], false)] {
            let mut db = Db::new();
            let mut data = grouped(&mut db);
            // An unmarked second vote lowers this group's usual rate. With
            // all vectors tied the unseen comment's nearest is comment 0.
            db.su
                .execute(
                    "INSERT INTO votes(zid,pid,tid,vote,created,high_priority)
                VALUES (1,81000001,2,$1,101,false)",
                    &[&(StorageConvention::CURRENT.encode(VoteChoice::Agree) as i16)],
                )
                .unwrap();
            data["group-votes"]["7"]["votes"]["2"] = json!({"A":1,"D":0,"S":1});
            closed_batch(&mut db, ids);
            db.math(1, LABEL, 4, 30, &data);
            let job = the_one_admitted(&run_pass(&db, &settings));
            let frames = stored_frames(&mut db, &job, &params);
            assert!(matches!(frames.embedding, EmbeddingInput::Pinned(_)));
            db.su
                .batch_execute("DELETE FROM public.delphi_graph_served")
                .unwrap();
            let step = RoutingStep::configured(&settings);
            let mut w = db.worker(RoutingStep::configured(&settings));
            let lease = w.claim().unwrap().unwrap();
            let ctx = store::job_context(w.db().unwrap(), &lease)
                .unwrap()
                .unwrap();
            let read = step.read(&mut db.login(), &ctx).unwrap();
            let cold = step.run(&ctx, read).unwrap();
            assert_eq!(w.run_claimed(&lease).unwrap(), math::Outcome::Succeeded);
            let row = store::result(&mut db.su, ENV, job.job_id).unwrap().unwrap();
            assert_eq!(row.output, cold.output);
            let pair =
                polis_routing_draw::StoredPair::read(&row.output, frames.groups.source(), &params)
                    .unwrap();
            let unseen = pair.scores()[1].1;
            if complete {
                assert!(unseen.early() > params.w() && unseen.later() > params.w());
            } else {
                assert_eq!((unseen.early(), unseen.later()), (params.w(), params.w()));
                // P = 3/4, X = 0, own M = 2/20. No nearby term on self either.
                let own = 0.375 * (1.0 + 0.15 * (1.0 - (-0.2_f64).exp())).sqrt();
                assert!((pair.scores()[0].1.early() - own).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn pruned_batch_fails_the_job_then_the_next_admission_records_absence() {
        let _timer = crate::timing::start();
        use polis_math_routing::step::RoutingStep;
        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let s = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        let data = grouped(&mut db);
        db.math(1, LABEL, 1, 1, &data);
        let first = the_one_admitted(&run_pass(&db, &s));
        assert!(matches!(
            db.worker(RoutingStep::configured(&s)).pass().unwrap(),
            Pass::Ran {
                outcome: math::Outcome::Succeeded,
                ..
            }
        ));
        closed_batch(&mut db, vec![0, 1, 2]);
        db.math(1, LABEL, 2, 2, &data);
        let lost = the_one_admitted(&run_pass(&db, &s));
        assert!(matches!(
            stored_frames(&mut db, &lost, &params).embedding,
            EmbeddingInput::Pinned(_)
        ));
        db.su
            .query_one(
                "SELECT public.pd_embedding_prune('shadow-test','conversation',1)",
                &[],
            )
            .unwrap();
        assert_eq!(
            db.worker(RoutingStep::configured(&s)).pass().unwrap(),
            Pass::Ran {
                job_id: lost.job_id,
                outcome: math::Outcome::Failed {
                    code: capture::EMBEDDING_FAILURE.into(),
                    state: "dead".into()
                }
            }
        );
        assert!(
            store::result(&mut db.su, ENV, lost.job_id)
                .unwrap()
                .is_none()
        );
        let latest = |db: &mut Db| {
            db.scalar::<Uuid>(
                "SELECT job_id FROM math_routing_latest WHERE env=$1",
                &[&ENV],
            )
        };
        assert_eq!(latest(&mut db), first.job_id);
        let again = the_one_admitted(&run_pass(&db, &s));
        assert!(again.after_a_lost_job);
        assert!(matches!(
            stored_frames(&mut db, &again, &params).embedding,
            EmbeddingInput::Absent(Absence::PreviousFailure)
        ));
        assert!(matches!(
            db.worker(RoutingStep::configured(&s)).pass().unwrap(),
            Pass::Ran {
                outcome: math::Outcome::Succeeded,
                ..
            }
        ));
        assert_eq!(latest(&mut db), again.job_id);
    }

    #[test]
    fn over_budget_update_is_refused_once_and_bad_components_are_optional() {
        let _timer = crate::timing::start();
        let mut db = Db::new();
        let params = DivisiveGicParams::default();
        let tiny = settings_for(&params, 1);
        let mut data = grouped(&mut db);
        db.math(1, LABEL, 1, 1, &data);
        assert_eq!(run_pass(&db, &tiny).refused().len(), 1);
        assert!(run_pass(&db, &tiny).acted.is_empty());
        let s = settings_for(&params, capture::DEFAULT_MAX_CAPTURE_BYTES);
        for (tick, rows) in [
            (2, json!([[1]])),
            (3, json!([[1, 2], [0, null]])),
            (4, json!([[1, 2]])),
        ] {
            data["pca"]["comps"] = rows;
            if tick == 4 {
                data["tids"] = json!([2, 2]);
            }
            db.math(1, LABEL, tick, tick, &data);
            let report = run_pass(&db, &s);
            assert_eq!(report.availability.0.get("components_invalid"), Some(&1));
            the_one_admitted(&report);
            finish_all(&db, ok_step());
        }
    }
}
