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
            self, MathKind, Pass, Step, StepFailure, Steps,
            admission::{self, Acted, Admitted, Manifest, Outcome, PassReport},
            due::{self, End, MathSettings},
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
    sync::{Arc, Barrier, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const LOGIN: &str = "polis_math_chains_test";
const TEMPLATE: &str = "math_chains_release";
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
        Db { name, su }
    }

    /// The worker's own connection.
    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// The math worker mode, running the three kinds with stand-in steps.
    fn worker(&self, steps: Steps) -> math::Worker {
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
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let cfg = match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        };
        math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// Python's update of one conversation under a label, written whole.
    fn math(&mut self, zid: i32, label: &str, tick: i64, modified: i64, data: &Value) {
        self.su
            .execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3,$4,$5,7,$6)
                 ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
                   last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
                   modified=EXCLUDED.modified",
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

    fn run(&self, job: &JobContext) -> Result<Output, StepFailure> {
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
    let r = pass(&db, &s);
    assert!(
        matches!(&r.acted[0].outcome, Outcome::Refused(x) if x.math_tick == 1),
        "{r:?}"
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
