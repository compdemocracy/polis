//! The math worker mode of `polis-jobs` (class `math_compute`, migration
//! 000051) against a throwaway PostgreSQL 17 holding the repository's whole
//! release chain, applied by the migration runner. The worker's login is one
//! role granted both `polis_queue_executor` and `polis_math_worker`, as
//! 000051's own acceptance test grants it. Run with `--features
//! jobs-integration` and `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on
//! a loopback port; see the README).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_queue_adapter::jobs::{
    config::{self, Config, Load},
    journal::Journal,
    math::{
        self, MathKind, Outcome, Pass, Step, StepFailure, Steps,
        store::{self, Admit, AdmitRequest, ChainEnd, ChainKey, JobContext, Output, Stale},
    },
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LOGIN: &str = "polis_math_worker_test";
const EXECUTOR_ONLY: &str = "polis_math_executor_only_test";
const TEMPLATE: &str = "math_release";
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

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The template: the release chain applied by the runner, two conversations,
/// and the two test logins (cluster-wide roles).
fn ensure_template() {
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if *built {
        return;
    }
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {TEMPLATE}"))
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
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{EXECUTOR_ONLY}') THEN
                 CREATE ROLE {EXECUTOR_ONLY} LOGIN; END IF;
             END $$;
             GRANT polis_queue_executor, polis_math_worker TO {LOGIN};
             GRANT polis_queue_executor TO {EXECUTOR_ONLY};"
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
        let name = format!("m_{}", Uuid::new_v4().simple());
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

    fn env_map(
        &self,
        user: &str,
        kinds: &str,
        extra: &[(&str, String)],
    ) -> HashMap<String, String> {
        let mut m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, user)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            ("POLIS_JOBS_MATH_KINDS", kinds.to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        for (k, v) in extra {
            m.insert((*k).to_owned(), v.clone());
        }
        m
    }

    fn config(&self, kinds: &str, extra: &[(&str, String)]) -> Config {
        let m = self.env_map(LOGIN, kinds, extra);
        match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        }
    }

    fn worker(&self, kinds: &str, steps: Steps) -> math::Worker {
        math::start(&self.config(kinds, &[]), steps).unwrap_or_else(|e| panic!("{e:?}"))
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

    fn count(&mut self, sql: &str, args: &[&(dyn postgres::types::ToSql + Sync)]) -> i64 {
        self.scalar(sql, args)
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

fn key(name: &str) -> ChainKey {
    ChainKey::of(name.as_bytes())
}

fn request<'a>(
    kind: MathKind,
    k: &'a ChainKey,
    source: &'a str,
    order: i64,
    manifest: &'a [u8],
    max_attempts: i32,
) -> AdmitRequest<'a> {
    AdmitRequest {
        zid: 1,
        kind,
        chain_key: k,
        source_id: source,
        order_key: order,
        code_digest: CODE,
        priority: 1,
        max_attempts,
        manifest,
        expected_previous: None,
        inputs: &[],
        refused: None,
    }
}

/// The same request, built after the chain's newest job `previous`.
fn after(mut r: AdmitRequest<'_>, previous: Uuid) -> AdmitRequest<'_> {
    r.expected_previous = Some(previous);
    r
}

/// An admission that must not be stale.
fn admit(c: &mut Client, r: &AdmitRequest<'_>) -> store::Admitted {
    match store::admit(c, ENV, r).unwrap() {
        Admit::Admitted(a) => a,
        Admit::Stale(s) => panic!("stale admission: {s:?}"),
    }
}

type Hook = Box<dyn Fn(&JobContext) + Send + Sync>;

/// A step that returns fixed bytes, echoes its manifest as its stored input,
/// and can run a hook (to lose its lease mid-run) or fail.
struct TestStep {
    kind: MathKind,
    output: Vec<u8>,
    during: Option<Hook>,
    fail: Option<StepFailure>,
}

impl TestStep {
    fn fixed(kind: MathKind) -> Box<Self> {
        Box::new(Self {
            kind,
            output: b"fixed output bytes".to_vec(),
            during: None,
            fail: None,
        })
    }
}

impl Step for TestStep {
    fn kind(&self) -> MathKind {
        self.kind
    }

    fn run(
        &self,
        job: &JobContext,
        _read: polis_queue_adapter::jobs::math::Read,
    ) -> Result<Output, StepFailure> {
        if let Some(hook) = &self.during {
            hook(job);
        }
        if let Some(f) = &self.fail {
            return Err(f.clone());
        }
        Ok(Output {
            output: self.output.clone(),
            input: Some(job.manifest().to_vec()),
            facts: json!({"source_id": job.source_id(), "order_key": job.order_key()}),
            code_digest: CODE.into(),
        })
    }
}

#[test]
fn a_job_is_admitted_once_per_root_and_source() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("pca-chain-1");
    let first = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:1;capture:aa", 1, b"m1", 3),
    );
    assert!(first.new);
    assert_eq!(
        first.job_id, first.root_job_id,
        "the first job is its chain's root"
    );
    assert_eq!(first.previous_job_id, None);
    let again = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:1;capture:aa", 1, b"m1", 3),
    );
    assert_eq!(again.job_id, first.job_id);
    assert!(!again.new);
    let second = admit(
        &mut c,
        &after(
            request(MathKind::Pca, &k, "tick:2;capture:bb", 2, b"m2", 3),
            first.job_id,
        ),
    );
    assert!(second.new);
    assert_eq!(second.root_job_id, first.job_id);
    assert_eq!(second.previous_job_id, Some(first.job_id));
    let second_again = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:2;capture:bb", 2, b"m2", 3),
    );
    assert_eq!(second_again.job_id, second.job_id);
    assert!(!second_again.new);
    // The same key under another kind is another chain.
    let other = admit(
        &mut c,
        &request(MathKind::Kmeans, &k, "tick:1;capture:aa", 1, b"m1", 3),
    );
    assert!(other.new && other.job_id == other.root_job_id);
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions", &[]), 3);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains", &[]), 2);
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'",
            &[]
        ),
        3
    );
    // The queue's record of the admission: stage, class, kind, scope and
    // product key math:<job>, request key the SHA-256 of chain key and source.
    let row = db.su.query_one(
        "SELECT q.stage,q.worker_class,d.kind,r.product_key,x.request_key,x.actor_scope,r.input_uri,r.input_sha256
         FROM polis_queue_jobs q JOIN delphi_jobs d USING(env,job_id) JOIN polis_queue_runs r ON r.env=q.env AND r.run_id=q.run_id
         JOIN polis_queue_requests x ON x.env=q.env AND x.job_id=q.job_id WHERE q.env=$1 AND q.job_id=$2",
        &[&ENV, &first.job_id],
    ).unwrap();
    assert_eq!(row.get::<_, String>(0), "math_compute");
    assert_eq!(row.get::<_, String>(1), "math_compute");
    assert_eq!(row.get::<_, String>(2), "math_compute");
    assert_eq!(row.get::<_, String>(3), format!("math:{}", first.job_id));
    assert_eq!(
        row.get::<_, String>(4),
        store::request_key(&k, "tick:1;capture:aa")
    );
    assert_eq!(row.get::<_, String>(5), "math");
    assert_eq!(
        row.get::<_, String>(6),
        format!("math-input:{}", sha_hex(b"m1"))
    );
    assert_eq!(row.get::<_, String>(7), sha_hex(b"m1"));
    let scope_key: String = db.scalar(
        "SELECT scope_key FROM delphi_job_guards WHERE env=$1 AND root_job_id=$2",
        &[&ENV, &first.job_id],
    );
    assert_eq!(scope_key, format!("math:{}", first.job_id));
    // The manifest is stored once, by content, for both chains that named it.
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_inputs WHERE digest=$1",
            &[&sha_hex(b"m1")]
        ),
        1
    );
}

#[test]
fn two_admitters_of_one_update_leave_one_queued_job_and_no_orphan() {
    let mut db = Db::new();
    let k = key("pca-race");
    let mut previous: Option<Uuid> = None;
    for (source, order) in [("tick:7;capture:cc", 7i64), ("tick:8;capture:dd", 8)] {
        let n = 8;
        let barrier = Arc::new(Barrier::new(n));
        let handles: Vec<_> = (0..n)
            .map(|_| {
                let url = url_for(&db.name, LOGIN);
                let barrier = barrier.clone();
                let k = k.clone();
                std::thread::spawn(move || {
                    let mut c = Client::connect(&url, NoTls).unwrap();
                    barrier.wait();
                    let mut r = request(MathKind::Pca, &k, source, order, b"race", 3);
                    r.expected_previous = previous;
                    admit(&mut c, &r)
                })
            })
            .collect();
        let got: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert!(got.iter().all(|a| a.job_id == got[0].job_id), "{got:?}");
        assert_eq!(got.iter().filter(|a| a.new).count(), 1, "{got:?}");
        previous = Some(got[0].job_id);
    }
    // One queue job, one Delphi job record, one run, one scope row per admitted
    // source: every losing admission rolled back with its pd_enqueue.
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'",
            &[]
        ),
        2
    );
    assert_eq!(db.count("SELECT count(*) FROM polis_queue_runs", &[]), 2);
    assert_eq!(
        db.count(
            "SELECT count(*) FROM delphi_jobs WHERE kind='math_compute'",
            &[]
        ),
        2
    );
    assert_eq!(db.count("SELECT count(*) FROM delphi_job_guards", &[]), 2);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_requests", &[]),
        2
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions", &[]), 2);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains", &[]), 1);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_jobs q WHERE NOT EXISTS(SELECT 1 FROM math_job_admissions a WHERE a.env=q.env AND a.job_id=q.job_id)", &[]),
        0,
        "no queue job without its admission"
    );
}

#[test]
fn an_admission_never_lands_in_a_superseded_chain() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("routing-chain");
    let a = admit(
        &mut c,
        &request(MathKind::RoutingWeights, &k, "s1", 1, b"m", 3),
    );
    assert!(
        store::end_chain(
            &mut c,
            ENV,
            a.root_job_id,
            ChainEnd::Superseded,
            "replaced by a new chain"
        )
        .unwrap()
    );
    let b = admit(
        &mut c,
        &request(MathKind::RoutingWeights, &k, "s2", 2, b"m", 3),
    );
    assert!(b.new);
    assert_ne!(b.root_job_id, a.root_job_id, "a new chain");
    assert_eq!(b.previous_job_id, None);
    // A supersede in flight while an admission waits for the chain's lock:
    // the admission reads again and lands in a new chain, never the old one.
    let mut holder = db.login();
    let mut tx = holder.transaction().unwrap();
    assert!(
        store::end_chain(
            &mut tx,
            ENV,
            b.root_job_id,
            ChainEnd::Superseded,
            "superseded mid-admission"
        )
        .unwrap()
    );
    let url = url_for(&db.name, LOGIN);
    let k2 = k.clone();
    let waiter = std::thread::spawn(move || {
        let mut c = Client::connect(&url, NoTls).unwrap();
        admit(
            &mut c,
            &request(MathKind::RoutingWeights, &k2, "s3", 3, b"m", 3),
        )
    });
    std::thread::sleep(Duration::from_millis(700));
    tx.commit().unwrap();
    let late = waiter.join().unwrap();
    assert!(late.new);
    assert_ne!(late.root_job_id, b.root_job_id);
    assert_ne!(late.root_job_id, a.root_job_id);
    for root in [a.root_job_id, b.root_job_id] {
        assert_eq!(
            db.count(
                "SELECT count(*) FROM math_job_admissions WHERE root_job_id=$1",
                &[&root]
            ),
            1
        );
    }
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_chains WHERE state='active'",
            &[]
        ),
        1
    );
}

#[test]
fn the_finish_writes_the_result_and_succeeds_in_one_transaction() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("pca-finish");
    let a = admit(
        &mut c,
        &request(
            MathKind::Pca,
            &k,
            "tick:3;capture:ee",
            3,
            b"admission manifest",
            3,
        ),
    );
    let mut w = db.worker(
        "math_pca",
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert_eq!(db.job_state(a.job_id), "succeeded");
    let r = store::result(&mut c, ENV, a.job_id).unwrap().unwrap();
    assert_eq!(r.output, b"fixed output bytes");
    assert_eq!(r.output_sha256, sha_hex(b"fixed output bytes"));
    assert_eq!((r.order_key, r.root_job_id, r.zid), (3, a.root_job_id, 1));
    assert_eq!(r.chain_key, k);
    assert_eq!(r.code_digest, CODE);
    // The step's facts are stored as it gave them, beside the chain's history
    // for the comparison with Python, which a chain's first result carries
    // from its own facts and tick.
    let mut facts = r.facts.clone();
    let carried = facts.as_object_mut().unwrap().remove("chain_past");
    assert_eq!(
        facts,
        json!({"source_id": "tick:3;capture:ee", "order_key": 3})
    );
    assert_eq!(
        carried,
        Some(json!({
            "updates_since_seed": 0,
            "root_tick": 3,
            "recent": [{
                "root": true,
                "skipped": 0,
                "row_order_differs": false,
                "reseed": null,
                "in_conv": null
            }],
            "comments_at_root": null,
            "in_conv_at_root": null,
            "root_started_from_an_older_update": false
        }))
    );
    // The step was handed the admission manifest, exactly; it stored it as its input.
    assert_eq!(
        r.input_digest.as_deref(),
        Some(sha_hex(b"admission manifest").as_str())
    );
    assert_eq!(
        store::input(&mut c, ENV, 1, &sha_hex(b"admission manifest"))
            .unwrap()
            .unwrap(),
        b"admission manifest"
    );
    assert_eq!(
        store::newest_result(&mut c, ENV, &k).unwrap(),
        Some(a.job_id)
    );
    // One transaction: the result row, the manifest line and the queue's
    // success carry the same transaction id.
    let xids: Vec<String> = db.su.query(
        "SELECT xmin::text FROM math_job_results WHERE job_id=$1
         UNION ALL SELECT xmin::text FROM polis_queue_jobs WHERE job_id=$1
         UNION ALL SELECT l.xmin::text FROM polis_queue_logs l JOIN polis_queue_attempts t ON t.env=l.env AND t.attempt_id=l.attempt_id WHERE t.job_id=$1 AND l.stream='manifest'",
        &[&a.job_id],
    ).unwrap().iter().map(|r| r.get(0)).collect();
    assert_eq!(xids.len(), 3, "{xids:?}");
    assert!(xids.iter().all(|x| *x == xids[0]), "{xids:?}");
    assert_eq!(
        db.count(
            "SELECT count(*) FROM delphi_jobs WHERE job_id=$1 AND status='succeeded'",
            &[&a.job_id]
        ),
        1
    );
    // The job's scope was released after its success.
    assert_eq!(
        db.count(
            "SELECT count(*) FROM delphi_job_guards WHERE root_job_id=$1",
            &[&a.job_id]
        ),
        0
    );
    // A second job of the chain is claimable now its previous succeeded.
    let b = admit(
        &mut c,
        &after(
            request(MathKind::Pca, &k, "tick:4;capture:ff", 4, b"second", 3),
            a.job_id,
        ),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: b.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert_eq!(
        store::newest_result(&mut c, ENV, &k).unwrap(),
        Some(b.job_id)
    );
    assert_eq!(w.pass().unwrap(), Pass::Idle);
}

#[test]
fn a_math_job_finishes_with_an_empty_outputs_manifest() {
    let mut db = Db::new();
    let mut c = db.login();
    let a = admit(
        &mut c,
        &request(
            MathKind::Repness,
            &key("repness"),
            "tick:9;capture:00",
            9,
            b"m",
            3,
        ),
    );
    let mut w = db.worker(
        "math_repness",
        Steps::new().with(TestStep::fixed(MathKind::Repness)),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Succeeded
        }
    );
    let line: String = db.scalar(
        "SELECT l.line FROM polis_queue_logs l JOIN polis_queue_jobs q ON q.env=l.env AND q.terminal_attempt_id=l.attempt_id
         WHERE q.job_id=$1 AND l.stream='manifest'",
        &[&a.job_id],
    );
    let m: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(m["schema"], "polis-jobs.output-manifest/1");
    assert_eq!(m["outputs"], json!([]));
    assert_eq!(m["phase"], "run");
    assert_eq!(m["stage"], "math_compute");
    assert_eq!(m["outcome"], "succeeded");
    assert!(m["inputs"].is_object() && m["models"].is_object() && m["cost"].is_object());
    assert!(m.get("artifacts").is_none());
    assert_eq!(
        m["math_result"]["output_sha256"],
        sha_hex(b"fixed output bytes")
    );
    let (uri, sha): (String, String) = {
        let r = db.su.query_one(
            "SELECT r.expected_output_uri, q.output_sha256 FROM polis_queue_jobs q JOIN polis_queue_runs r ON r.env=q.env AND r.run_id=q.run_id WHERE q.job_id=$1",
            &[&a.job_id],
        ).unwrap();
        (r.get(0), r.get(1))
    };
    assert!(uri.starts_with("file://"), "{uri}");
    assert_eq!(sha, sha_hex(line.as_bytes()));
}

#[test]
fn a_fenced_attempt_writes_no_result() {
    let mut db = Db::new();
    let mut c = db.login();
    let a = admit(
        &mut c,
        &request(
            MathKind::Pca,
            &key("pca-fenced"),
            "tick:5;capture:11",
            5,
            b"m",
            3,
        ),
    );
    // While the step computes, its lease runs out and the reaper takes the job.
    let su_url = url_for(&db.name, "postgres");
    let step = TestStep {
        kind: MathKind::Pca,
        output: b"never stored".to_vec(),
        fail: None,
        during: Some(Box::new(move |job: &JobContext| {
            let mut su = Client::connect(&su_url, NoTls).unwrap();
            su.execute(
                "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE env=$1 AND job_id=$2",
                &[&ENV, &job.job_id()],
            ).unwrap();
            let reaped: Value = su
                .query_one("SELECT public.pq_reap('test',NULL,100,'math_compute')", &[])
                .unwrap()
                .get(0);
            assert_eq!(
                reaped["transitions"].as_array().map(Vec::len),
                Some(1),
                "{reaped}"
            );
        })),
    };
    let mut w = db.worker("math_pca", Steps::new().with(Box::new(step)));
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Fenced
        }
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_results", &[]), 0);
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'",
            &[]
        ),
        0
    );
    assert_eq!(db.job_state(a.job_id), "retry_wait");
    // The input the fenced run would have stored was rolled back with it:
    // only the admission's own manifest and frame are stored.
    assert_eq!(db.count("SELECT count(*) FROM math_job_inputs", &[]), 2);
}

#[test]
fn a_dead_job_stops_its_chain_and_cancels_queued_jobs() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("kmeans-dies");
    let root = admit(
        &mut c,
        &request(MathKind::Kmeans, &k, "tick:1;capture:a", 1, b"m1", 1),
    );
    let next = admit(
        &mut c,
        &after(
            request(MathKind::Kmeans, &k, "tick:2;capture:b", 2, b"m2", 1),
            root.job_id,
        ),
    );
    let third = admit(
        &mut c,
        &after(
            request(MathKind::Kmeans, &k, "tick:3;capture:c", 3, b"m3", 1),
            next.job_id,
        ),
    );
    // Another chain, whose job is not touched.
    let other = admit(
        &mut c,
        &request(
            MathKind::Kmeans,
            &key("kmeans-lives"),
            "tick:1;capture:a",
            1,
            b"m1",
            1,
        ),
    );
    let failing = TestStep {
        kind: MathKind::Kmeans,
        output: vec![],
        during: None,
        fail: Some(StepFailure::retry("math_votes_unreadable")),
    };
    let mut w = db.worker("math_kmeans", Steps::new().with(Box::new(failing)));
    let first = w.pass().unwrap();
    let Pass::Ran { job_id, outcome } = first else {
        panic!("{first:?}")
    };
    assert_eq!(
        outcome,
        Outcome::Failed {
            code: "math_votes_unreadable".into(),
            state: "dead".into()
        }
    );
    let (dead_root, alive_root) = if job_id == root.job_id {
        (root.root_job_id, other.root_job_id)
    } else {
        (other.root_job_id, root.root_job_id)
    };
    let chain = store::chain(&mut c, ENV, dead_root).unwrap().unwrap();
    assert_eq!(chain.state, store::ChainState::Stopped);
    assert_eq!(chain.consecutive_failures, 1);
    assert_eq!(
        chain.last_failure_reason.as_deref(),
        Some("math_votes_unreadable")
    );
    let reason = chain.state_reason.unwrap();
    assert!(
        reason.contains("dead") && reason.contains("math_votes_unreadable"),
        "{reason}"
    );
    // The oldest admitted job is claimed first: the first chain's root.
    assert_eq!(dead_root, root.root_job_id);
    assert_eq!(db.job_state(next.job_id), "cancelled");
    assert_eq!(db.job_state(third.job_id), "cancelled");
    let alive = store::chain(&mut c, ENV, alive_root).unwrap().unwrap();
    assert_eq!(alive.state, store::ChainState::Active);
    // A failure the queue retries leaves the chain active.
    let mut c2 = db.login();
    let retried = admit(
        &mut c2,
        &request(
            MathKind::Kmeans,
            &key("kmeans-retries"),
            "tick:1;capture:a",
            1,
            b"m1",
            3,
        ),
    );
    let failing = TestStep {
        kind: MathKind::Kmeans,
        output: vec![],
        during: None,
        fail: Some(StepFailure::retry("math_step_failed")),
    };
    let mut w2 = db.worker("math_kmeans", Steps::new().with(Box::new(failing)));
    let mut seen_retry = false;
    for _ in 0..3 {
        if let Pass::Ran {
            job_id,
            outcome: Outcome::Failed { state, .. },
        } = w2.pass().unwrap()
            && job_id == retried.job_id
        {
            assert_eq!(state, "retry_wait");
            seen_retry = true;
            break;
        }
    }
    assert!(seen_retry);
    assert_eq!(
        store::chain(&mut c2, ENV, retried.root_job_id)
            .unwrap()
            .unwrap()
            .state,
        store::ChainState::Active
    );
    // Recorded once even when the sweep runs again.
    assert_eq!(w.sweep_dead_chains().unwrap(), 0);
}

#[test]
fn the_math_mode_claims_only_class_math_compute_and_listed_kinds() {
    let mut db = Db::new();
    let mut c = db.login();
    let pca = admit(&mut c, &request(MathKind::Pca, &key("a"), "s", 1, b"m", 3));
    let routing = admit(
        &mut c,
        &request(MathKind::RoutingWeights, &key("b"), "s", 1, b"m", 3),
    );
    let kmeans = admit(
        &mut c,
        &request(MathKind::Kmeans, &key("c"), "s", 1, b"m", 3),
    );
    // A job of another class (Delphi), admitted the way the server admits it.
    let delphi = Uuid::new_v4();
    let reply: Value = c.query_one(
        "SELECT public.pd_enqueue('test',2,'delphi:full:2:','fixture','k',$2,gen_random_uuid(),$1,'frame://inline/x',$2,$2,'img',1::smallint,3,'delphi_full_pipeline',NULL,'scope-delphi-2','{}'::jsonb)",
        &[&delphi, &"a".repeat(64)],
    ).unwrap().get(0);
    assert_eq!(reply["outcome"], "enqueued", "{reply}");
    let mut w = db.worker(
        "math_pca",
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: pca.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    for job in [routing.job_id, kmeans.job_id, delphi] {
        assert_eq!(db.job_state(job), "queued");
    }
    let mut w2 = db.worker(
        "routing_weights,math_kmeans",
        Steps::new()
            .with(TestStep::fixed(MathKind::RoutingWeights))
            .with(TestStep::fixed(MathKind::Kmeans)),
    );
    let mut ran = vec![];
    while let Pass::Ran { job_id, outcome } = w2.pass().unwrap() {
        assert_eq!(outcome, Outcome::Succeeded);
        ran.push(job_id);
    }
    ran.sort();
    let mut want = vec![routing.job_id, kmeans.job_id];
    want.sort();
    assert_eq!(ran, want);
    assert_eq!(
        db.job_state(delphi),
        "queued",
        "a math worker never claims another class"
    );
    // A kind with no step, or a login without the math role, does not start.
    match math::start(
        &db.config("math_pca,math_repness", &[]),
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    ) {
        Err(math::StartError::Config(e)) => assert!(e.contains("math_repness"), "{e}"),
        other => panic!("{:?}", other.err()),
    }
    let m = db.env_map(EXECUTOR_ONLY, "math_pca", &[]);
    let Load::Ready(cfg) = config::load(|k| m.get(k).cloned()).unwrap() else {
        panic!()
    };
    match math::start(&cfg, Steps::new().with(TestStep::fixed(MathKind::Pca))) {
        Err(math::StartError::Config(e)) => assert!(e.starts_with("math_login_boundary"), "{e}"),
        other => panic!("{:?}", other.err()),
    }
}

#[test]
fn the_math_mode_opens_no_journal() {
    let mut db = Db::new();
    let mut c = db.login();
    let a = admit(
        &mut c,
        &request(MathKind::Pca, &key("no-journal"), "s", 1, b"m", 3),
    );
    // A directory nobody may write: the journal and work directories the
    // configuration names under it cannot be created.
    let base = std::env::temp_dir().join(format!("math-ro-{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&base).unwrap();
    let mut perms = std::fs::metadata(&base).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o555);
    std::fs::set_permissions(&base, perms).unwrap();
    let journal = base.join("journal");
    let work = base.join("work");
    assert!(
        Journal::open(&journal).is_err(),
        "the journal directory is not writable"
    );
    let cfg = db.config(
        "math_pca",
        &[
            ("POLIS_JOBS_JOURNAL_DIR", journal.display().to_string()),
            ("POLIS_JOBS_WORK_DIR", work.display().to_string()),
        ],
    );
    let mut w = math::start(&cfg, Steps::new().with(TestStep::fixed(MathKind::Pca)))
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(w.reap().unwrap(), 0);
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert!(!journal.exists() && !work.exists());
    assert_eq!(
        std::fs::read_dir(&base).unwrap().count(),
        0,
        "nothing was written beside them"
    );
    let mut perms = std::fs::metadata(&base).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&base, perms).unwrap();
    std::fs::remove_dir_all(&base).unwrap();
    assert_eq!(db.job_state(a.job_id), "succeeded");
}

#[test]
fn an_admission_naming_a_stale_previous_is_refused_as_stale() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("pca-stale");
    let root = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:6;capture:a", 6, b"m6", 3),
    );
    let seven = admit(
        &mut c,
        &after(
            request(MathKind::Pca, &k, "tick:7;capture:b", 7, b"m7 after 6", 3),
            root.job_id,
        ),
    );
    let now = Stale {
        root_job_id: Some(root.job_id),
        tail_job_id: Some(seven.job_id),
    };
    // A manifest built after tick 6, admitted when tick 7 already follows it.
    let stale = store::admit(
        &mut c,
        ENV,
        &after(
            request(MathKind::Pca, &k, "tick:8;capture:c", 8, b"m8 after 6", 3),
            root.job_id,
        ),
    )
    .unwrap();
    assert_eq!(stale, Admit::Stale(now.clone()));
    // A manifest that starts a new chain, where a chain is active.
    let stale = store::admit(
        &mut c,
        ENV,
        &request(MathKind::Pca, &k, "tick:8;capture:c", 8, b"m8 seed", 3),
    )
    .unwrap();
    assert_eq!(stale, Admit::Stale(now));
    // Nothing of either was written.
    assert_eq!(db.count("SELECT count(*) FROM math_job_admissions", &[]), 2);
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs WHERE stage='math_compute'",
            &[]
        ),
        2
    );
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_inputs WHERE body IN ($1,$2)",
            &[&b"m8 after 6".to_vec(), &b"m8 seed".to_vec()]
        ),
        0
    );
    // Built again after the chain's newest job, it is admitted after it, and
    // its frame names that job.
    let eight = admit(
        &mut c,
        &after(
            request(MathKind::Pca, &k, "tick:8;capture:c", 8, b"m8 after 7", 3),
            seven.job_id,
        ),
    );
    assert!(eight.new);
    assert_eq!(eight.previous_job_id, Some(seven.job_id));
    let frame: Vec<u8> = db.scalar(
        "SELECT i.body FROM polis_queue_jobs q JOIN polis_queue_runs r ON r.env=q.env AND r.run_id=q.run_id
         JOIN math_job_inputs i ON i.env=q.env AND i.digest=r.config_sha256 WHERE q.env=$1 AND q.job_id=$2",
        &[&ENV, &eight.job_id],
    );
    let frame: Value = serde_json::from_slice(&frame).unwrap();
    assert_eq!(frame["previous_job_id"], json!(seven.job_id.to_string()));
    // A continuation whose chain ended before it was admitted.
    assert!(
        store::end_chain(
            &mut c,
            ENV,
            root.job_id,
            ChainEnd::Superseded,
            "a new chain replaces it"
        )
        .unwrap()
    );
    let stale = store::admit(
        &mut c,
        ENV,
        &after(
            request(MathKind::Pca, &k, "tick:9;capture:d", 9, b"m9 after 8", 3),
            eight.job_id,
        ),
    )
    .unwrap();
    assert_eq!(
        stale,
        Admit::Stale(Stale {
            root_job_id: None,
            tail_job_id: None
        })
    );
    let nine = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:9;capture:d", 9, b"m9 seed", 3),
    );
    assert!(nine.new && nine.job_id == nine.root_job_id && nine.previous_job_id.is_none());
    // Different updates built after the same job, admitted at once: one is
    // admitted after it, every other one is stale and names that one.
    let n = 6;
    let barrier = Arc::new(Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let url = url_for(&db.name, LOGIN);
            let barrier = barrier.clone();
            let k = k.clone();
            let previous = nine.job_id;
            std::thread::spawn(move || {
                let mut c = Client::connect(&url, NoTls).unwrap();
                let source = format!("tick:{};capture:e{i}", 10 + i);
                barrier.wait();
                store::admit(
                    &mut c,
                    ENV,
                    &after(
                        request(MathKind::Pca, &k, &source, 10 + i as i64, b"race", 3),
                        previous,
                    ),
                )
                .unwrap()
            })
        })
        .collect();
    let got: Vec<Admit> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let admitted: Vec<_> = got.iter().cloned().filter_map(Admit::admitted).collect();
    assert_eq!(admitted.len(), 1, "{got:?}");
    assert!(admitted[0].new && admitted[0].previous_job_id == Some(nine.job_id));
    for a in &got {
        if let Admit::Stale(s) = a {
            assert_eq!(
                s,
                &Stale {
                    root_job_id: Some(nine.job_id),
                    tail_job_id: Some(admitted[0].job_id)
                }
            );
        }
    }
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_admissions WHERE root_job_id=$1",
            &[&nine.job_id]
        ),
        2
    );
}

#[test]
fn a_job_whose_frame_and_admission_disagree_is_refused_at_run_time() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("pca-forged");
    let a = admit(
        &mut c,
        &request(MathKind::Pca, &k, "tick:1;capture:a", 1, b"m1", 3),
    );
    let b = admit(
        &mut c,
        &after(
            request(MathKind::Pca, &k, "tick:2;capture:b", 2, b"m2", 3),
            a.job_id,
        ),
    );
    // Point b's run at a stored frame that names another previous job.
    let (run, frame_sha): (Uuid, String) = {
        let r = db
            .su
            .query_one(
                "SELECT r.run_id, r.config_sha256 FROM polis_queue_jobs q JOIN polis_queue_runs r
                 ON r.env=q.env AND r.run_id=q.run_id WHERE q.env=$1 AND q.job_id=$2",
                &[&ENV, &b.job_id],
            )
            .unwrap();
        (r.get(0), r.get(1))
    };
    let body: Vec<u8> = db.scalar(
        "SELECT body FROM math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
        &[&ENV, &frame_sha],
    );
    let mut frame: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(frame["previous_job_id"], json!(a.job_id.to_string()));
    frame["previous_job_id"] = json!(Uuid::new_v4().to_string());
    let forged = serde_json::to_vec(&frame).unwrap();
    let forged_sha = sha_hex(&forged);
    db.su
        .execute(
            "INSERT INTO math_job_inputs(env,zid,digest,body) VALUES($1,1,$2,$3)",
            &[&ENV, &forged_sha, &forged],
        )
        .unwrap();
    db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    db.su
        .execute(
            "UPDATE polis_queue_runs SET config_sha256=$1 WHERE env=$2 AND run_id=$3",
            &[&forged_sha, &ENV, &run],
        )
        .unwrap();
    db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
    let mut w = db.worker(
        "math_pca",
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: b.job_id,
            outcome: Outcome::Failed {
                code: "math_admission_frame_mismatch".into(),
                state: "dead".into()
            }
        }
    );
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_results WHERE job_id=$1",
            &[&b.job_id]
        ),
        0
    );
    let chain = store::chain(&mut db.login(), ENV, a.root_job_id)
        .unwrap()
        .unwrap();
    assert_eq!(chain.state, store::ChainState::Stopped);
    assert_eq!(
        chain.last_failure_reason.as_deref(),
        Some("math_admission_frame_mismatch")
    );
}

#[test]
fn queued_jobs_of_an_ended_chain_are_cancelled_by_the_next_sweep() {
    let mut db = Db::new();
    let mut c = db.login();
    let k = key("kmeans-ended");
    let root = admit(
        &mut c,
        &request(MathKind::Kmeans, &k, "tick:1;capture:a", 1, b"m1", 3),
    );
    let second = admit(
        &mut c,
        &after(
            request(MathKind::Kmeans, &k, "tick:2;capture:b", 2, b"m2", 3),
            root.job_id,
        ),
    );
    let third = admit(
        &mut c,
        &after(
            request(MathKind::Kmeans, &k, "tick:3;capture:c", 3, b"m3", 3),
            second.job_id,
        ),
    );
    let jobs = vec![root.job_id, second.job_id, third.job_id];
    // The chain's end committed, and the process that ended it stopped before
    // it cancelled anything.
    assert!(
        store::end_chain(
            &mut c,
            ENV,
            root.root_job_id,
            ChainEnd::Stopped,
            "stopped; the process died before its cancels"
        )
        .unwrap()
    );
    for job in &jobs {
        assert_eq!(db.job_state(*job), "queued");
    }
    let scope_rows = "SELECT count(*) FROM delphi_job_guards WHERE env=$1 AND root_job_id=ANY($2)";
    assert_eq!(db.count(scope_rows, &[&ENV, &jobs]), 3);
    let mut w = db.worker(
        "math_kmeans",
        Steps::new().with(TestStep::fixed(MathKind::Kmeans)),
    );
    // No job of the ended chain is ever claimed.
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    assert_eq!(w.reap().unwrap(), 0);
    for job in &jobs {
        assert_eq!(db.job_state(*job), "cancelled", "{job}");
    }
    assert_eq!(
        db.count(scope_rows, &[&ENV, &jobs]),
        0,
        "their scopes released"
    );
    assert_eq!(w.sweep_ended_chains().unwrap(), 0, "nothing left to cancel");
    assert_eq!(
        store::chain(&mut c, ENV, root.root_job_id)
            .unwrap()
            .unwrap()
            .state,
        store::ChainState::Stopped
    );
}

#[test]
fn a_refused_finish_ends_the_attempt_at_once() {
    let mut db = Db::new();
    let mut c = db.login();
    let a = admit(
        &mut c,
        &request(
            MathKind::Pca,
            &key("pca-refused"),
            "tick:4;capture:a",
            4,
            b"m",
            3,
        ),
    );
    // While the step computes, a line the finish does not write takes the
    // attempt's first manifest slot: the finish's own line is not stored, and
    // the queue refuses the finish (invalid_output).
    let su_url = url_for(&db.name, "postgres");
    let step = TestStep {
        kind: MathKind::Pca,
        output: b"refused output".to_vec(),
        fail: None,
        during: Some(Box::new(move |job: &JobContext| {
            let mut su = Client::connect(&su_url, NoTls).unwrap();
            su.execute(
                "INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line)
                 SELECT env,attempt_id,0,'manifest','{\"schema\":\"not a manifest\"}'
                 FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
                &[&ENV, &job.job_id()],
            )
            .unwrap();
        })),
    };
    let mut w = db.worker("math_pca", Steps::new().with(Box::new(step)));
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Failed {
                code: "math_finish_refused".into(),
                state: "dead".into()
            }
        }
    );
    // Ended now, not at the lease's end: the job is dead and holds no lease.
    assert_eq!(db.job_state(a.job_id), "dead");
    assert_eq!(
        db.count(
            "SELECT count(*) FROM polis_queue_jobs WHERE job_id=$1 AND locked_until IS NOT NULL",
            &[&a.job_id]
        ),
        0
    );
    assert_eq!(db.count("SELECT count(*) FROM math_job_results", &[]), 0);
    assert_eq!(
        store::chain(&mut c, ENV, a.root_job_id)
            .unwrap()
            .unwrap()
            .state,
        store::ChainState::Stopped
    );
}

#[test]
fn a_step_past_its_maximum_ends_its_attempt_and_the_worker_moves_on() {
    let mut db = Db::new();
    let mut c = db.login();
    let release = Arc::new(AtomicBool::new(false));
    let held = release.clone();
    let step = TestStep {
        kind: MathKind::Pca,
        output: b"late output".to_vec(),
        fail: None,
        // The job admitted for source "hangs" never returns until released.
        during: Some(Box::new(move |job: &JobContext| {
            if job.source_id() == "hangs" {
                let t = Instant::now();
                while !held.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(120) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        })),
    };
    let hung = admit(
        &mut c,
        &request(MathKind::Pca, &key("pca-hangs"), "hangs", 1, b"m", 1),
    );
    let cfg = db.config(
        "math_pca",
        &[("POLIS_JOBS_MATH_STEP_MAX_SECONDS", "math_pca=2".into())],
    );
    let mut w =
        math::start(&cfg, Steps::new().with(Box::new(step))).unwrap_or_else(|e| panic!("{e:?}"));
    let t = Instant::now();
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: hung.job_id,
            outcome: Outcome::Failed {
                code: "math_step_timed_out".into(),
                state: "dead".into()
            }
        }
    );
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(2) && took < Duration::from_secs(20),
        "{took:?}"
    );
    assert_eq!(w.abandoned_steps(), 1);
    assert_eq!(db.job_state(hung.job_id), "dead");
    assert_eq!(
        store::chain(&mut c, ENV, hung.root_job_id)
            .unwrap()
            .unwrap()
            .state,
        store::ChainState::Stopped
    );
    // The worker goes on: the next job runs.
    let next = admit(
        &mut c,
        &request(MathKind::Pca, &key("pca-after"), "runs", 1, b"m", 1),
    );
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: next.job_id,
            outcome: Outcome::Succeeded
        }
    );
    // The step left behind returns later; nothing of it is stored.
    release.store(true, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        db.count(
            "SELECT count(*) FROM math_job_results WHERE job_id=$1",
            &[&hung.job_id]
        ),
        0
    );
}

#[test]
fn a_statement_outside_a_transaction_on_the_math_connection_gives_up_at_its_lock_timeout() {
    let db = Db::new();
    let mut c = db.login();
    let a = admit(
        &mut c,
        &request(MathKind::Pca, &key("pca-locked"), "s", 1, b"m", 3),
    );
    let mut w = db.worker(
        "math_pca",
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    );
    // Another session holds the chain's row; ending the chain (an autocommit
    // UPDATE on the math connection) waits for it only as long as the
    // session's lock timeout.
    let mut holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let mut tx = holder.transaction().unwrap();
    tx.query(
        "SELECT 1 FROM math_job_chains WHERE env=$1 AND root_job_id=$2 FOR UPDATE",
        &[&ENV, &a.root_job_id],
    )
    .unwrap();
    let t = Instant::now();
    let e = w
        .end_chain(a.root_job_id, ChainEnd::Stopped, "held")
        .unwrap_err();
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(25),
        "{took:?}"
    );
    assert_eq!(
        e.downcast_ref::<postgres::Error>()
            .and_then(postgres::Error::code),
        Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE),
        "{e:#}"
    );
    tx.rollback().unwrap();
    // The connection is still the worker's, and the statement goes through.
    assert!(
        w.end_chain(a.root_job_id, ChainEnd::Stopped, "released")
            .unwrap()
    );
}

#[test]
fn a_connection_ended_by_the_server_is_reconnected_and_the_worker_goes_on() {
    let mut db = Db::new();
    let mut w = db.worker(
        "math_pca",
        Steps::new().with(TestStep::fixed(MathKind::Pca)),
    );
    // Both of the worker's connections are open: the queue's and the math
    // tables'.
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    assert_eq!(w.reap().unwrap(), 0);
    let a = {
        let mut c = db.login();
        admit(
            &mut c,
            &request(MathKind::Pca, &key("pca-reconnect"), "s", 1, b"m", 3),
        )
    };
    // The server ends every session of the worker's login, as its
    // idle-in-transaction timeout, a restart or a failover does.
    let name = db.name.clone();
    let ended: i64 = db.scalar(
        "SELECT count(*) FROM (SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname=$1 AND usename=$2) t",
        &[&name, &LOGIN],
    );
    assert!(ended >= 2, "{ended}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        w.pass().unwrap(),
        Pass::Ran {
            job_id: a.job_id,
            outcome: Outcome::Succeeded
        }
    );
    assert_eq!(w.reap().unwrap(), 0);
    assert_eq!(db.job_state(a.job_id), "succeeded");
}

#[test]
fn built_in_failure_survives_a_rejected_chain_reason() {
    use math::Program;
    let mut db = Db::new();
    let mut c = db.login();
    let job = admit(
        &mut c,
        &request(MathKind::Pca, &key("bad-manifest"), "tick:1", 1, b"?", 3),
    );
    let program = math::Built::with(Steps::built, None);
    let mut worker = db.worker("math_pca", program.steps());
    db.su
        .execute(
            "UPDATE math_job_chains SET consecutive_failures=2147483647 WHERE root_job_id=$1",
            &[&job.root_job_id],
        )
        .unwrap();
    let pass = worker.pass();
    assert_eq!(db.job_state(job.job_id), "dead");
    assert_eq!(
        pass.unwrap(),
        Pass::Ran {
            job_id: job.job_id,
            outcome: Outcome::Failed {
                state: "dead".into(),
                code: "math_manifest_unreadable".into()
            },
        }
    );
    let chain = store::chain(&mut c, ENV, job.root_job_id).unwrap().unwrap();
    assert_eq!(chain.state, store::ChainState::Stopped);
    assert_eq!(chain.consecutive_failures, i32::MAX);
    assert_eq!(chain.last_failure_reason, None);
}

#[test]
fn built_in_failure_after_a_fence_records_the_local_reason() {
    use math::Program;
    let mut db = Db::new();
    let mut c = db.login();
    let job = admit(
        &mut c,
        &request(MathKind::Kmeans, &key("late-context"), "tick:1", 1, b"m", 3),
    );
    let program = math::Built::with(Steps::built, None);
    let mut worker = db.worker("math_kmeans", program.steps());
    let lease = worker.claim().unwrap().unwrap();
    db.su.execute(
        "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE job_id=$1",
        &[&job.job_id],
    ).unwrap();
    db.su
        .query_one("SELECT public.pq_reap('test',NULL,100,'math_compute')", &[])
        .unwrap();
    // The former owner's frame is refused before a context can be decoded.
    db.su
        .execute(
            "UPDATE math_job_admissions SET source_id='different' WHERE job_id=$1",
            &[&job.job_id],
        )
        .unwrap();
    let code = "math_admission_frame_mismatch";
    assert_eq!(
        worker.run_claimed(&lease).unwrap(),
        Outcome::Failed {
            state: "retry_wait".into(),
            code: code.into(),
        }
    );
    assert_eq!(db.job_state(job.job_id), "retry_wait");
    assert!(db.scalar::<bool>(
        "SELECT error_code='lease_expired' AND process_exit_confirmed_at IS NOT NULL
         FROM polis_queue_attempts WHERE attempt_id=$1",
        &[&lease.attempt_id],
    ));
    let chain = store::chain(&mut c, ENV, job.root_job_id).unwrap().unwrap();
    assert_eq!(chain.state, store::ChainState::Active);
    assert_eq!(chain.consecutive_failures, 1);
    assert_eq!(chain.last_failure_reason.as_deref(), Some(code));
}
