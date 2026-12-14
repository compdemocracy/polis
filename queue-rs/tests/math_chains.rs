//! The due query and admission of the three math chains (PCA, k-means,
//! representativeness) against a throwaway PostgreSQL 17 holding the
//! repository's whole release chain, applied by the migration runner. The
//! worker's login is one role granted both `polis_queue_executor` and
//! `polis_math_worker`, as migration 000051's own test grants it. Jobs are
//! run (or failed) by the math worker mode itself with stand-in steps, since
//! the steps are not built here. Run with `--features jobs-integration` and
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_queue_adapter::{
    jobs::{
        config::{self, Load},
        math::{
            self, Built, MathKind, Pass, Program, Step, StepFailure, Steps, Stop, Worker,
            admission::{self, Acted, Admitted, CAPTURE_NOT_STORED, Manifest, Outcome, PassReport},
            due::{self, End, MathSettings},
            pace::{FIRST_ASIDE, PASS_LIMIT, Pace},
            store::{self, ChainState, JobContext, Output},
        },
    },
    math::capture::Capture,
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const LOGIN: &str = "polis_math_chains_test";
const TEMPLATE: &str = "math_chains_release";
/// The default of `POLIS_JOBS_DATABASE_PACE`.
const PACE: u32 = 3;
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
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
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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
        let name = format!("c_{}", Uuid::new_v4().simple());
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

    /// The worker's own connection.
    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// The math worker mode, running the three kinds with stand-in steps.
    fn worker(&self, steps: Steps) -> math::Worker {
        let cfg = self.config(&[]);
        math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn config(&self, more: &[(&'static str, &str)]) -> config::Config {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            (
                "POLIS_JOBS_MATH_KINDS",
                "math_pca,math_kmeans,math_repness".to_owned(),
            ),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
        ]
        .into_iter()
        .chain(more.iter().map(|(k, v)| (*k, (*v).to_owned())))
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        }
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

    /// From here reading a conversation's tick takes the seconds
    /// `tick_seconds` names for it, as a database in trouble would. (The
    /// other labels' rows have the plan read only the conversations asked for,
    /// by the index, as it does over a whole site's table.)
    fn slow_ticks(&mut self) {
        self.su
            .batch_execute(
                "ALTER TABLE math_main RENAME TO math_main_rows;
                 CREATE TABLE tick_seconds (zid int PRIMARY KEY, seconds float8 NOT NULL);
                 CREATE FUNCTION slow_tick(z int, t bigint) RETURNS bigint
                   LANGUAGE plpgsql STABLE SECURITY DEFINER AS
                   'BEGIN PERFORM pg_sleep(s.seconds) FROM public.tick_seconds s WHERE s.zid = z;
                      RETURN t; END';
                 CREATE VIEW math_main AS SELECT zid, math_env, data, last_vote_timestamp,
                   slow_tick(zid, math_tick) AS math_tick, caching_tick, modified
                   FROM math_main_rows;
                 GRANT SELECT ON math_main TO polis_math_worker;
                 INSERT INTO math_main_rows(zid, math_env, data, last_vote_timestamp)
                   SELECT 1 + g % 2, 'other ' || g, '{}', 0 FROM generate_series(1, 5000) g;
                 ANALYZE math_main_rows;",
            )
            .unwrap();
        self.rows = "math_main_rows";
    }

    /// Conversations 1 to `n`, each with one update.
    fn conversations(&mut self, n: i32) -> Vec<i32> {
        self.su
            .execute(
                "INSERT INTO conversations(zid,owner,topic)
                 SELECT g,(SELECT max(uid) FROM users),'fixture' FROM generate_series(3,$1::int) g",
                &[&n],
            )
            .unwrap();
        for zid in 1..=n {
            self.tick(zid, 1);
        }
        (1..=n).collect()
    }

    /// The conversations whose newest update was refused as unreadable and
    /// that wait for Python's next one: docs/configuration.md's query.
    fn waiting_on_a_refusal(&mut self) -> Vec<(i32, i64)> {
        let docs = std::fs::read_to_string(root().join("../docs/configuration.md")).unwrap();
        let (_, after) = docs.split_once("```sql\n-- updates refused").unwrap();
        let (sql, _) = after.split_once("```").unwrap();
        assert!(sql.contains("m.math_env = 'python'"));
        let sql = sql.replace("'python'", &format!("'{LABEL}'"));
        self.su
            .query(&format!("-- {sql}"), &[])
            .unwrap()
            .iter()
            .map(|r| (r.get("zid"), r.get("refused_order_key")))
            .collect()
    }

    /// How many seconds reading each of these conversations' ticks takes.
    fn tick_takes(&mut self, zids: &[i32], seconds: f64) {
        self.su
            .execute(
                "INSERT INTO tick_seconds SELECT z, $2 FROM unnest($1::int4[]) z
                 ON CONFLICT (zid) DO UPDATE SET seconds = EXCLUDED.seconds",
                &[&zids, &seconds],
            )
            .unwrap();
    }

    /// Python's update whose document takes `seconds` to fetch.
    fn slow_tick(&mut self, zid: i32, tick: i64, seconds: f64) {
        let mut data = document(tick);
        data["seconds"] = json!(seconds);
        self.math(zid, LABEL, tick, 100 + tick, &data);
    }

    /// Python's update of one conversation under a label, written whole.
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

    fn count(&mut self, sql: &str) -> i64 {
        self.scalar(sql, &[])
    }

    fn chain(&mut self, root: Uuid) -> store::Chain {
        store::chain(&mut self.su, ENV, root).unwrap().unwrap()
    }

    /// The newest refused update recorded on a chain's record.
    fn refused(&mut self, root: Uuid) -> Option<i64> {
        self.scalar(
            "SELECT refused_order_key FROM math_job_chains WHERE env=$1 AND root_job_id=$2",
            &[&ENV, &root],
        )
    }

    fn output_sha(&mut self, job: Uuid) -> String {
        self.scalar(
            "SELECT output_sha256 FROM math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &job],
        )
    }

    /// The job's admission manifest: the queue run's input, by its digest.
    fn manifest(&mut self, job: Uuid) -> Manifest {
        let digest: String = self.scalar(
            "SELECT r.input_sha256 FROM polis_queue_runs r JOIN polis_queue_jobs q
             ON q.env=r.env AND q.run_id=r.run_id WHERE q.env=$1 AND q.job_id=$2",
            &[&ENV, &job],
        );
        Manifest::parse(&self.input(1, &digest)).unwrap()
    }

    fn input(&mut self, zid: i32, digest: &str) -> Vec<u8> {
        store::input(&mut self.su, ENV, zid, digest)
            .unwrap()
            .unwrap()
    }

    /// No queue job of the math stage lacks its admission, and no admission
    /// lacks its queue job.
    fn assert_no_orphan(&mut self) {
        assert_eq!(
            self.count("SELECT count(*) FROM polis_queue_jobs q WHERE q.stage='math_compute' AND NOT EXISTS(SELECT 1 FROM math_job_admissions a WHERE a.env=q.env AND a.job_id=q.job_id)"),
            0
        );
        assert_eq!(
            self.count("SELECT count(*) FROM math_job_admissions a WHERE NOT EXISTS(SELECT 1 FROM polis_queue_jobs q WHERE q.env=a.env AND q.job_id=a.job_id)"),
            0
        );
    }

    fn jobs(&mut self, kind: MathKind) -> i64 {
        self.scalar(
            "SELECT count(*) FROM math_job_admissions a JOIN math_job_chains c
             ON c.env=a.env AND c.root_job_id=a.root_job_id WHERE c.kind=$1",
            &[&kind.name()],
        )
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

/// A document as the Python engine writes it; the PCA centre names its tick.
fn document(tick: i64) -> Value {
    json!({
        "zid": 1, "math_tick": tick, "n": 3,
        "tids": [3, 7, 1],
        "mod-out": [7], "mod-in": [], "meta-tids": [1],
        "in-conv": [11, 12, 15],
        "pca": {"center": [0.25, tick as f64], "comps": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                "comment-projection": [[0.0]], "comment-extremity": [0.5, 0.0, 1.25]},
        "base-clusters": {"x": [0.5], "y": [-0.5], "id": [0], "count": [3], "members": [[11, 12, 15]]},
        "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
        "user-vote-counts": {"11": 2, "12": 1, "15": tick},
        "votes-base": null,
        "repness": {"0": []},
        "consensus": {"agree": [], "disagree": []},
        "comment-priorities": {"3": 1.5, "7": 0.25, "1": 2.0}
    })
}

fn settings(zids: &[i32]) -> MathSettings {
    MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: zids.iter().copied().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    }
}

type Seen = Arc<Mutex<Vec<JobContext>>>;

/// What a stand-in step reads: as a real step binds its inputs, the result its
/// job continues from, by its id (the worker carries that result's history for
/// the comparison on from what the step read, and reads nothing itself).
fn bind_previous(db: &mut Client, job: &JobContext) -> Result<math::Read, StepFailure> {
    if let Some(previous) = job.previous_job_id {
        store::result(db, &job.env, previous)
            .map_err(|_| StepFailure::retry("math_reads_failed"))?
            .ok_or_else(|| StepFailure::permanent("math_previous_missing"))?;
    }
    Ok(math::Read::nothing())
}

/// A stand-in step: an output naming its job, or a failure; it records the
/// context it was given.
struct Fixed {
    kind: MathKind,
    fail: Option<StepFailure>,
    seen: Seen,
}

impl Step for Fixed {
    fn kind(&self) -> MathKind {
        self.kind
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<math::Read, StepFailure> {
        bind_previous(db, job)
    }

    fn run(
        &self,
        job: &JobContext,
        _read: polis_queue_adapter::jobs::math::Read,
    ) -> Result<Output, StepFailure> {
        self.seen.lock().unwrap().push(job.clone());
        if let Some(f) = &self.fail {
            return Err(f.clone());
        }
        Ok(Output {
            output: format!("{} of job {}", job.kind.name(), job.job_id).into_bytes(),
            input: None,
            facts: json!({"order_key": job.order_key}),
            code_digest: CODE.into(),
        })
    }
}

/// Runs the worker until no job is ready; `fail` names kinds that fail for
/// good. Returns the contexts the steps were given.
fn finish(db: &Db, fail: &[MathKind]) -> Vec<JobContext> {
    let seen: Seen = Arc::default();
    let mut steps = Steps::new();
    for kind in due::KINDS {
        steps = steps.with(Box::new(Fixed {
            kind,
            fail: fail
                .contains(&kind)
                .then(|| StepFailure::permanent("math_test_failed")),
            seen: seen.clone(),
        }));
    }
    let mut w = db.worker(steps);
    while let Pass::Ran { .. } = w.pass().unwrap() {}
    seen.lock().unwrap().clone()
}

type Waits = Arc<Mutex<Vec<Duration>>>;

/// The worker's pace with its default multiple, its waits written down and not
/// waited.
fn recorded() -> (Pace, Waits) {
    let waits = Waits::default();
    let seen = waits.clone();
    let pace = Pace::new(
        PACE,
        Box::new(move |wait| {
            seen.lock().unwrap().push(wait);
            true
        }),
    );
    (pace, waits)
}

/// The database time those waits followed, in seconds.
fn spent(waits: &Waits) -> f64 {
    let waited: Duration = waits.lock().unwrap().iter().sum();
    waited.as_secs_f64() / f64::from(PACE)
}

fn pass(db: &Db, s: &MathSettings) -> PassReport {
    let report = admission::pass(&mut db.login(), s).unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    report
}

fn admitted(r: &PassReport, kind: MathKind) -> Vec<Admitted> {
    r.admitted()
        .into_iter()
        .filter(|a| a.kind == kind)
        .cloned()
        .collect()
}

fn the_one(r: &PassReport, kind: MathKind) -> Admitted {
    let a = admitted(r, kind);
    assert_eq!(a.len(), 1, "{kind:?}: {r:?}");
    a[0].clone()
}

fn acted(r: &PassReport, kind: MathKind) -> Vec<&Acted> {
    r.acted.iter().filter(|a| a.kind == kind).collect()
}

#[test]
fn a_job_admitted_for_tick_n_reads_tick_ns_capture_after_python_wrote_n_plus_1() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 3);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!((a.math_tick, a.previous_job_id, a.new), (3, None, true));
    assert_eq!(a.source_id, format!("tick:3;capture:{}", a.capture_digest));
    // Python writes the next update before the job runs.
    db.tick(1, 4);
    let seen = finish(&db, &[]);
    assert_eq!(seen.len(), 1);
    let ctx = &seen[0];
    assert_eq!((ctx.job_id, ctx.order_key), (a.job_id, 3));
    assert_eq!(ctx.source_id, a.source_id);
    // The run reads exactly what admission bound: tick 3's capture.
    let m = Manifest::parse(&ctx.manifest).unwrap();
    assert_eq!(
        (m.capture.math_tick, m.capture.t, m.capture.sha256.as_str()),
        (3, 1003, a.capture_digest.as_str())
    );
    let stored = db.input(1, &m.capture.sha256);
    let capture = Capture::from_stored(&stored).unwrap();
    assert_eq!((capture.math_tick(), capture.t()), (3, 1003));
    assert_eq!(capture.source_id(), ctx.source_id);
    assert_eq!(capture.field("pca").unwrap()["center"], json!([0.25, 3.0]));
    // A chain's first job starts from the seed of that same update.
    assert!(m.previous.is_none());
    let seed: Value = serde_json::from_slice(&db.input(1, &m.seed.unwrap().sha256)).unwrap();
    assert_eq!(seed["math_tick"], json!(3));
    assert_eq!(seed["pca"]["center"], json!([0.25, 3.0]));
    assert_eq!(seed["axis"], json!("served"));
    assert_eq!(
        m.storage_agree,
        polis_pca_kmeans::votes::StorageConvention::CURRENT.agree
    );
    // The next pass binds tick 4 after it.
    let b = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!((b.math_tick, b.previous_job_id), (4, Some(a.job_id)));
    let m = db.manifest(b.job_id);
    assert_eq!(m.capture.math_tick, 4);
    let prev = m.previous.unwrap();
    assert_eq!(prev.job_id, a.job_id.to_string());
    assert_eq!(prev.output_sha256, db.output_sha(a.job_id));
}

/// `n` admitters, each on its own connection, run one pass at once.
fn race(db: &Db, s: &MathSettings, n: usize) -> Vec<PassReport> {
    let barrier = Arc::new(Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|_| {
            let url = url_for(&db.name, LOGIN);
            let barrier = barrier.clone();
            let s = s.clone();
            std::thread::spawn(move || {
                let mut c = Client::connect(&url, NoTls).unwrap();
                barrier.wait();
                admission::pass(&mut c, &s).unwrap()
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

#[test]
fn two_admitters_of_one_update_leave_one_queued_job_and_no_orphan() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 5);
    let reports = race(&db, &s, 8);
    let got: Vec<Admitted> = reports
        .iter()
        .flat_map(|r| admitted(r, MathKind::Pca))
        .collect();
    assert!(!got.is_empty());
    assert!(got.iter().all(|a| a.job_id == got[0].job_id), "{got:?}");
    assert_eq!(got.iter().filter(|a| a.new).count(), 1, "{got:?}");
    assert!(reports.iter().all(|r| r.failed.is_empty()), "{reports:?}");
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'"),
        1
    );
    assert_eq!(db.count("SELECT count(*) FROM polis_queue_runs"), 1);
    assert_eq!(
        db.count("SELECT count(*) FROM delphi_jobs WHERE kind='math_compute'"),
        1
    );
    assert_eq!(db.count("SELECT count(*) FROM delphi_job_guards"), 1);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    db.assert_no_orphan();
    // The continuation of the chain and the first k-means job, raced too.
    finish(&db, &[]);
    db.tick(1, 6);
    let reports = race(&db, &s, 8);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let got: Vec<Admitted> = reports.iter().flat_map(|r| admitted(r, kind)).collect();
        assert!(got.iter().all(|a| a.job_id == got[0].job_id), "{got:?}");
        assert_eq!(got.iter().filter(|a| a.new).count(), 1, "{kind:?}: {got:?}");
    }
    assert_eq!(db.jobs(MathKind::Pca), 2);
    assert_eq!(db.jobs(MathKind::Kmeans), 1);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'"),
        3
    );
    db.assert_no_orphan();
}

#[test]
fn an_admission_never_lands_in_a_superseded_chain() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let first = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    db.tick(1, 2);
    let d = due::due(&mut db.login(), &s)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    assert!(matches!(d.start, Some(due::Start::After(_))), "{d:?}");
    // A supersede in flight while the admission waits for the chain's lock.
    let mut holder = db.login();
    let mut tx = holder.transaction().unwrap();
    assert!(
        store::end_chain(
            &mut tx,
            ENV,
            first.root_job_id,
            store::ChainEnd::Superseded,
            "superseded mid-admission"
        )
        .unwrap()
    );
    let url = url_for(&db.name, LOGIN);
    let s2 = s.clone();
    let waiter = std::thread::spawn(move || {
        let mut c = Client::connect(&url, NoTls).unwrap();
        admission::act(&mut c, &s2, &d).unwrap()
    });
    std::thread::sleep(Duration::from_millis(500));
    tx.commit().unwrap();
    let got = waiter.join().unwrap();
    assert!(matches!(got.outcome, Outcome::Skipped(_)), "{got:?}");
    let in_old: i64 = db.scalar(
        "SELECT count(*) FROM math_job_admissions WHERE env=$1 AND root_job_id=$2",
        &[&ENV, &first.root_job_id],
    );
    assert_eq!(in_old, 1, "nothing landed in the superseded chain");
    // The next pass starts a new chain from the seed of the update.
    let next = the_one(&pass(&db, &s), MathKind::Pca);
    assert_ne!(next.root_job_id, first.root_job_id);
    assert_eq!((next.previous_job_id, next.math_tick), (None, 2));
    assert!(db.manifest(next.job_id).seed.is_some());
    db.assert_no_orphan();
}

#[test]
fn a_surge_leaves_one_job_in_flight_and_records_the_skipped_count() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let first = the_one(&pass(&db, &s), MathKind::Pca);
    for t in 2..=4 {
        db.tick(1, t);
        let r = pass(&db, &s);
        assert!(admitted(&r, MathKind::Pca).is_empty(), "{r:?}");
    }
    assert_eq!(db.jobs(MathKind::Pca), 1, "one job in flight");
    finish(&db, &[]);
    let r = pass(&db, &s);
    let next = the_one(&r, MathKind::Pca);
    assert_eq!(
        (next.math_tick, next.previous_job_id, next.skipped_updates),
        (4, Some(first.job_id), 2)
    );
    let m = db.manifest(next.job_id);
    assert_eq!(m.skipped_updates, 2);
    assert_eq!(m.previous.unwrap().math_tick, 1);
    // k-means of the first update, the PCA job that succeeded.
    assert_eq!(the_one(&r, MathKind::Kmeans).math_tick, 1);
    // While the new PCA job is in flight nothing more is admitted for PCA.
    db.tick(1, 5);
    assert!(admitted(&pass(&db, &s), MathKind::Pca).is_empty());
    assert_eq!(db.jobs(MathKind::Pca), 2);
    db.assert_no_orphan();
}

fn cancel(db: &mut Db, job: Uuid) {
    let reply: Value = db.scalar(
        "SELECT public.pq_cancel(env, job_id, mgmt_version) FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
        &[&ENV, &job],
    );
    assert_eq!(reply["outcome"], json!("cancelled"), "{reply}");
}

#[test]
fn a_dead_or_cancelled_newest_job_stops_the_chain_and_the_next_tick_starts_a_new_one() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let first = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[MathKind::Pca]);
    // The worker that saw the job die stopped its chain; the due query says
    // the same: nothing to admit on the same tick.
    let chain = db.chain(first.root_job_id);
    assert_eq!(chain.state, ChainState::Stopped);
    assert!(chain.state_reason.unwrap().contains("dead"));
    assert!(pass(&db, &s).acted.is_empty());
    // The next tick starts a new chain from that update's seed.
    db.tick(1, 2);
    let second = the_one(&pass(&db, &s), MathKind::Pca);
    assert_ne!(second.root_job_id, first.root_job_id);
    assert_eq!((second.previous_job_id, second.math_tick), (None, 2));
    let m = db.manifest(second.job_id);
    let seed: Value = serde_json::from_slice(&db.input(1, &m.seed.unwrap().sha256)).unwrap();
    assert_eq!(seed["math_tick"], json!(2));
    // A cancelled newest job: the due query stops the chain with that reason.
    cancel(&mut db, second.job_id);
    let r = pass(&db, &s);
    let a = acted(&r, MathKind::Pca);
    assert_eq!(a.len(), 1, "{r:?}");
    assert!(matches!(a[0].ended.as_slice(), [End::Stop { .. }]), "{r:?}");
    assert_eq!(a[0].outcome, Outcome::Ended);
    let chain = db.chain(second.root_job_id);
    assert_eq!(chain.state, ChainState::Stopped);
    assert!(chain.state_reason.unwrap().contains("cancelled"));
    assert!(pass(&db, &s).acted.is_empty());
    db.tick(1, 3);
    let third = the_one(&pass(&db, &s), MathKind::Pca);
    assert!(third.root_job_id != second.root_job_id && third.previous_job_id.is_none());
    db.assert_no_orphan();
}

#[test]
fn a_lower_tick_supersedes_the_chain_and_starts_a_new_one_from_that_captures_seed() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 5);
    let first = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let data = document(2);
    db.math(1, LABEL, 2, 200, &data);
    let r = pass(&db, &s);
    let a = acted(&r, MathKind::Pca);
    assert!(
        matches!(a[0].ended.as_slice(), [End::Supersede { reason, .. }] if reason.contains("went down")),
        "{r:?}"
    );
    let next = the_one(&r, MathKind::Pca);
    assert_ne!(next.root_job_id, first.root_job_id);
    assert_eq!((next.math_tick, next.previous_job_id), (2, None));
    let m = db.manifest(next.job_id);
    assert_eq!(m.capture.math_tick, 2);
    let seed: Value = serde_json::from_slice(&db.input(1, &m.seed.unwrap().sha256)).unwrap();
    assert_eq!(
        (seed["math_tick"].clone(), seed["pca"]["center"].clone()),
        (json!(2), json!([0.25, 2.0]))
    );
    assert_eq!(db.chain(first.root_job_id).state, ChainState::Superseded);
    // The old chain's k-means, due on the same pass, never lands: its
    // upstream chain is no longer active.
    assert!(admitted(&r, MathKind::Kmeans).is_empty(), "{r:?}");
    assert_eq!(db.jobs(MathKind::Kmeans), 0);
    db.assert_no_orphan();
}

#[test]
fn kmeans_is_due_only_after_the_pca_job_of_its_update_succeeded_and_is_bound_to_its_output() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let r = pass(&db, &s);
    let pca1 = the_one(&r, MathKind::Pca);
    assert!(admitted(&r, MathKind::Kmeans).is_empty());
    // Queued, not succeeded: k-means is not due.
    assert!(pass(&db, &s).acted.is_empty());
    finish(&db, &[]);
    let r = pass(&db, &s);
    let km1 = the_one(&r, MathKind::Kmeans);
    assert_eq!(
        (
            km1.math_tick,
            km1.source_id.as_str(),
            km1.capture_digest.as_str(),
            km1.previous_job_id
        ),
        (
            1,
            pca1.source_id.as_str(),
            pca1.capture_digest.as_str(),
            None
        )
    );
    assert_eq!(
        km1.chain_key,
        due::chain_key(1, LABEL, MathKind::Kmeans, Some(pca1.root_job_id))
    );
    let m = db.manifest(km1.job_id);
    let up = m.upstream.unwrap();
    assert_eq!(up.job_id, pca1.job_id.to_string());
    assert_eq!(up.output_sha256, db.output_sha(pca1.job_id));
    assert_eq!(up.root_job_id, pca1.root_job_id.to_string());
    assert!(m.seed.is_some() && m.previous.is_none());
    assert_eq!(m.capture.sha256, pca1.capture_digest);
    // The next update: PCA first; k-means waits for that PCA job.
    db.tick(1, 2);
    let r = pass(&db, &s);
    let pca2 = the_one(&r, MathKind::Pca);
    assert!(admitted(&r, MathKind::Kmeans).is_empty(), "{r:?}");
    finish(&db, &[]);
    let r = pass(&db, &s);
    let km2 = the_one(&r, MathKind::Kmeans);
    assert_eq!(
        (km2.math_tick, km2.previous_job_id, km2.source_id.as_str()),
        (2, Some(km1.job_id), pca2.source_id.as_str())
    );
    let m = db.manifest(km2.job_id);
    assert_eq!(
        m.upstream.unwrap().output_sha256,
        db.output_sha(pca2.job_id)
    );
    assert_eq!(m.previous.unwrap().output_sha256, db.output_sha(km1.job_id));
    // The job's order key is the update's tick, shared with its PCA job.
    let seen = finish(&db, &[]);
    let ctx = seen.iter().find(|c| c.job_id == km2.job_id).unwrap();
    assert_eq!(
        (ctx.order_key, ctx.source_id.as_str()),
        (2, pca2.source_id.as_str())
    );
    db.assert_no_orphan();
}

#[test]
fn repness_is_due_only_after_the_kmeans_job_of_its_update_succeeded_and_is_bound_to_its_output() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let pca1 = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let r = pass(&db, &s);
    let km1 = the_one(&r, MathKind::Kmeans);
    assert!(admitted(&r, MathKind::Repness).is_empty());
    assert!(
        pass(&db, &s).acted.is_empty(),
        "k-means in flight: nothing due"
    );
    finish(&db, &[]);
    let r = pass(&db, &s);
    let rep1 = the_one(&r, MathKind::Repness);
    assert_eq!(
        (
            rep1.math_tick,
            rep1.source_id.as_str(),
            rep1.previous_job_id
        ),
        (1, pca1.source_id.as_str(), None)
    );
    assert_eq!(
        rep1.chain_key,
        due::chain_key(1, LABEL, MathKind::Repness, Some(km1.root_job_id))
    );
    let m = db.manifest(rep1.job_id);
    let up = m.upstream.unwrap();
    assert_eq!(
        (up.job_id, up.output_sha256),
        (km1.job_id.to_string(), db.output_sha(km1.job_id))
    );
    // Nothing more is due on the same update.
    finish(&db, &[]);
    assert!(pass(&db, &s).acted.is_empty());
    db.assert_no_orphan();
}

#[test]
fn a_new_pca_chain_supersedes_the_chains_downstream_of_the_old_one() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 5);
    the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let km_old = the_one(&pass(&db, &s), MathKind::Kmeans);
    finish(&db, &[]);
    let data = document(2);
    db.math(1, LABEL, 2, 300, &data);
    let pca_new = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let r = pass(&db, &s);
    let a = acted(&r, MathKind::Kmeans);
    assert!(
        a.iter().any(|a| matches!(a.ended.as_slice(), [End::Replaced { root_job_id, .. }] if *root_job_id == km_old.root_job_id)),
        "{r:?}"
    );
    let km_new = the_one(&r, MathKind::Kmeans);
    assert_ne!(km_new.root_job_id, km_old.root_job_id);
    assert_eq!(
        km_new.chain_key,
        due::chain_key(1, LABEL, MathKind::Kmeans, Some(pca_new.root_job_id))
    );
    assert_eq!(db.chain(km_old.root_job_id).state, ChainState::Superseded);
    db.assert_no_orphan();
}

#[test]
fn a_conversation_outside_the_listed_set_is_never_admitted() {
    let mut db = Db::new();
    db.tick(1, 1);
    db.tick(2, 1);
    // No list: nothing, never every conversation.
    let none = MathSettings::from_env(ENV, |_| None).unwrap();
    assert!(
        admission::pass(&mut db.login(), &none)
            .unwrap()
            .acted
            .is_empty()
    );
    assert!(pass(&db, &settings(&[])).acted.is_empty());
    let s = settings(&[2]);
    let r = pass(&db, &s);
    assert!(r.acted.iter().all(|a| a.zid == 2), "{r:?}");
    assert_eq!(the_one(&r, MathKind::Pca).zid, 2);
    finish(&db, &[]);
    finish(&db, &[]);
    for _ in 0..3 {
        assert!(pass(&db, &s).acted.iter().all(|a| a.zid == 2));
        finish(&db, &[]);
    }
    let outside: i64 = db.scalar("SELECT count(*) FROM math_job_chains WHERE zid=1", &[]);
    assert_eq!(outside, 0);
    assert_eq!(db.count("SELECT count(*) FROM polis_queue_jobs q JOIN delphi_jobs d USING(env,job_id) WHERE d.zid=1"), 0);
}

#[test]
fn conversations_are_taken_oldest_waiting_update_first() {
    let mut db = Db::new();
    let (one, two) = (document(1), document(1));
    db.math(1, LABEL, 1, 200, &one);
    db.math(2, LABEL, 1, 100, &two);
    let r = pass(&db, &settings(&[1, 2]));
    let order: Vec<i32> = r.acted.iter().map(|a| a.zid).collect();
    assert_eq!(order, vec![2, 1]);
}

#[test]
fn a_capture_over_the_limit_is_refused_once_and_never_read_twice() {
    let mut db = Db::new();
    let mut s = settings(&[1]);
    s.max_capture_bytes = 16;
    db.tick(1, 1);
    // Eight admitters refuse the same new root at once: one stopped chain,
    // one queued job, one refusal recorded.
    let reports = race(&db, &s, 8);
    assert!(reports.iter().all(|r| r.failed.is_empty()), "{reports:?}");
    let refusals: Vec<&Outcome> = reports
        .iter()
        .flat_map(|r| r.acted.iter().map(|a| &a.outcome))
        .filter(|o| matches!(o, Outcome::Refused(x) if x.math_tick == 1))
        .collect();
    assert_eq!(refusals.len(), 1, "{reports:?}");
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'"),
        1
    );
    assert!(
        pass(&db, &s).acted.is_empty(),
        "the same update is not read twice"
    );
    // Later refusals land on the same stopped chain: no new chain, no new job.
    for t in 2..=3 {
        db.tick(1, t);
        let r = pass(&db, &s);
        assert!(
            matches!(&r.acted[0].outcome, Outcome::Refused(x) if x.math_tick == t),
            "{r:?}"
        );
    }
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 1);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'"),
        1
    );
    // A capture within the limit starts a chain from its seed.
    s.max_capture_bytes = 4 * 1024 * 1024;
    db.tick(1, 4);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!((a.math_tick, a.previous_job_id), (4, None));
}

#[test]
fn admission_does_not_wait_on_the_vote_paths_conversation_update() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    // The vote path's write to the conversation row (FOR NO KEY UPDATE),
    // held open while the PCA job is admitted (pd_enqueue: FOR KEY SHARE).
    let mut voter = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let mut tx = voter.transaction().unwrap();
    tx.execute("UPDATE conversations SET topic = topic WHERE zid = 1", &[])
        .unwrap();
    let started = Instant::now();
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    tx.rollback().unwrap();
    assert!(a.new);
}

/// Extends a chain by the jobs for ticks `first..=last` after the job
/// `after`, each succeeded with a result, written straight into 000051's
/// tables (no queue rows: the due query reads only the newest job's queue
/// state, and a job with a result reads as succeeded). Each source id names
/// a capture that is not stored. Returns the newest job.
fn extend_chain(db: &mut Db, root: Uuid, after: Uuid, key: &str, first: i64, last: i64) -> Uuid {
    db.su
        .batch_execute(&format!(
            "CREATE TEMP TABLE ext AS SELECT i, gen_random_uuid() AS job
               FROM generate_series({first}::int8, {last}::int8) i;
             INSERT INTO delphi_jobs(job_id, env, zid, kind, origin, status)
               SELECT job, '{ENV}', 1, 'math_compute', 'queued', 'succeeded' FROM ext;
             INSERT INTO math_job_admissions(env, job_id, zid, root_job_id, source_id, previous_job_id)
               SELECT '{ENV}', e.job, 1, '{root}',
                 'tick:' || e.i || ';capture:' || encode(sha256(convert_to('c' || e.i, 'UTF8')), 'hex'),
                 COALESCE(p.job, '{after}'::uuid)
               FROM ext e LEFT JOIN ext p ON p.i = e.i - 1;
             INSERT INTO math_job_results(env, job_id, zid, root_job_id, chain_key, order_key,
                 code_digest, output, output_sha256, facts)
               SELECT '{ENV}', e.job, 1, '{root}', '{key}', e.i, '{CODE}', convert_to('o' || e.i, 'UTF8'),
                 encode(sha256(convert_to('o' || e.i, 'UTF8')), 'hex'),
                 jsonb_build_object('chain_past', jsonb_build_object('updates_since_seed', e.i - 1,
                   'root_tick', 1, 'recent', '[]'::jsonb, 'comments_at_root', null,
                   'in_conv_at_root', null, 'root_started_from_an_older_update', false))
               FROM ext e;"
        ))
        .unwrap();
    let tail: Uuid = db.scalar("SELECT job FROM ext ORDER BY i DESC LIMIT 1", &[]);
    db.su.batch_execute("DROP TABLE ext").unwrap();
    tail
}

#[test]
fn a_chain_of_ten_thousand_admissions_is_read_well_inside_the_statement_timeout() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let pca = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let km = the_one(&pass(&db, &s), MathKind::Kmeans);
    finish(&db, &[]);
    the_one(&pass(&db, &s), MathKind::Repness);
    finish(&db, &[]);
    let tail = extend_chain(
        &mut db,
        pca.root_job_id,
        pca.job_id,
        pca.chain_key.as_str(),
        2,
        10_000,
    );
    let admissions: i64 = db.scalar(
        "SELECT count(*) FROM math_job_admissions WHERE env=$1 AND root_job_id=$2",
        &[&ENV, &pca.root_job_id],
    );
    assert_eq!(admissions, 10_000);
    // Ten thousand ended chains on another conversation: the one read with
    // no index (the newest ended chain of a key) reads past all of them.
    db.su
        .batch_execute(&format!(
            "CREATE TEMP TABLE other AS SELECT i, gen_random_uuid() AS job FROM generate_series(1, 10000) i;
             INSERT INTO delphi_jobs(job_id, env, zid, kind, origin, status)
               SELECT job, '{ENV}', 2, 'math_compute', 'queued', 'cancelled' FROM other;
             INSERT INTO math_job_chains(env, root_job_id, zid, kind, chain_key, state, state_reason)
               SELECT '{ENV}', job, 2, 'math_pca', encode(sha256(convert_to('k' || i, 'UTF8')), 'hex'),
                 'stopped', 'fixture' FROM other;
             DROP TABLE other;"
        ))
        .unwrap();
    db.tick(1, 10_001);
    let mut c = db.login();
    // The active chains: PCA continues from its 10,000th job.
    let started = Instant::now();
    let d = due::due(&mut c, &s).unwrap();
    let active = started.elapsed();
    assert!(d.failed.is_empty(), "{:?}", d.failed);
    let p = d.due.iter().find(|d| d.view.kind == MathKind::Pca).unwrap();
    assert!(
        matches!(&p.start, Some(due::Start::After(prev)) if prev.job_id == tail && prev.tick == 10_000),
        "{p:?}"
    );
    let k = d
        .due
        .iter()
        .find(|d| d.view.kind == MathKind::Kmeans)
        .unwrap();
    let up = k.view.upstream.as_ref().unwrap();
    assert_eq!((up.order_key, up.between), (10_000, 9_998));
    let started = Instant::now();
    let r = admission::pass(&mut c, &s).unwrap();
    let pass_time = started.elapsed();
    assert!(r.failed.is_empty(), "{:?}", r.failed);
    let next = the_one(&r, MathKind::Pca);
    assert_eq!((next.math_tick, next.previous_job_id), (10_001, Some(tail)));
    // The written jobs name captures that are not stored: k-means stops.
    assert!(
        acted(&r, MathKind::Kmeans)
            .iter()
            .any(|a| matches!(&a.outcome, Outcome::Refused(x) if x.reason == CAPTURE_NOT_STORED)),
        "{r:?}"
    );
    assert_eq!(db.chain(km.root_job_id).state, ChainState::Stopped);
    // An ended k-means chain is read, PCA in flight: nothing due.
    let started = Instant::now();
    let d = due::due(&mut c, &s).unwrap();
    let ended_kmeans = started.elapsed();
    assert!(d.failed.is_empty() && d.due.is_empty(), "{d:?}");
    // PCA's newest job cancelled: the chain stops; then its ended chain is read.
    cancel(&mut db, next.job_id);
    let r = admission::pass(&mut c, &s).unwrap();
    assert!(
        matches!(
            acted(&r, MathKind::Pca)[0].ended.as_slice(),
            [End::Stop { .. }]
        ),
        "{r:?}"
    );
    let started = Instant::now();
    let d = due::due(&mut c, &s).unwrap();
    let ended_pca = started.elapsed();
    assert!(d.failed.is_empty() && d.due.is_empty(), "{d:?}");
    eprintln!(
        "due read, a chain of 10,000 admissions and 10,000 ended chains: \
         active chains {active:?}; whole pass with the admission {pass_time:?}; \
         ended k-means chain {ended_kmeans:?}; ended PCA chain {ended_pca:?}"
    );
    for t in [active, pass_time, ended_kmeans, ended_pca] {
        assert!(t < Duration::from_millis(500), "{t:?}");
    }
}

#[test]
fn a_missing_capture_stops_the_downstream_chain_with_its_reason() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let km1 = the_one(&pass(&db, &s), MathKind::Kmeans);
    finish(&db, &[]);
    let drop_capture = |db: &mut Db, digest: &str| {
        let n = db
            .su
            .execute(
                "DELETE FROM math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
                &[&ENV, &digest],
            )
            .unwrap();
        assert_eq!(n, 1);
    };
    // A continuation: the chain stops, with the reason on its record.
    db.tick(1, 2);
    let pca2 = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    drop_capture(&mut db, &pca2.capture_digest);
    let r = pass(&db, &s);
    let a = acted(&r, MathKind::Kmeans);
    assert!(
        matches!(&a[0].outcome, Outcome::Refused(x) if x.reason == CAPTURE_NOT_STORED && x.math_tick == 2),
        "{r:?}"
    );
    let chain = db.chain(km1.root_job_id);
    assert_eq!(chain.state, ChainState::Stopped);
    assert_eq!(chain.state_reason.as_deref(), Some(CAPTURE_NOT_STORED));
    assert_eq!(db.refused(km1.root_job_id), Some(2));
    assert!(
        acted(&pass(&db, &s), MathKind::Kmeans).is_empty(),
        "not read twice"
    );
    // A new root: recorded on the stopped chain, no new chain.
    db.tick(1, 3);
    let pca3 = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    drop_capture(&mut db, &pca3.capture_digest);
    let r = pass(&db, &s);
    assert!(
        matches!(&acted(&r, MathKind::Kmeans)[0].outcome, Outcome::Refused(x) if x.math_tick == 3 && x.root_job_id == km1.root_job_id),
        "{r:?}"
    );
    assert_eq!(db.refused(km1.root_job_id), Some(3));
    assert_eq!(db.jobs(MathKind::Kmeans), 1);
    // A stored capture: a new chain from its seed.
    db.tick(1, 4);
    the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    let km4 = the_one(&pass(&db, &s), MathKind::Kmeans);
    assert_eq!((km4.math_tick, km4.previous_job_id), (4, None));
    assert_ne!(km4.root_job_id, km1.root_job_id);
    db.assert_no_orphan();
}

#[test]
fn a_succeeded_newest_job_whose_result_is_gone_stops_its_chain() {
    let mut db = Db::new();
    let s = settings(&[1]);
    db.tick(1, 1);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    db.su
        .execute(
            "DELETE FROM math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &a.job_id],
        )
        .unwrap();
    let r = pass(&db, &s);
    let acted_pca = acted(&r, MathKind::Pca);
    assert!(
        matches!(acted_pca[0].ended.as_slice(), [End::Stop { reason, .. }] if reason.contains("result is gone")),
        "{r:?}"
    );
    assert_eq!(acted_pca[0].outcome, Outcome::Ended);
    assert_eq!(db.chain(a.root_job_id).state, ChainState::Stopped);
    db.tick(1, 2);
    let b = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!((b.math_tick, b.previous_job_id), (2, None));
    assert_ne!(b.root_job_id, a.root_job_id);
}

#[test]
fn a_malformed_document_is_refused_at_the_captured_tick_and_only_while_due() {
    let mut db = Db::new();
    let s = settings(&[1, 2]);
    let bad = |tick: i64| {
        let mut d = document(tick);
        d["mod-out"] = json!(["7"]);
        d
    };
    // Conversation 1: due at tick 1; Python writes a malformed tick 2 before
    // the admission reads it. The refusal names tick 2.
    db.tick(1, 1);
    let d = due::due(&mut db.login(), &settings(&[1]))
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    assert_eq!(d.view.math_tick, Some(1));
    let doc = bad(2);
    db.math(1, LABEL, 2, 102, &doc);
    let got = admission::act(&mut db.login(), &s, &d).unwrap();
    assert!(
        matches!(&got.outcome, Outcome::Refused(x) if x.math_tick == 2 && x.source_id == "tick:2;shape:mod-out"),
        "{got:?}"
    );
    let root: Uuid = db.scalar("SELECT root_job_id FROM math_job_chains WHERE zid=1", &[]);
    assert_eq!(db.refused(root), Some(2));
    // Conversation 2: due to continue at tick 2; Python's row goes back to a
    // malformed tick 1, which is not due for the chain: nothing is refused.
    db.tick(2, 1);
    the_one(&pass(&db, &settings(&[2])), MathKind::Pca);
    finish(&db, &[]);
    db.tick(2, 2);
    let d = due::due(&mut db.login(), &settings(&[2]))
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    assert!(matches!(d.start, Some(due::Start::After(_))), "{d:?}");
    let doc = bad(1);
    db.math(2, LABEL, 1, 201, &doc);
    let got = admission::act(&mut db.login(), &s, &d).unwrap();
    assert!(matches!(got.outcome, Outcome::Skipped(_)), "{got:?}");
    let root: Uuid = db.scalar("SELECT root_job_id FROM math_job_chains WHERE zid=2", &[]);
    let chain = db.chain(root);
    assert_eq!((chain.state, db.refused(root)), (ChainState::Active, None));
}

#[test]
fn chains_under_another_label_are_left_alone() {
    let mut db = Db::new();
    let ours = settings(&[1]);
    let mut theirs = settings(&[1]);
    theirs.math_env = "other".into();
    db.tick(1, 1);
    let doc = document(1);
    db.math(1, "other", 1, 101, &doc);
    let a = the_one(&pass(&db, &ours), MathKind::Pca);
    let b = the_one(&pass(&db, &theirs), MathKind::Pca);
    assert_ne!(a.root_job_id, b.root_job_id);
    for _ in 0..3 {
        finish(&db, &[]);
        for s in [&ours, &theirs] {
            let r = pass(&db, s);
            assert!(r.acted.iter().all(|x| x.ended.is_empty()), "{r:?}");
        }
    }
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state <> 'active'"),
        0
    );
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state = 'active'"),
        6
    );
    db.assert_no_orphan();
}

#[test]
fn one_conversations_unreadable_chain_is_skipped_and_the_others_admitted() {
    let mut db = Db::new();
    let s = settings(&[1, 2]);
    db.tick(1, 1);
    db.tick(2, 1);
    let r = pass(&db, &s);
    let roots: Vec<Admitted> = admitted(&r, MathKind::Pca);
    assert_eq!(roots.len(), 2);
    finish(&db, &[]);
    let two = roots.iter().find(|a| a.zid == 2).unwrap().clone();
    // The statement fails for conversation 2 (its root's tick is not a
    // number): read alone, it is skipped and reported; 1 goes on.
    db.su
        .execute(
            "UPDATE math_job_admissions SET source_id = 'tick:x;broken' WHERE env=$1 AND job_id=$2",
            &[&ENV, &two.job_id],
        )
        .unwrap();
    db.tick(1, 2);
    db.tick(2, 2);
    let (mut pace, waits) = recorded();
    let r = admission::pass_paced(&mut db.login(), &s, &mut pace).unwrap();
    assert!(
        r.failed
            .iter()
            .any(|(k, zid, _)| *k == MathKind::Pca && *zid == 2),
        "{r:?}"
    );
    // The wait came after the statement over the list, after each of the two
    // read alone, and after what was acted on.
    assert_eq!(waits.lock().unwrap().len(), 3 + r.acted.len());
    assert!(pace.is_aside(&due::about(MathKind::Pca, 2)));
    assert!(r.acted.iter().all(|a| a.zid == 1), "{r:?}");
    assert_eq!(the_one(&r, MathKind::Pca).math_tick, 2);
    // Repaired, it is read again.
    db.su
        .execute(
            "UPDATE math_job_admissions SET source_id = $3 WHERE env=$1 AND job_id=$2",
            &[&ENV, &two.job_id, &two.source_id],
        )
        .unwrap();
    let r = pass(&db, &s);
    let b = admitted(&r, MathKind::Pca)
        .into_iter()
        .find(|a| a.zid == 2)
        .unwrap();
    finish(&db, &[]);
    // A row that cannot be decoded (its newest job's source id names no
    // tick) skips conversation 2 alone.
    db.su
        .execute(
            "UPDATE math_job_admissions SET source_id = 'nonsense' WHERE env=$1 AND job_id=$2",
            &[&ENV, &b.job_id],
        )
        .unwrap();
    db.tick(1, 3);
    db.tick(2, 3);
    let r = admission::pass(&mut db.login(), &s).unwrap();
    assert!(
        r.failed.iter().any(|(k, zid, why)| *k == MathKind::Pca
            && *zid == 2
            && why.contains("math_source_id_without_tick")),
        "{r:?}"
    );
    let one = admitted(&r, MathKind::Pca);
    assert_eq!(
        (one.len(), one[0].zid, one[0].math_tick),
        (1, 1, 3),
        "{r:?}"
    );
}

/// What the refusal of an update says, on the chain it is recorded on.
fn refusal(db: &mut Db, root: Uuid) -> (Option<i64>, Option<String>, Option<String>) {
    let row = db
        .su
        .query_one(
            "SELECT refused_order_key, refused_source_id, refused_reason FROM math_job_chains
             WHERE env=$1 AND root_job_id=$2",
            &[&ENV, &root],
        )
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

/// Advance only the retry clock on the disposable database. The source
/// update stays unchanged; production waits for the database clock instead.
fn age_retry(db: &mut Db, root: Uuid, seconds: i32) {
    db.su
        .execute(
            "UPDATE math_job_chains SET updated_at=clock_timestamp()-make_interval(secs=>$2::int) \
         WHERE root_job_id=$1",
            &[&root, &seconds],
        )
        .unwrap();
}

fn deferred(r: &PassReport) -> &admission::Refused {
    assert!(
        r.refused().is_empty(),
        "a timeout is not a permanent refusal: {r:?}"
    );
    let records: Vec<_> = r
        .acted
        .iter()
        .filter_map(|a| match &a.outcome {
            Outcome::Deferred(r) => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(records.len(), 1, "{r:?}");
    assert_eq!(r.database.as_deref(), Some("SQLSTATE 57014"));
    records[0]
}

#[test]
fn a_capture_timeout_recovers_at_the_same_update_with_and_without_a_chain() {
    for existing in [false, true] {
        let mut db = Db::new();
        db.slow_documents();
        let s = settings(&[1]);
        let previous = if existing {
            db.tick(1, 1);
            let first = the_one(&pass(&db, &s), MathKind::Pca);
            finish(&db, &[]);
            Some(first.job_id)
        } else {
            None
        };
        db.slow_tick(1, 2, 30.0);
        let r = pass(&db, &s);
        let root = deferred(&r).root_job_id;
        assert_eq!(
            refusal(&mut db, root).2.as_deref(),
            Some("capture_retry: SQLSTATE 57014; attempt:1")
        );
        // A healthy database, a fresh connection and a changed list cannot
        // bypass the recorded wait. No Python update is needed to recover.
        db.tick(1, 2);
        pass(&db, &settings(&[]));
        age_retry(&mut db, root, 59);
        assert!(admitted(&pass(&db, &s), MathKind::Pca).is_empty());
        age_retry(&mut db, root, 61);
        let a = the_one(&pass(&db, &s), MathKind::Pca);
        assert_eq!((a.math_tick, a.previous_job_id), (2, previous));
        finish(&db, &[]);
        assert!(
            store::result(&mut db.login(), ENV, a.job_id)
                .unwrap()
                .is_some()
        );
        assert!(admitted(&pass(&db, &s), MathKind::Pca).is_empty());
        db.assert_no_orphan();
    }
}

#[test]
fn a_capture_retry_cannot_restart_a_permanent_failure_at_the_same_update() {
    for recovered_result in [false, true] {
        let mut db = Db::new();
        db.slow_documents();
        let s = settings(&[1]);
        db.tick(1, 1);
        let first = the_one(&pass(&db, &s), MathKind::Pca);
        finish(&db, &[]);
        db.slow_tick(1, 2, 30.0);
        let root = deferred(&pass(&db, &s)).root_job_id;
        assert_eq!(root, first.root_job_id);
        db.tick(1, 2);
        age_retry(&mut db, root, 61);
        let recovered = the_one(&pass(&db, &s), MathKind::Pca);
        assert_eq!(recovered.root_job_id, root);
        if recovered_result {
            finish(&db, &[]);
            db.tick(1, 3);
            assert_eq!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, root);
        }
        finish(&db, &[MathKind::Pca]);
        assert_eq!(db.chain(root).state, ChainState::Stopped);
        age_retry(&mut db, root, 901);
        for _ in 0..2 {
            // Fresh connection and pacing state simulate a restart.
            let again = pass(&db, &s);
            assert!(admitted(&again, MathKind::Pca).is_empty(), "{again:?}");
        }
        db.tick(1, if recovered_result { 4 } else { 3 });
        assert_ne!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, root);
    }
}

#[test]
fn a_lower_tick_after_a_consumed_capture_retry_keeps_growing_backoff() {
    let mut db = Db::new();
    db.slow_documents();
    let s = settings(&[1]);
    // 1. Active chain succeeds at tick 2, times out at tick 3 (attempt:1),
    //    recovers and admits tick 3 on the same chain, then tick 3 dies.
    db.tick(1, 2);
    let first = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    db.slow_tick(1, 3, 30.0);
    let root = deferred(&pass(&db, &s)).root_job_id;
    assert_eq!(root, first.root_job_id);
    db.tick(1, 3);
    age_retry(&mut db, root, 61);
    let recovered = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!(recovered.root_job_id, root);
    finish(&db, &[MathKind::Pca]);
    assert_eq!(db.chain(root).state, ChainState::Stopped);
    assert_eq!(
        refusal(&mut db, root),
        (
            Some(3),
            Some("tick:3;unread:57014".into()),
            Some("capture_retry: SQLSTATE 57014; attempt:1".into()),
        )
    );
    // 2. After the old retry window elapses, math_tick drops below tail.tick
    //    and times out. Must open a new placeholder chain instead of
    //    overwriting root.refused_order_key with a lower tick.
    age_retry(&mut db, root, 61);
    db.slow_tick(1, 1, 30.0);
    let r = pass(&db, &s);
    let first_retry = deferred(&r);
    let retry_root = first_retry.root_job_id;
    assert_ne!(retry_root, root, "must not overwrite stopped chain {root}");
    assert_eq!(first_retry.math_tick, 1);
    assert_eq!(
        first_retry.reason,
        "capture_retry: SQLSTATE 57014; attempt:1"
    );
    assert_eq!(
        db.refused(root),
        Some(3),
        "stopped chain's consumed refusal must stay untouched"
    );
    // 3. Immediate retries must wait without touching math_main, and repeated
    //    timeouts must back off 1 -> 2 -> 4 -> 8 -> 15 -> 15 min on retry_root,
    //    reporting SQLSTATE 57014 each time.
    for (attempt, wait) in [(1, 60), (2, 120), (3, 240), (4, 480), (5, 900), (6, 900)] {
        let before = Instant::now();
        for _ in 0..3 {
            let idle = pass(&db, &s);
            assert!(
                idle.acted.iter().all(|a| a.kind != MathKind::Pca),
                "immediate pass must wait during backoff (attempt {attempt}): {idle:?}"
            );
            assert_eq!(idle.database, None);
        }
        assert!(
            before.elapsed() < Duration::from_secs(1),
            "waiting passes must not hit the 2s capture timeout"
        );
        age_retry(&mut db, retry_root, wait - 1);
        let before = Instant::now();
        assert!(pass(&db, &s).acted.iter().all(|a| a.kind != MathKind::Pca));
        assert!(before.elapsed() < Duration::from_secs(1));
        age_retry(&mut db, retry_root, wait + 1);
        let r = pass(&db, &s);
        let next = deferred(&r);
        assert_eq!(next.root_job_id, retry_root);
        assert_eq!(next.math_tick, 1);
        assert_eq!(
            next.reason,
            format!("capture_retry: SQLSTATE 57014; attempt:{}", attempt + 1)
        );
    }
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE kind='math_pca'"),
        2
    );
    // 4. Built::admit surfaces the timeout as a database error (triggering Trouble).
    age_retry(&mut db, retry_root, 901);
    let mut worker = db.worker(fixed_steps());
    let mut program = Built::with(fixed_steps, Some(s.clone()));
    let mut pace = Pace::none();
    let err = program.admit(&mut worker, &mut pace).unwrap_err();
    assert!(
        err.to_string().contains("SQLSTATE 57014"),
        "Built::admit must report the database timeout: {err:#}"
    );
    // 5. Once healthy and past the backoff, tick 1 recovers cleanly.
    db.tick(1, 1);
    age_retry(&mut db, retry_root, 901);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    assert_eq!(a.math_tick, 1);
    assert_ne!(a.root_job_id, root);
    assert_ne!(a.root_job_id, retry_root);
    finish(&db, &[]);
    assert!(
        store::result(&mut db.login(), ENV, a.job_id)
            .unwrap()
            .is_some()
    );
    db.assert_no_orphan();
}

#[test]
fn a_lower_tick_matching_a_prior_timeout_still_backs_off_and_recovers() {
    // Case A: consumed retry at tick 2, chain dies at tick 3, then tick drops
    // back to 2 (matching the stopped chain's own refused_order_key/source_id)
    // and times out.
    {
        let mut db = Db::new();
        db.slow_documents();
        let s = settings(&[1]);
        db.tick(1, 1);
        let first = the_one(&pass(&db, &s), MathKind::Pca);
        finish(&db, &[]);
        db.slow_tick(1, 2, 30.0);
        let root = deferred(&pass(&db, &s)).root_job_id;
        assert_eq!(root, first.root_job_id);
        db.tick(1, 2);
        age_retry(&mut db, root, 61);
        assert_eq!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, root);
        finish(&db, &[]);
        db.tick(1, 3);
        assert_eq!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, root);
        finish(&db, &[MathKind::Pca]);
        assert_eq!(db.chain(root).state, ChainState::Stopped);
        age_retry(&mut db, root, 61);
        db.slow_tick(1, 2, 30.0);
        let r = pass(&db, &s);
        let retry = deferred(&r);
        let retry_root = retry.root_job_id;
        assert_ne!(retry_root, root);
        assert_eq!(retry.reason, "capture_retry: SQLSTATE 57014; attempt:1");
        let before = Instant::now();
        assert!(pass(&db, &s).acted.iter().all(|a| a.kind != MathKind::Pca));
        assert!(before.elapsed() < Duration::from_secs(1));
        age_retry(&mut db, retry_root, 61);
        let r2 = pass(&db, &s);
        let retry2 = deferred(&r2);
        assert_eq!(retry2.root_job_id, retry_root);
        assert_eq!(retry2.reason, "capture_retry: SQLSTATE 57014; attempt:2");
        db.tick(1, 2);
        age_retry(&mut db, retry_root, 121);
        let a = the_one(&pass(&db, &s), MathKind::Pca);
        assert_eq!(a.math_tick, 2);
        finish(&db, &[]);
        db.assert_no_orphan();
    }

    // Case B: earlier placeholder at tick 1 recovered to active chain C2 at
    // tick 1 -> tick 2, then tick drops back to 1 (superseding C2) and times
    // out. The old placeholder must not make the new timeout return Skipped.
    {
        let mut db = Db::new();
        db.slow_documents();
        let s = settings(&[1]);
        db.slow_tick(1, 1, 30.0);
        let old_placeholder = deferred(&pass(&db, &s)).root_job_id;
        db.tick(1, 1);
        age_retry(&mut db, old_placeholder, 61);
        let c2 = the_one(&pass(&db, &s), MathKind::Pca).root_job_id;
        finish(&db, &[]);
        db.tick(1, 2);
        assert_eq!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, c2);
        finish(&db, &[]);
        db.slow_tick(1, 1, 30.0);
        let r = pass(&db, &s);
        let retry = deferred(&r);
        let retry_root = retry.root_job_id;
        assert_ne!(retry_root, old_placeholder);
        assert_ne!(retry_root, c2);
        assert_eq!(retry.reason, "capture_retry: SQLSTATE 57014; attempt:1");
        let before = Instant::now();
        assert!(pass(&db, &s).acted.iter().all(|a| a.kind != MathKind::Pca));
        assert!(before.elapsed() < Duration::from_secs(1));
        age_retry(&mut db, retry_root, 61);
        let r2 = pass(&db, &s);
        let retry2 = deferred(&r2);
        assert_eq!(retry2.root_job_id, retry_root);
        assert_eq!(retry2.reason, "capture_retry: SQLSTATE 57014; attempt:2");
        db.assert_no_orphan();
    }

    // Case C: permanent refusal (capture_too_large) at a lower tick on a
    // stopped chain with a consumed retry marker, including concurrent
    // admitters, records one new stopped chain and never loops.
    {
        let mut db = Db::new();
        db.slow_documents();
        let mut s = settings(&[1]);
        db.tick(1, 2);
        let first = the_one(&pass(&db, &s), MathKind::Pca);
        finish(&db, &[]);
        db.slow_tick(1, 3, 30.0);
        let root = deferred(&pass(&db, &s)).root_job_id;
        assert_eq!(root, first.root_job_id);
        db.tick(1, 3);
        age_retry(&mut db, root, 61);
        assert_eq!(the_one(&pass(&db, &s), MathKind::Pca).root_job_id, root);
        finish(&db, &[MathKind::Pca]);
        assert_eq!(db.chain(root).state, ChainState::Stopped);
        age_retry(&mut db, root, 61);
        db.tick(1, 1);
        s.max_capture_bytes = 16;
        let reports = race(&db, &s, 4);
        assert!(reports.iter().all(|r| r.failed.is_empty()), "{reports:?}");
        let refusals: Vec<_> = reports
            .iter()
            .flat_map(|r| r.acted.iter())
            .filter_map(|a| match &a.outcome {
                Outcome::Refused(x) if x.math_tick == 1 => Some(x),
                _ => None,
            })
            .collect();
        assert_eq!(refusals.len(), 1, "{reports:?}");
        assert_ne!(refusals[0].root_job_id, root);
        assert_eq!(
            db.count("SELECT count(*) FROM math_job_chains WHERE kind='math_pca'"),
            2
        );
        assert!(
            pass(&db, &s).acted.is_empty(),
            "permanent refusal at lower tick must not be retried"
        );
        db.assert_no_orphan();
    }
}

#[test]
fn repeated_capture_timeouts_back_off_durably_and_stop_growing_at_fifteen_minutes() {
    let mut db = Db::new();
    db.slow_documents();
    db.slow_tick(1, 1, 30.0);
    let s = settings(&[1]);
    let r = pass(&db, &s);
    let root = deferred(&r).root_job_id;
    for (attempt, wait) in [(1, 60), (2, 120), (3, 240), (4, 480), (5, 900), (6, 900)] {
        age_retry(&mut db, root, wait - 1);
        let before = Instant::now();
        for _ in 0..3 {
            // Each pass opens a new connection and has no in-memory backoff.
            assert!(pass(&db, &s).acted.iter().all(|a| a.kind != MathKind::Pca));
        }
        assert!(before.elapsed() < Duration::from_secs(1));
        age_retry(&mut db, root, wait + 1);
        let r = pass(&db, &s);
        let retry = deferred(&r);
        assert_eq!(retry.root_job_id, root);
        assert_eq!(
            retry.reason,
            format!("capture_retry: SQLSTATE 57014; attempt:{}", attempt + 1)
        );
    }
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE kind='math_pca'"),
        1
    );
    // A new tick during the outage does not reset the outstanding delay.
    db.tick(1, 2);
    assert!(admitted(&pass(&db, &s), MathKind::Pca).is_empty());
    age_retry(&mut db, root, 901);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    assert!(
        store::result(&mut db.login(), ENV, a.job_id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn an_old_timeout_refusal_recovers_without_a_new_source_update() {
    let mut db = Db::new();
    db.slow_documents();
    db.slow_tick(1, 1, 30.0);
    let s = settings(&[1]);
    let root = deferred(&pass(&db, &s)).root_job_id;
    db.su.execute("UPDATE math_job_chains SET refused_reason='capture_unreadable: SQLSTATE 57014' WHERE root_job_id=$1", &[&root]).unwrap();
    assert_eq!(db.waiting_on_a_refusal(), [(1, 1)]);
    db.tick(1, 1);
    age_retry(&mut db, root, 61);
    let a = the_one(&pass(&db, &s), MathKind::Pca);
    finish(&db, &[]);
    assert!(
        store::result(&mut db.login(), ENV, a.job_id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_narrow_list_completes_while_forty_six_old_jobs_remain_parked() {
    let mut db = Db::new();
    db.conversations(49);
    for zid in 1..=49 {
        db.tick(zid, 1);
    }
    let old: Vec<i32> = (4..=49).collect();
    let old_jobs = admitted(&pass(&db, &settings(&old)), MathKind::Pca);
    assert_eq!(old_jobs.len(), 46);
    let seen: Seen = Arc::default();
    let steps = due::KINDS.into_iter().fold(Steps::new(), |steps, kind| {
        steps.with(Box::new(Fixed {
            kind,
            fail: None,
            seen: seen.clone(),
        }))
    });
    let mut worker = db.worker(steps);
    let listed = settings(&[1, 2, 3]);
    for _ in 0..70 {
        worker.admit(&listed).unwrap();
        worker.pass().unwrap();
    }
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 9);
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|job| (1..=3).contains(&job.zid))
    );
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE state='parked'"),
        46
    );
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state='active'"),
        55
    );
    for job in old_jobs {
        let row = db
            .su
            .query_one(
                "SELECT attempt_count, parked_attempt_count FROM polis_queue_jobs WHERE job_id=$1",
                &[&job.job_id],
            )
            .unwrap();
        assert_eq!((row.get::<_, i32>(0), row.get::<_, i32>(1)), (1, 1));
    }
}

#[test]
fn unlisted_queued_jobs_are_parked_without_computation_or_lost_attempts_then_resume() {
    let mut db = Db::new();
    db.tick(2, 1);
    let other = the_one(&pass(&db, &settings(&[2])), MathKind::Pca);
    let seen: Seen = Arc::default();
    let steps = || {
        due::KINDS.into_iter().fold(Steps::new(), |steps, kind| {
            steps.with(Box::new(Fixed {
                kind,
                fail: None,
                seen: seen.clone(),
            }))
        })
    };
    // More parks than the attempt budget, including a restarted worker and
    // an empty list: the queue must never turn this job dead or cancel it.
    for _ in 0..4 {
        let before_park: f64 = db
            .su
            .query_one("SELECT extract(epoch FROM clock_timestamp())::float8", &[])
            .unwrap()
            .get(0);
        let mut w = db.worker(steps());
        w.admit(&settings(&[])).unwrap();
        assert_eq!(w.pass().unwrap(), Pass::Idle);
        let state: (String, i32) = {
            let row = db.su.query_one("SELECT state,attempt_count-parked_attempt_count FROM polis_queue_jobs WHERE job_id=$1", &[&other.job_id]).unwrap();
            (row.get(0), row.get(1))
        };
        assert_eq!(state, ("parked".into(), 0));
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(db.chain(other.root_job_id).state, ChainState::Active);
        let attempts_before: i32 = db
            .su
            .query_one(
                "SELECT attempt_count FROM polis_queue_jobs WHERE job_id=$1",
                &[&other.job_id],
            )
            .unwrap()
            .get(0);
        let delayed: bool = db.su.query_one(
            "SELECT extract(epoch FROM eligible_at)::float8 >= $2::float8 + 900 FROM polis_queue_jobs WHERE job_id=$1",
            &[&other.job_id, &before_park],
        ).unwrap().get(0);
        assert!(delayed, "parking must retain the full fifteen-minute delay");
        db.su
            .query_one("SELECT public.pq_reap_one($1,$2)", &[&ENV, &other.job_id])
            .unwrap();
        let mut restarted = db.worker(steps());
        restarted.admit(&settings(&[])).unwrap();
        assert_eq!(restarted.pass().unwrap(), Pass::Idle);
        let row = db
            .su
            .query_one(
                "SELECT state, attempt_count FROM polis_queue_jobs WHERE job_id=$1",
                &[&other.job_id],
            )
            .unwrap();
        assert_eq!(row.get::<_, String>(0), "parked");
        assert_eq!(row.get::<_, i32>(1), attempts_before);
        // Production waits for eligible_at; only this test moves its clock.
        db.su
            .execute(
                "UPDATE polis_queue_jobs SET eligible_at=clock_timestamp() WHERE job_id=$1",
                &[&other.job_id],
            )
            .unwrap();
        db.su
            .query_one("SELECT public.pq_reap_one($1,$2)", &[&ENV, &other.job_id])
            .unwrap();
    }
    db.tick(1, 1);
    let listed = the_one(&pass(&db, &settings(&[1])), MathKind::Pca);
    let mut w = db.worker(steps());
    w.admit(&settings(&[1])).unwrap();
    for _ in 0..3 {
        w.pass().unwrap();
    }
    assert!(seen.lock().unwrap().iter().all(|c| c.zid == 1));
    // Let the original jobs become eligible, then widen without advancing
    // either source update.
    for job in [listed.job_id, other.job_id] {
        db.su
            .execute(
                "UPDATE polis_queue_jobs SET eligible_at=clock_timestamp() WHERE job_id=$1",
                &[&job],
            )
            .unwrap();
        db.su
            .query_one("SELECT public.pq_reap_one($1,$2)", &[&ENV, &job])
            .unwrap();
    }
    w.admit(&settings(&[1])).unwrap();
    for _ in 0..3 {
        w.pass().unwrap();
    }
    assert!(
        store::result(&mut db.login(), ENV, listed.job_id)
            .unwrap()
            .is_some()
    );
    assert!(
        store::result(&mut db.login(), ENV, other.job_id)
            .unwrap()
            .is_none()
    );
    db.su
        .execute(
            "UPDATE polis_queue_jobs SET eligible_at=clock_timestamp() WHERE job_id=$1",
            &[&other.job_id],
        )
        .unwrap();
    db.su
        .query_one("SELECT public.pq_reap_one($1,$2)", &[&ENV, &other.job_id])
        .unwrap();
    w.admit(&settings(&[1, 2])).unwrap();
    while let Pass::Ran { .. } = w.pass().unwrap() {}
    assert!(
        store::result(&mut db.login(), ENV, other.job_id)
            .unwrap()
            .is_some()
    );
    assert_eq!(db.chain(other.root_job_id).state, ChainState::Active);
    db.assert_no_orphan();
}

#[test]
fn unlisted_backlog_drains_without_poll_starvation_for_listed_work() {
    // 46 unlisted jobs queued ahead of 3 listed conversations under the
    // production 30-second poll: without draining past unlisted claims in a
    // pass, the worker sleeps 30 s per park and forms a standing wave whenever
    // unlisted > 900 / 30 = 30.
    let mut db = Db::new();
    db.conversations(49);
    let old: Vec<i32> = (4..=49).collect();
    assert_eq!(
        admitted(&pass(&db, &settings(&old)), MathKind::Pca).len(),
        46
    );
    let cfg = db.config(&[("POLIS_JOBS_POLL_SECONDS", "30")]);
    let listed = settings(&[1, 2, 3]);
    let mut program = Built::with(fixed_steps, Some(listed.clone()));
    let su = Mutex::new(db_admin(&db));
    drive(&cfg, &mut program, Duration::from_secs(20), move || {
        let n: i64 = su
            .lock()
            .unwrap()
            .query_one("SELECT count(*) FROM math_job_results", &[])
            .unwrap()
            .get(0);
        n >= 9
    });
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_results WHERE zid BETWEEN 1 AND 3"),
        9,
        "listed conversations starved behind 46 unlisted jobs (parked={})",
        db.count("SELECT count(*) FROM polis_queue_jobs WHERE state='parked'")
    );
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_results WHERE zid > 3"),
        0
    );
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs q              JOIN math_job_admissions a USING(env, job_id)              WHERE a.zid BETWEEN 4 AND 49 AND q.state='parked'                AND q.attempt_count=1 AND q.parked_attempt_count=1"
        ),
        46
    );
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state='active'"),
        55
    );

    // Re-queue all 46 unlisted jobs with eligible_at in the past (the
    // steady-state standing wave) ahead of a new update for listed zid 1.
    db.su
        .execute(
            "UPDATE polis_queue_jobs SET eligible_at=clock_timestamp() - interval '1 second'              WHERE env=$1 AND state='parked'",
            &[&ENV],
        )
        .unwrap();
    db.su
        .query_one(
            "SELECT public.pq_reap($1, NULL, 100, 'math_compute')",
            &[&ENV],
        )
        .unwrap();
    db.tick(1, 2);
    let mut program = Built::with(fixed_steps, Some(listed));
    let su = Mutex::new(db_admin(&db));
    drive(&cfg, &mut program, Duration::from_secs(20), move || {
        let n: i64 = su
            .lock()
            .unwrap()
            .query_one("SELECT count(*) FROM math_job_results", &[])
            .unwrap()
            .get(0);
        n >= 12
    });
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_results WHERE zid BETWEEN 1 AND 3"),
        12
    );
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_results WHERE zid > 3"),
        0
    );
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs q JOIN math_job_admissions a USING(env, job_id) \
             WHERE a.zid BETWEEN 4 AND 49 AND q.state='parked' \
               AND q.attempt_count=2 AND q.parked_attempt_count=2"
        ),
        46
    );

    // A backlog larger than one pass's park budget (80 > 64) still drains
    // across paced batches without sleeping the 30-second idle poll between
    // them.
    let mut wide = Db::new();
    wide.conversations(81);
    let old_wide: Vec<i32> = (2..=81).collect();
    assert_eq!(
        admitted(&pass(&wide, &settings(&old_wide)), MathKind::Pca).len(),
        80
    );
    let cfg = wide.config(&[("POLIS_JOBS_POLL_SECONDS", "30")]);
    let mut program = Built::with(fixed_steps, Some(settings(&[1])));
    let su = Mutex::new(db_admin(&wide));
    drive(&cfg, &mut program, Duration::from_secs(20), move || {
        let n: i64 = su
            .lock()
            .unwrap()
            .query_one("SELECT count(*) FROM math_job_results", &[])
            .unwrap()
            .get(0);
        n >= 3
    });
    assert_eq!(
        wide.count("SELECT count(*) FROM math_job_results WHERE zid = 1"),
        3,
        "listed conversation starved behind 80 unlisted jobs (parked={})",
        wide.count("SELECT count(*) FROM polis_queue_jobs WHERE state='parked'")
    );
    assert_eq!(
        wide.count("SELECT count(*) FROM math_job_results WHERE zid > 1"),
        0
    );
    assert_eq!(
        wide.count("SELECT count(*) FROM polis_queue_jobs WHERE state='parked'"),
        80
    );
}

#[test]
fn a_lost_connection_is_not_a_refusal() {
    let mut db = Db::new();
    db.slow_documents();
    let s = settings(&[1, 2]);
    db.slow_tick(1, 1, 1.5);
    db.slow_tick(2, 1, 1.5);
    // The server ends the session while it reads the first document.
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
    let r = admission::pass(&mut db.login(), &s).unwrap();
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
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 0);
    // Nor is a wait for a lock (a migration's) that ran out.
    let mut c = db.login();
    let due = due::due(&mut c, &s).unwrap().due;
    let mut migration = db_admin(&db);
    let mut held = migration.transaction().unwrap();
    held.batch_execute("LOCK TABLE math_main_rows IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let e = admission::act(&mut c, &s, &due[0]).unwrap_err();
    assert_eq!(
        polis_queue_adapter::math::of_the_server(&e).as_deref(),
        Some("SQLSTATE 55P03"),
        "{e:#}"
    );
    held.rollback().unwrap();
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 0);
    // The same updates are admitted at the next pass.
    let r = pass(&db, &s);
    assert_eq!(admitted(&r, MathKind::Pca).len(), 2, "{r:?}");
}

fn db_admin(db: &Db) -> Client {
    Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap()
}

/// Runs the worker's own loop over `program` until `done` or `limit`;
/// returns how long it ran.
fn drive(
    cfg: &config::Config,
    program: &mut dyn Program,
    limit: Duration,
    done: impl Fn() -> bool + Send + Sync + 'static,
) -> Duration {
    let mut worker = math::start(cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
    let started = Instant::now();
    let stop: Stop = Arc::new(move || started.elapsed() > limit || done());
    assert_eq!(math::drive(cfg, &mut worker, program, &stop), 0);
    started.elapsed()
}

fn fixed_steps() -> Steps {
    due::KINDS.into_iter().fold(Steps::new(), |steps, kind| {
        steps.with(Box::new(Fixed {
            kind,
            fail: None,
            seen: Seen::default(),
        }))
    })
}

#[test]
fn the_loop_waits_in_proportion_to_its_reads() {
    // Ten conversations, each with a document that takes 100 ms to fetch, all
    // due at once: the worker's first pass over its list.
    const DOCUMENTS: i32 = 10;
    const FETCH: f64 = 0.1;
    for (pace, most) in [("3", 0.25), ("9", 0.10)] {
        let mut db = Db::new();
        db.slow_documents();
        db.su
            .batch_execute(&format!(
                "INSERT INTO conversations(zid,owner,topic)
                 SELECT g,(SELECT max(uid) FROM users),'fixture' FROM generate_series(3,{DOCUMENTS}) g"
            ))
            .unwrap();
        for zid in 1..=DOCUMENTS {
            db.slow_tick(zid, 1, FETCH);
        }
        let zids: Vec<i32> = (1..=DOCUMENTS).collect();
        let cfg = db.config(&[("POLIS_JOBS_DATABASE_PACE", pace)]);
        let mut program = Built::with(fixed_steps, Some(settings(&zids)));
        let url = url_for(&db.name, "postgres");
        let su = Mutex::new(Client::connect(&url, NoTls).unwrap());
        let admitted = move || {
            let n: i64 = su
                .lock()
                .unwrap()
                .query_one("SELECT count(*) FROM math_job_admissions", &[])
                .unwrap()
                .get(0);
            n >= i64::from(DOCUMENTS)
        };
        let took = drive(&cfg, &mut program, Duration::from_secs(60), admitted);
        // The database slept for the fetches; the rest is the worker's wait.
        let busy = f64::from(DOCUMENTS) * FETCH;
        let share = busy / took.as_secs_f64();
        // No lower bound: on a busy machine the worker is lighter still.
        assert!(share <= most * 1.15, "pace {pace}: {share:.3} of {took:?}");
        assert_eq!(db.jobs(MathKind::Pca), i64::from(DOCUMENTS));
    }
}

#[test]
fn a_newly_listed_fifty_conversations_never_make_the_first_pass_a_burst() {
    // A worker that follows two conversations, up to date, is started again
    // with fifty more on its list, each with a document that takes 50 ms to
    // fetch: all fifty are due at once.
    const FOLLOWED: i32 = 2;
    const LISTED: i32 = 52;
    const FETCH: f64 = 0.05;
    let mut db = Db::new();
    db.slow_documents();
    db.su
        .batch_execute(&format!(
            "INSERT INTO conversations(zid,owner,topic)
             SELECT g,(SELECT max(uid) FROM users),'fixture' FROM generate_series(3,{LISTED}) g"
        ))
        .unwrap();
    for zid in 1..=LISTED {
        db.slow_tick(zid, 1, FETCH);
    }
    let followed: Vec<i32> = (1..=FOLLOWED).collect();
    while !pass(&db, &settings(&followed)).acted.is_empty() {
        finish(&db, &[]);
    }
    let all: Vec<i32> = (1..=LISTED).collect();
    let mut program = Built::with(fixed_steps, Some(settings(&all)));
    let su = Mutex::new(db_admin(&db));
    let roots = "SELECT count(*) FROM math_job_chains WHERE kind='math_pca'";
    let cfg = db.config(&[]);
    drive(&cfg, &mut program, Duration::from_secs(60), move || {
        let n: i64 = su.lock().unwrap().query_one(roots, &[]).unwrap().get(0);
        n >= i64::from(LISTED)
    });
    // When each newly listed conversation's chain was made, in order.
    let at: Vec<f64> = db
        .su
        .query(
            "SELECT extract(epoch FROM created_at)::float8 FROM math_job_chains
             WHERE kind='math_pca' AND zid > $1 ORDER BY created_at",
            &[&FOLLOWED],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(at.len() as i32, LISTED - FOLLOWED);
    // After every single one the worker waited three times its own work, so
    // no two come closer than four fetches: in no stretch of the pass, however
    // short, is the database read more than a quarter of the time.
    let gaps: Vec<f64> = at.windows(2).map(|w| w[1] - w[0]).collect();
    let closest = gaps.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(closest >= 4.0 * FETCH * 0.98, "{closest:.3} s: {gaps:?}");
    // Each was taken once, and the two followed before are as they were.
    assert_eq!(db.jobs(MathKind::Pca), i64::from(LISTED));
}

/// A program that counts its passes; each fails while `failing`.
struct Counting {
    passes: Arc<AtomicUsize>,
    failing: Arc<AtomicBool>,
}

impl Program for Counting {
    fn steps(&self) -> Steps {
        fixed_steps()
    }
    fn configure(&mut self, _cfg: &config::Config) -> anyhow::Result<()> {
        Ok(())
    }
    fn admit(&mut self, _worker: &mut Worker, _pace: &mut Pace) -> anyhow::Result<()> {
        self.passes.fetch_add(1, Ordering::Relaxed);
        anyhow::ensure!(
            !self.failing.load(Ordering::Relaxed),
            "too many connections"
        );
        Ok(())
    }
}

#[test]
fn a_worker_asks_once_an_interval_when_idle_and_less_often_while_the_database_fails() {
    let db = Db::new();
    let cfg = db.config(&[("POLIS_JOBS_POLL_SECONDS", "1")]);
    let mut passes = [0; 2];
    for (i, failing) in [false, true].into_iter().enumerate() {
        let mut program = Counting {
            passes: Arc::default(),
            failing: Arc::new(AtomicBool::new(failing)),
        };
        drive(&cfg, &mut program, Duration::from_millis(6_500), || false);
        passes[i] = program.passes.load(Ordering::Relaxed);
    }
    // Every second: at 0 to 6 s. Failing, after 1, 2 and 4 s: at 0, 1 and 3 s.
    assert!((5..=7).contains(&passes[0]), "idle: {passes:?}");
    assert!((2..=3).contains(&passes[1]), "failing: {passes:?}");
}

/// A step whose reads take `seconds` in the database; it writes down when each
/// began.
struct SlowRead {
    seconds: f64,
    began: Arc<Mutex<Vec<Instant>>>,
}

impl Step for SlowRead {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }
    fn read(&self, db: &mut Client, _job: &JobContext) -> Result<math::Read, StepFailure> {
        self.began.lock().unwrap().push(Instant::now());
        db.execute("SELECT pg_sleep($1)", &[&self.seconds]).unwrap();
        Ok(math::Read::nothing())
    }
    fn run(&self, job: &JobContext, _read: math::Read) -> Result<Output, StepFailure> {
        Ok(Output {
            output: job.job_id.to_string().into_bytes(),
            input: None,
            facts: json!({"order_key": job.order_key}),
            code_digest: CODE.into(),
        })
    }
}

/// Queues `n` PCA jobs and runs the loop, whose admission does nothing but
/// fail or not, until each has begun; when the loop started and when each
/// job's reads began.
fn jobs_begin(n: i32, seconds: f64, failing: bool) -> (Instant, Vec<Instant>) {
    let mut db = Db::new();
    let zids = db.conversations(n);
    assert_eq!(
        admitted(&pass(&db, &settings(&zids)), MathKind::Pca).len(),
        n as usize
    );
    let began: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let steps = Steps::new().with(Box::new(SlowRead {
        seconds,
        began: began.clone(),
    }));
    let cfg = db.config(&[("POLIS_JOBS_MATH_KINDS", "math_pca")]);
    let mut worker = math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"));
    let mut program = Counting {
        passes: Arc::default(),
        failing: Arc::new(AtomicBool::new(failing)),
    };
    let started = Instant::now();
    let seen = began.clone();
    let stop: Stop = Arc::new(move || {
        started.elapsed() > Duration::from_secs(60) || seen.lock().unwrap().len() >= n as usize
    });
    assert_eq!(math::drive(&cfg, &mut worker, &mut program, &stop), 0);
    let began = began.lock().unwrap().clone();
    assert_eq!(began.len(), n as usize);
    (started, began)
}

#[test]
fn the_loop_waits_after_each_job_in_proportion_to_its_reads() {
    // Three jobs are ready at once, each with reads of 200 ms.
    const READ: f64 = 0.2;
    let (_, began) = jobs_begin(3, READ, false);
    for two in began.windows(2) {
        let gap = (two[1] - two[0]).as_secs_f64();
        assert!(gap >= 4.0 * READ * 0.98, "{gap:.3} s: {began:?}");
    }
}

#[test]
fn a_failed_admission_is_waited_after_before_a_job_is_taken() {
    // The poll interval is 1 s here: the first wait after a failure.
    let (started, began) = jobs_begin(1, 0.0, true);
    let waited = began[0] - started;
    assert!(waited >= Duration::from_millis(980), "{waited:?}");
}

#[test]
fn the_loop_waits_after_the_reaper_and_its_sweeps() {
    // A sweep that waits a second for a lock: three seconds more before the
    // loop admits anything.
    let db = Db::new();
    let cfg = db.config(&[]);
    let mut other = db_admin(&db);
    let mut program = Counting {
        passes: Arc::default(),
        failing: Arc::default(),
    };
    let mut worker = math::start(&cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
    let passes = program.passes.clone();
    let (locked, ready) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let mut held = other.transaction().unwrap();
        held.batch_execute("LOCK TABLE math_job_chains IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(1_300));
        held.rollback().unwrap();
    });
    ready.recv().unwrap();
    let started = Instant::now();
    let limit = Duration::from_secs(60);
    let stop: Stop =
        Arc::new(move || started.elapsed() > limit || passes.load(Ordering::Relaxed) > 0);
    assert_eq!(math::drive(&cfg, &mut worker, &mut program, &stop), 0);
    let took = started.elapsed();
    holder.join().unwrap();
    assert!(took >= Duration::from_secs(4), "{took:?}");
}

/// Identify a statement by its backend and query start, not by the time
/// between observer samples. Scheduling a sample late cannot split one
/// statement into two and invent a pacing violation (or merge two queries).
fn record_sleep(spans: &mut Vec<(f64, f64)>, last: &mut Option<String>, key: String, now: f64) {
    if last.as_ref() == Some(&key) {
        spans.last_mut().unwrap().1 = now;
    } else {
        spans.push((now, now));
        *last = Some(key);
    }
}

#[test]
fn sleep_observations_follow_statement_identity_across_delayed_samples() {
    let mut spans = vec![];
    let mut last = None;
    record_sleep(&mut spans, &mut last, "first".into(), 0.0);
    record_sleep(&mut spans, &mut last, "first".into(), 0.5);
    assert_eq!(spans, [(0.0, 0.5)]);
    record_sleep(&mut spans, &mut last, "second".into(), 0.6);
    assert_eq!(spans, [(0.0, 0.5), (0.6, 0.6)]);
}

/// Observed spans of each statement sleeping in this database.
fn asleep(url: String, stop: Arc<AtomicBool>) -> Vec<(f64, f64)> {
    let mut su = Client::connect(&url, NoTls).unwrap();
    let started = Instant::now();
    let mut spans = vec![];
    let mut last = None;
    while !stop.load(Ordering::Relaxed) {
        let rows = su
            .query(
                "SELECT pid::text || ':' || query_start::text FROM pg_stat_activity
             WHERE datname=current_database() AND usename=$1
               AND state='active' AND wait_event='PgSleep' ORDER BY query_start, pid",
                &[&LOGIN],
            )
            .unwrap();
        assert!(
            rows.len() <= 1,
            "more than one worker statement is sleeping"
        );
        if let Some(row) = rows.first() {
            record_sleep(
                &mut spans,
                &mut last,
                row.get(0),
                started.elapsed().as_secs_f64(),
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    spans
}

#[test]
fn a_due_query_that_times_out_never_reads_the_list_without_a_wait() {
    // 51 conversations listed on a database so slow that reading the tick of
    // any one of them runs past its 2 s: two statements of 2 s, and the pass
    // ends as the database's failure.
    const LISTED: i32 = 51;
    let mut db = Db::new();
    db.slow_ticks();
    let zids = db.conversations(LISTED);
    db.tick_takes(&zids, 2.5);
    let s = settings(&zids);
    let (mut pace, waits) = recorded();
    let e = admission::pass_paced(&mut db.login(), &s, &mut pace).unwrap_err();
    assert_eq!(
        polis_queue_adapter::math::of_the_database(&e).as_deref(),
        Some("SQLSTATE 57014"),
        "{e:#}"
    );
    assert_eq!(waits.lock().unwrap().len(), 2, "{waits:?}");
    assert!((3.9..8.0).contains(&spent(&waits)), "{waits:?}");
    // The worker's own loop, for half a minute of it.
    const RUN: f64 = 30.0;
    let stop = Arc::new(AtomicBool::new(false));
    let watch = {
        let (url, stop) = (url_for(&db.name, "postgres"), stop.clone());
        std::thread::spawn(move || asleep(url, stop))
    };
    let mut program = Built::with(fixed_steps, Some(s));
    drive(
        &db.config(&[]),
        &mut program,
        Duration::from_secs_f64(RUN),
        || false,
    );
    stop.store(true, Ordering::Relaxed);
    let spans = watch.join().unwrap();
    assert!(spans.len() >= 2, "{spans:?}");
    // Each is one statement: no two ran one after the other.
    assert!(spans.iter().all(|(from, to)| to - from < 3.0), "{spans:?}");
    let busy: f64 = spans.iter().map(|(from, to)| to - from).sum();
    assert!(busy <= RUN / 4.0 + 2.2, "{busy:.1} s of {RUN}: {spans:?}");
    for two in spans.windows(2) {
        let gap = two[1].0 - two[0].1;
        assert!(gap >= 2.0 * f64::from(PACE) * 0.95, "{gap:.2} s: {spans:?}");
    }
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 0);
}

#[test]
fn a_conversation_that_times_out_is_set_aside_and_the_others_go_on() {
    let mut db = Db::new();
    db.slow_ticks();
    let s = settings(&db.conversations(3));
    db.tick_takes(&[2], 2.5);
    let (pace, waits) = recorded();
    let mut pace = pace.with_bounds(PASS_LIMIT, Duration::from_secs(4));
    let mut c = db.login();
    admission::pass_paced(&mut c, &s, &mut pace).unwrap_err();
    // The list, conversation 1, conversation 2.
    assert_eq!(waits.lock().unwrap().len(), 3);
    let two = due::about(MathKind::Pca, 2);
    let failing = [(two.clone(), "SQLSTATE 57014".to_owned())];
    assert!(pace.is_aside(&two));
    assert_eq!(pace.failing(), failing);
    // The next pass does not read it, so it costs nothing.
    waits.lock().unwrap().clear();
    let r = admission::pass_paced(&mut c, &s, &mut pace).unwrap();
    let zids =
        |r: &PassReport| -> Vec<i32> { admitted(r, MathKind::Pca).iter().map(|a| a.zid).collect() };
    assert_eq!(zids(&r), [1, 3], "{r:?}");
    assert!(r.database.is_none() && r.failed.is_empty(), "{r:?}");
    assert!(spent(&waits) < 1.0, "{waits:?}");
    assert_eq!(pace.failing(), failing);
    // After its time it is read again, and is well.
    db.tick_takes(&[2], 0.0);
    std::thread::sleep(Duration::from_secs(4));
    let r = admission::pass_paced(&mut c, &s, &mut pace).unwrap();
    assert_eq!(zids(&r), [2], "{r:?}");
    assert!(pace.failing().is_empty());
}

#[test]
fn one_pass_is_bounded_in_database_time_however_long_the_list() {
    // Each tick takes 0.3 s, so the statement over all of them runs out of
    // its 2 s and each one alone does not.
    let mut db = Db::new();
    db.slow_ticks();
    let zids = db.conversations(8);
    db.tick_takes(&zids, 0.3);
    let s = settings(&zids);
    let (pace, waits) = recorded();
    let mut pace = pace.with_bounds(Duration::from_millis(2_500), FIRST_ASIDE);
    let mut c = db.login();
    let e = admission::pass_paced(&mut c, &s, &mut pace).unwrap_err();
    assert!(e.to_string().starts_with("math_due_slow"), "{e:#}");
    let pieces = waits.lock().unwrap().len();
    assert!((2..=3).contains(&pieces), "{waits:?}");
    // With time enough all are read and admitted, and the pass still says
    // that the database is slow.
    let (mut pace, waits) = recorded();
    let r = admission::pass_paced(&mut c, &s, &mut pace);
    let r = r.unwrap_or_else(|e| panic!("{e:#}: {waits:?}"));
    assert_eq!(r.database.as_deref(), Some("SQLSTATE 57014"), "{r:?}");
    assert_eq!(admitted(&r, MathKind::Pca).len(), zids.len(), "{r:?}");
    assert_eq!(waits.lock().unwrap().len(), 1 + 2 * zids.len());
    // Admissions count too: what a pass leaves, the next one takes.
    let mut db = Db::new();
    db.slow_documents();
    let zids = db.conversations(8);
    for zid in &zids {
        db.slow_tick(*zid, 1, 0.3);
    }
    let s = settings(&zids);
    let mut c = db.login();
    let mut left = zids.len();
    let mut passes = 0;
    while left > 0 {
        let (pace, _) = recorded();
        let mut pace = pace.with_bounds(Duration::from_secs(1), FIRST_ASIDE);
        let r = admission::pass_paced(&mut c, &s, &mut pace).unwrap();
        let n = admitted(&r, MathKind::Pca).len();
        assert!((1..=4).contains(&n), "{r:?}");
        assert!(r.database.is_none() && r.failed.is_empty(), "{r:?}");
        left -= n;
        passes += 1;
    }
    assert!(passes >= 2);
}

#[test]
fn a_sweep_of_ended_chains_ends_at_the_databases_first_failure() {
    // Three ended chains, each with a queued job another session holds: the
    // first cancel waits its lock timeout out, and the others are left for the
    // next tick.
    let mut db = Db::new();
    let s = settings(&db.conversations(3));
    assert_eq!(admitted(&pass(&db, &s), MathKind::Pca).len(), 3);
    db.su
        .execute("UPDATE math_job_chains SET state='superseded'", &[])
        .unwrap();
    let mut w = db.worker(fixed_steps());
    let mut other = db_admin(&db);
    let mut held = other.transaction().unwrap();
    held.execute("SELECT 1 FROM polis_queue_jobs FOR UPDATE", &[])
        .unwrap();
    let started = Instant::now();
    let e = w.sweep_ended_chains().unwrap_err();
    assert_eq!(
        polis_queue_adapter::math::of_the_database(&e).as_deref(),
        Some("SQLSTATE 55P03"),
        "{e:#}"
    );
    assert!(started.elapsed() < Duration::from_secs(15));
    held.rollback().unwrap();
    assert_eq!(w.sweep_ended_chains().unwrap(), 3);
}
