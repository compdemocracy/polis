//! Synchronized two-session PostgreSQL 17 tests for math job finish, cancel,
//! and attempt-ending lock inversions against `math_job_delete` (000051).
//!
//! Runs against a disposable PostgreSQL 17 server with the full released
//! migration chain applied and the least-privilege worker login
//! (`polis_queue_executor` + `polis_math_worker`, verified by
//! `store::check_database`).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_queue_adapter::jobs::{
    config::{self, Load},
    math::{
        self, MathKind, Outcome, Step, StepFailure, Steps,
        store::{
            self, AdmitRequest, Admitted, ChainEnd, ChainKey, Finish, JobContext, Lease, Output,
            prune::{self, CancelOutcome, DeleteOutcome, PruneUnit},
        },
    },
    sha256_hex,
};
use postgres::{Client, IsolationLevel, NoTls};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LOGIN: &str = "polis_math_deadlock_test";
const TEMPLATE: &str = "math_deadlock_release";
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
const PAUSE_KEY: i64 = 791_900_051;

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
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'deadlock fixture' FROM users;",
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
        let name = format!("d_{}", Uuid::new_v4().simple());
        {
            let _serial = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
            let mut tries = 0;
            while let Err(e) =
                admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
            {
                tries += 1;
                assert!(tries < 100, "{e}");
                thread::sleep(Duration::from_millis(50));
            }
        }
        let su = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        Self { name, su }
    }

    fn worker(&self) -> Client {
        let mut c = Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap();
        c.batch_execute(
            "SET statement_timeout='30s'; SET lock_timeout='5s'; \
             SET idle_in_transaction_session_timeout='30s'; SET TimeZone='UTC'",
        )
        .unwrap();
        c
    }

    fn math_worker(&self, steps: Steps) -> math::Worker {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            ("POLIS_JOBS_MATH_KINDS", "math_pca".to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let cfg = match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            other => panic!("{other:?}"),
        };
        math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn install_deadlock_timeout_helper(&mut self) {
        self.su
            .batch_execute(&format!(
                "CREATE OR REPLACE FUNCTION public.test_set_deadlock_timeout(ms text) RETURNS void
                 LANGUAGE plpgsql SECURITY DEFINER AS $$
                 BEGIN
                   PERFORM set_config('deadlock_timeout', ms, false);
                 END $$;
                 GRANT EXECUTE ON FUNCTION public.test_set_deadlock_timeout(text) TO {LOGIN};"
            ))
            .unwrap();
    }

    fn install_result_insert_pause(&mut self, key: i64) {
        self.su
            .batch_execute(&format!(
                "CREATE OR REPLACE FUNCTION public.test_pause_after_result_insert() RETURNS trigger
                 LANGUAGE plpgsql SECURITY DEFINER SET lock_timeout='0' AS $$
                 BEGIN
                   PERFORM pg_advisory_xact_lock({key});
                   RETURN NEW;
                 END $$;
                 DROP TRIGGER IF EXISTS test_pause_after_result_insert ON public.math_job_results;
                 CREATE TRIGGER test_pause_after_result_insert
                 AFTER INSERT ON public.math_job_results
                 FOR EACH ROW EXECUTE FUNCTION public.test_pause_after_result_insert();"
            ))
            .unwrap();
    }

    fn drop_result_insert_pause(&mut self) {
        self.su
            .batch_execute(
                "DROP TRIGGER IF EXISTS test_pause_after_result_insert ON public.math_job_results;",
            )
            .unwrap();
    }

    fn wait_blocked(&mut self, blocked_pid: i32, blocker_pid: i32, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            let yes: bool = self
                .su
                .query_one(
                    "SELECT $2 = ANY(pg_blocking_pids($1))",
                    &[&blocked_pid, &blocker_pid],
                )
                .unwrap()
                .get(0);
            if yes {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn deadlocks(&mut self) -> i64 {
        self.su
            .query_one(
                "SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()",
                &[],
            )
            .unwrap()
            .get(0)
    }

    fn wait_deadlocks_at_least(&mut self, expected: i64, limit: Duration) -> i64 {
        let until = Instant::now() + limit;
        loop {
            let count = self.deadlocks();
            if count >= expected || Instant::now() >= until {
                return count;
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn count(&mut self, sql: &str, params: &[&(dyn postgres::types::ToSql + Sync)]) -> i64 {
        self.su.query_one(sql, params).unwrap().get(0)
    }

    fn assert_job_gone(&mut self, job: Uuid) {
        assert_eq!(
            self.count(
                "SELECT count(*) FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
                &[&ENV, &job]
            ),
            0
        );
        assert_eq!(
            self.count(
                "SELECT count(*) FROM public.math_job_admissions WHERE env=$1 AND job_id=$2",
                &[&ENV, &job]
            ),
            0
        );
        assert_eq!(
            self.count(
                "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND job_id=$2",
                &[&ENV, &job]
            ),
            0
        );
        assert_eq!(
            self.count(
                "SELECT count(*) FROM public.polis_queue_attempts WHERE env=$1 AND job_id=$2",
                &[&ENV, &job]
            ),
            0
        );
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.su.batch_execute("SELECT 1");
        let name = self.name.clone();
        if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
            let _ = admin.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"));
        }
    }
}

fn admit_pca(db: &mut Client, key: &ChainKey, tick: i64, previous: Option<Uuid>) -> Admitted {
    let manifest = format!("{{\"tick\":{tick}}}").into_bytes();
    let source = format!("tick:{tick};capture:{}", sha256_hex(&manifest));
    let req = AdmitRequest {
        zid: 1,
        kind: MathKind::Pca,
        chain_key: key,
        source_id: &source,
        order_key: tick,
        code_digest: CODE,
        priority: 1,
        max_attempts: 1,
        manifest: &manifest,
        expected_previous: previous,
        inputs: &[],
        refused: None,
    };
    store::admit(db, ENV, &req).unwrap().admitted().unwrap()
}

fn claim_one(db: &mut Client) -> (Lease, JobContext) {
    let owner = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    let kinds: &[&str] = &["math_pca"];
    let reply: Value = db
        .query_one(
            "SELECT public.pq_claim($1::text,1::smallint,$2::uuid,$3::uuid,30,'math_compute',$4::text[])",
            &[&ENV, &owner, &attempt, &kinds],
        )
        .unwrap()
        .get(0);
    assert_eq!(reply["outcome"], "owned", "{reply}");
    let lease = Lease::of_claim(&reply, owner).unwrap();
    let ctx = store::job_context(db, &lease).unwrap().unwrap();
    (lease, ctx)
}

fn finish_ok(db: &mut Client, lease: &Lease, ctx: &JobContext, bytes: &[u8]) -> String {
    let out = Output {
        output: bytes.to_vec(),
        input: Some(format!("run-record-{}", ctx.order_key()).into_bytes()),
        facts: json!({"tick": ctx.order_key()}),
        code_digest: CODE.into(),
    };
    match store::finish(db, lease, ctx, &out).unwrap() {
        Finish::Succeeded { output_sha256 } => output_sha256,
        other => panic!("expected Succeeded, got {other:?}"),
    }
}

fn reap_dead(db: &mut Db, job: Uuid) {
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs SET attempt_count=max_attempts, \
             locked_until=clock_timestamp()-interval '1 minute' WHERE env=$1 AND job_id=$2",
            &[&ENV, &job],
        )
        .unwrap();
    let mut w = db.worker();
    let reaped: Value = w
        .query_one(
            "SELECT public.pq_reap_one($1::text,$2::uuid)",
            &[&ENV, &job],
        )
        .unwrap()
        .get(0);
    assert_eq!(reaped["state"], "dead", "{reaped}");
}

type DuringHook = Box<dyn Fn(&JobContext) + Send + Sync>;

struct FixedStep {
    output: Vec<u8>,
    fail: Option<StepFailure>,
    during: Option<DuringHook>,
}

impl Step for FixedStep {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }

    fn run(&self, job: &JobContext, _read: math::Read) -> std::result::Result<Output, StepFailure> {
        if let Some(during) = &self.during {
            during(job);
        }
        if let Some(fail) = &self.fail {
            return Err(fail.clone());
        }
        Ok(Output {
            output: self.output.clone(),
            input: Some(b"stale-step-input".to_vec()),
            facts: json!({"step": "fixed"}),
            code_digest: CODE.into(),
        })
    }
}

// ---------------------------------------------------------------------------
// 1. Finish vs Prune: coordinated per-job lock + pre-write lease fencing
// ---------------------------------------------------------------------------

#[test]
fn finish_vs_prune_coordinated_stale_owner_fenced_after_reap() {
    let mut db = Db::new();
    let mut w = db.worker();
    let key = ChainKey::of(b"coord-finish-prune");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    let root_sha = finish_ok(&mut w, &lease1, &ctx1, b"pca-root-1");

    // Case (a): J2 is reaped BEFORE stale owner calls store::finish.
    // Pre-write ownership fencing rejects finish before any INSERT, so the
    // AFTER INSERT trigger on math_job_results never fires.
    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (lease2, ctx2) = claim_one(&mut w);
    reap_dead(&mut db, j2.job_id);
    db.install_result_insert_pause(PAUSE_KEY);
    let mut pause_holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    pause_holder
        .execute("SELECT pg_advisory_lock($1)", &[&PAUSE_KEY])
        .unwrap();

    let stale_out = Output {
        output: b"stale-after-reap".to_vec(),
        input: Some(b"stale-input-a".to_vec()),
        facts: json!({}),
        code_digest: CODE.into(),
    };
    let fin_a = store::finish(&mut w, &lease2, &ctx2, &stale_out).unwrap();
    assert_eq!(fin_a, Finish::Fenced);
    assert_eq!(
        prune::delete_job(&mut w, ENV, j2.job_id).unwrap(),
        DeleteOutcome::Deleted
    );
    db.assert_job_gone(j2.job_id);
    assert_eq!(
        store::input(&mut w, ENV, 1, &sha256_hex(b"stale-input-a")).unwrap(),
        None
    );

    // Case (b): Narrow window where J3 WAS running when store::finish passed
    // lease_currently_owned, paused right after INSERT INTO math_job_results
    // (holding FK share lock on math_job_admissions), THEN J3 is reaped dead,
    // and prune::delete_job arrives while store::finish holds lock_job.
    let j3 = admit_pca(&mut w, &key, 3, Some(j1.job_id));
    let (lease3, ctx3) = claim_one(&mut w);
    let holder_pid: i32 = pause_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);

    let (tx_pid_a, rx_pid_a) = mpsc::channel();
    let (tx_pid_b, rx_pid_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let j3_id = j3.job_id;

    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_a.send(pid).unwrap();
        let out = Output {
            output: b"stale-during-finish".to_vec(),
            input: Some(b"stale-input-b".to_vec()),
            facts: json!({}),
            code_digest: CODE.into(),
        };
        store::finish(&mut c, &lease3, &ctx3, &out).unwrap()
    });
    let pid_a = rx_pid_a.recv().unwrap();
    assert!(
        db.wait_blocked(pid_a, holder_pid, Duration::from_secs(5)),
        "store::finish did not pause after INSERT INTO math_job_results"
    );

    // Reap J3 dead while Session A holds math_job_admissions FK key-share.
    reap_dead(&mut db, j3_id);

    // Session B calls coordinated prune::delete_job: waits on lock_job held by
    // Session A instead of taking J -> C -> R -> H and deadlocking.
    let tb = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_b, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_b.send(pid).unwrap();
        prune::delete_job(&mut c, ENV, j3_id).unwrap()
    });
    let pid_b = rx_pid_b.recv().unwrap();
    assert!(
        db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)),
        "prune::delete_job did not serialize behind store::finish on lock_job"
    );

    pause_holder
        .execute("SELECT pg_advisory_unlock($1)", &[&PAUSE_KEY])
        .unwrap();
    assert_eq!(ta.join().unwrap(), Finish::Fenced);
    assert_eq!(tb.join().unwrap(), DeleteOutcome::Deleted);
    db.assert_job_gone(j3_id);
    assert_eq!(
        store::input(&mut w, ENV, 1, &sha256_hex(b"stale-input-b")).unwrap(),
        None
    );

    // Case (c): Pruner enters delete_job FIRST and holds lock_job (paused on
    // math_job_chains FOR SHARE), stale owner calls store::finish, waits on
    // lock_job, then wakes after J4 is deleted -> returns Finish::Fenced
    // cleanly (no 23503 FK error).
    db.drop_result_insert_pause();
    let j4 = admit_pca(&mut w, &key, 4, Some(j1.job_id));
    let (lease4, ctx4) = claim_one(&mut w);
    reap_dead(&mut db, j4.job_id);

    let mut chain_holder = db.worker();
    let ch_pid: i32 = chain_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut ch_tx = chain_holder.transaction().unwrap();
    ch_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_p, rx_p) = mpsc::channel();
    let (tx_f, rx_f) = mpsc::channel();
    let db_p = db.name.clone();
    let db_f = db.name.clone();
    let j4_id = j4.job_id;

    let tp = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_p, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_p.send(pid).unwrap();
        prune::delete_job(&mut c, ENV, j4_id).unwrap()
    });
    let pid_p = rx_p.recv().unwrap();
    assert!(db.wait_blocked(pid_p, ch_pid, Duration::from_secs(5)));

    let tf = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_f, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_f.send(pid).unwrap();
        let out = Output {
            output: b"stale-after-delete".to_vec(),
            input: Some(b"stale-input-c".to_vec()),
            facts: json!({}),
            code_digest: CODE.into(),
        };
        store::finish(&mut c, &lease4, &ctx4, &out).unwrap()
    });
    let pid_f = rx_f.recv().unwrap();
    assert!(
        db.wait_blocked(pid_f, pid_p, Duration::from_secs(5)),
        "store::finish did not wait on lock_job held by delete_job"
    );

    ch_tx.rollback().unwrap();
    assert_eq!(tp.join().unwrap(), DeleteOutcome::Deleted);
    assert_eq!(tf.join().unwrap(), Finish::Fenced);
    db.assert_job_gone(j4_id);

    // Root result and chain state remain intact; zero deadlocks recorded.
    let kept = store::result(&mut w, ENV, j1.job_id).unwrap().unwrap();
    assert_eq!(kept.output_sha256, root_sha);
    let chain = store::chain(&mut w, ENV, j1.root_job_id).unwrap().unwrap();
    assert_eq!(chain.consecutive_failures, 0);
    assert_eq!(chain.last_failure_reason, None);
    assert_eq!(db.deadlocks(), 0);
}

#[test]
fn finish_vs_prune_worker_loop_end_to_end_fenced_without_spurious_failure() {
    let mut db = Db::new();
    let mut w = db.worker();
    let key = ChainKey::of(b"worker-loop-finish-prune");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    let root_sha = finish_ok(&mut w, &lease1, &ctx1, b"root-ok");

    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let db_name = db.name.clone();
    // While the step runs (after job_context succeeded and before store::finish),
    // J2's lease expires, pq_reap_one marks J2 dead, and prune::delete_job removes J2.
    let mut worker = db.math_worker(Steps::new().with(Box::new(FixedStep {
        output: b"stale-worker-output".to_vec(),
        fail: None,
        during: Some(Box::new(move |job: &JobContext| {
            let mut su = Client::connect(&url_for(&db_name, "postgres"), NoTls).unwrap();
            su.execute(
                "UPDATE public.polis_queue_jobs SET attempt_count=max_attempts,                  locked_until=clock_timestamp()-interval '1 minute' WHERE env=$1 AND job_id=$2",
                &[&ENV, &job.job_id()],
            )
            .unwrap();
            let mut c = Client::connect(&url_for(&db_name, LOGIN), NoTls).unwrap();
            let reaped: Value = c
                .query_one(
                    "SELECT public.pq_reap_one($1::text,$2::uuid)",
                    &[&ENV, &job.job_id()],
                )
                .unwrap()
                .get(0);
            assert_eq!(reaped["state"], "dead", "{reaped}");
            assert_eq!(
                prune::delete_job(&mut c, ENV, job.job_id()).unwrap(),
                DeleteOutcome::Deleted
            );
        })),
    })));
    let lease2 = worker.claim().unwrap().unwrap();
    assert_eq!(lease2.job_id, j2.job_id);

    // The former owner finishes its step and enters store::finish: must fence
    // cleanly instead of failing with a 23503 FK error or recording a spurious
    // failure on the chain.
    let outcome = worker.run_claimed(&lease2).unwrap();
    assert_eq!(outcome, Outcome::Fenced);
    db.assert_job_gone(j2.job_id);

    let kept = store::result(&mut w, ENV, j1.job_id).unwrap().unwrap();
    assert_eq!(kept.output_sha256, root_sha);
    let chain = store::chain(&mut w, ENV, j1.root_job_id).unwrap().unwrap();
    assert_eq!(chain.consecutive_failures, 0);
    assert_eq!(chain.last_failure_reason, None);
    assert_eq!(db.deadlocks(), 0);
}

// ---------------------------------------------------------------------------
// 2. Cancel vs Prune: coordinated lock order prevents 40P01
// ---------------------------------------------------------------------------

#[test]
fn cancel_vs_prune_coordinated_no_deadlock_both_paths() {
    let mut db = Db::new();
    let mut w = db.worker();
    let key = ChainKey::of(b"coord-cancel-prune");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    finish_ok(&mut w, &lease1, &ctx1, b"root-1");

    // (a) Stale-version cancel_job_version vs delete_job on already-cancelled J2.
    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    assert!(prune::cancel_job(&mut w, ENV, j2.job_id).unwrap());

    let mut holder = db.worker();
    let holder_pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder_tx = holder.transaction().unwrap();
    holder_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_a, rx_a) = mpsc::channel();
    let (tx_b, rx_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let j2_id = j2.job_id;

    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_a.send(pid).unwrap();
        prune::delete_job(&mut c, ENV, j2_id).unwrap()
    });
    let pid_a = rx_a.recv().unwrap();
    assert!(db.wait_blocked(pid_a, holder_pid, Duration::from_secs(5)));

    let tb = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_b, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_b.send(pid).unwrap();
        prune::cancel_job_version(&mut c, ENV, j2_id, 0).unwrap()
    });
    let pid_b = rx_b.recv().unwrap();
    assert!(
        db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)),
        "cancel_job_version did not wait on lock_job held by delete_job"
    );

    holder_tx.rollback().unwrap();
    assert_eq!(ta.join().unwrap(), DeleteOutcome::Deleted);
    assert_eq!(tb.join().unwrap(), CancelOutcome::Conflict);
    db.assert_job_gone(j2_id);

    // (b) Worker::end_chain (calls Worker::cancel -> prune::cancel_job) vs
    // prune::delete_job on a queued successor J3.
    let j3 = admit_pca(&mut w, &key, 3, Some(j1.job_id));
    let mut worker = db.math_worker(Steps::new().with(Box::new(FixedStep {
        output: vec![],
        fail: None,
        during: None,
    })));
    assert!(
        worker
            .end_chain(j1.root_job_id, ChainEnd::Superseded, "superseded for test")
            .unwrap()
    );
    // J3 was cancelled by end_chain; now a concurrent sweep_ended_chains and
    // delete_job race cleanly with zero deadlocks.
    assert_eq!(
        prune::delete_job(&mut w, ENV, j3.job_id).unwrap(),
        DeleteOutcome::Deleted
    );
    assert_eq!(worker.sweep_ended_chains().unwrap(), 0);
    db.assert_job_gone(j3.job_id);
    assert_eq!(db.deadlocks(), 0);
}

// ---------------------------------------------------------------------------
// 3. End-attempt vs Prune: coordinated lock order prevents 40P01
// ---------------------------------------------------------------------------

#[test]
fn end_attempt_vs_prune_coordinated_no_deadlock() {
    let mut db = Db::new();
    let mut w = db.worker();
    let key = ChainKey::of(b"coord-end-attempt-prune");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    finish_ok(&mut w, &lease1, &ctx1, b"root-1");

    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (lease2, _) = claim_one(&mut w);
    let dead = prune::end_attempt(&mut w, &lease2, "permanent", "test_fail", true).unwrap();
    assert_eq!(dead["state"], "dead");

    let mut holder = db.worker();
    let holder_pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder_tx = holder.transaction().unwrap();
    holder_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_a, rx_a) = mpsc::channel();
    let (tx_b, rx_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let j2_id = j2.job_id;
    let lease2_c = lease2.clone();

    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_a.send(pid).unwrap();
        prune::delete_job(&mut c, ENV, j2_id).unwrap()
    });
    let pid_a = rx_a.recv().unwrap();
    assert!(db.wait_blocked(pid_a, holder_pid, Duration::from_secs(5)));

    let tb = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_b, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_b.send(pid).unwrap();
        prune::end_attempt(&mut c, &lease2_c, "retry", "stale_end", true).unwrap()
    });
    let pid_b = rx_b.recv().unwrap();
    assert!(
        db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)),
        "end_attempt did not wait on lock_job held by delete_job"
    );

    holder_tx.rollback().unwrap();
    assert_eq!(ta.join().unwrap(), DeleteOutcome::Deleted);
    let end_reply = tb.join().unwrap();
    assert_eq!(end_reply["outcome"], "fenced");
    db.assert_job_gone(j2_id);
    assert_eq!(db.deadlocks(), 0);
}

// ---------------------------------------------------------------------------
// 4. Defense-in-depth: uncoordinated legacy callers & BOTH deadlock victims
// ---------------------------------------------------------------------------

#[test]
fn uncoordinated_finish_vs_prune_pruner_victim_rolls_back_replans_and_reclaims() {
    let mut db = Db::new();
    db.install_deadlock_timeout_helper();
    let mut w = db.worker();
    let key = ChainKey::of(b"uncoord-pruner-victim");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    let root_sha = finish_ok(&mut w, &lease1, &ctx1, b"root-ok");

    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (lease2, ctx2) = claim_one(&mut w);
    reap_dead(&mut db, j2.job_id);

    // Session A simulates an uncoordinated legacy caller running raw finish
    // SQL (without lock_job) that inserts math_job_results + polis_queue_logs
    // and pauses before pq_finalize with a long deadlock_timeout so Session B
    // (prune_with_replan, short deadlock_timeout) is chosen as the 40P01 victim.
    let (tx_inserted, rx_inserted) = mpsc::channel();
    let (tx_release, rx_release) = mpsc::channel();
    let (tx_pid_a, rx_pid_a) = mpsc::channel();
    let (tx_pid_b, rx_pid_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let root_id = j1.root_job_id;
    let j2_id = j2.job_id;

    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('5s')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_a.send(pid).unwrap();
        let mut tx = c
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .start()
            .unwrap();
        let out_bytes = b"legacy-stale-pca-2".to_vec();
        let out_sha = sha256_hex(&out_bytes);
        tx.execute(
            "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,\
             code_digest,input_digest,output,output_sha256,facts) \
             VALUES($1,$2,$3,$4,$5,$6,$7,NULL,$8,$9,$10)",
            &[
                &ENV,
                &ctx2.job_id(),
                &ctx2.zid(),
                &ctx2.root_job_id(),
                &ctx2.chain_key().as_str(),
                &ctx2.order_key(),
                &CODE,
                &out_bytes,
                &out_sha,
                &json!({}),
            ],
        )
        .unwrap();
        let manifest = store::output_manifest(&lease2, &ctx2, &out_sha, None, CODE);
        let manifest_sha = sha256_hex(manifest.as_bytes());
        tx.execute(
            "INSERT INTO public.polis_queue_logs(env,attempt_id,seq,stream,line) \
             VALUES($1,$2,0,'manifest',$3) ON CONFLICT DO NOTHING",
            &[&ENV, &lease2.attempt_id, &manifest],
        )
        .unwrap();
        tx_inserted.send(()).unwrap();
        rx_release.recv().unwrap();
        let epoch: i64 = lease2.lease_epoch.parse().unwrap();
        let reply: Value = tx
            .query_one(
                "SELECT public.pq_finalize($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,$6::text,$7::text)",
                &[
                    &ENV,
                    &lease2.job_id,
                    &lease2.owner_id,
                    &lease2.attempt_id,
                    &epoch,
                    &store::output_uri(&lease2),
                    &manifest_sha,
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(reply["outcome"], "fenced");
        tx.rollback().unwrap();
    });

    let pid_a = rx_pid_a.recv().unwrap();
    rx_inserted.recv().unwrap();

    let plans_run = Arc::new(AtomicUsize::new(0));
    let plans_c = Arc::clone(&plans_run);
    let tb = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_b, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('80ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_b.send(pid).unwrap();
        prune::prune_with_replan(&mut c, ENV, prune::DEADLOCK_RETRIES, |tx| {
            plans_c.fetch_add(1, Ordering::SeqCst);
            let rows = tx.query(
                "SELECT a.job_id FROM public.math_job_admissions a \
                 JOIN public.polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id \
                 WHERE a.env=$1 AND a.root_job_id=$2 AND q.state='dead' \
                   AND NOT EXISTS (SELECT 1 FROM public.math_job_results r \
                                   WHERE r.env=a.env AND r.job_id=a.job_id) \
                 ORDER BY a.created_at DESC, a.job_id",
                &[&ENV, &root_id],
            )?;
            Ok(rows
                .into_iter()
                .map(|r| PruneUnit::whole_job(r.get(0)))
                .collect())
        })
        .unwrap()
    });
    let pid_b = rx_pid_b.recv().unwrap();
    assert!(
        db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)),
        "prune_with_replan did not block on uncoordinated legacy finish's admission FK"
    );

    // Immediately release Session A (<80ms) so Session B's deadlock timer fires first.
    tx_release.send(()).unwrap();
    ta.join().unwrap();
    let pass = tb.join().unwrap();
    assert!(
        pass.deadlocks >= 1,
        "expected pruner to be chosen as 40P01 victim and replan, got {pass:?}"
    );
    assert!(pass.attempts >= 2, "{pass:?}");
    assert!(plans_run.load(Ordering::SeqCst) >= 2);
    assert_eq!(pass.outcomes, vec![(j2_id, DeleteOutcome::Deleted)]);
    assert!(db.wait_deadlocks_at_least(1, Duration::from_secs(3)) >= 1);
    db.assert_job_gone(j2_id);
    assert_eq!(
        store::result(&mut w, ENV, j1.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        root_sha
    );
}

#[test]
fn uncoordinated_finish_vs_prune_stale_finisher_victim_fences_cleanly() {
    let mut db = Db::new();
    db.install_deadlock_timeout_helper();
    db.install_result_insert_pause(PAUSE_KEY);
    let mut w = db.worker();
    let key = ChainKey::of(b"uncoord-stale-finisher-victim");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    let root_sha = finish_ok(&mut w, &lease1, &ctx1, b"root-ok");

    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (lease2, ctx2) = claim_one(&mut w);

    let mut pause_holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let holder_pid: i32 = pause_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    pause_holder
        .execute("SELECT pg_advisory_lock($1)", &[&PAUSE_KEY])
        .unwrap();

    let (tx_pid_a, rx_pid_a) = mpsc::channel();
    let (tx_pid_b, rx_pid_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let j2_id = j2.job_id;

    // Session A: ACTUAL `store::finish` with short deadlock_timeout ('40ms') so
    // it is deterministically chosen as the 40P01 victim against raw SQL delete.
    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('40ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_a.send(pid).unwrap();
        let out = Output {
            output: b"stale-finisher-victim".to_vec(),
            input: Some(b"stale-victim-input".to_vec()),
            facts: json!({}),
            code_digest: CODE.into(),
        };
        store::finish(&mut c, &lease2, &ctx2, &out).unwrap()
    });
    let pid_a = rx_pid_a.recv().unwrap();
    assert!(db.wait_blocked(pid_a, holder_pid, Duration::from_secs(5)));

    // Reap J2 dead while Session A is paused after INSERT INTO math_job_results.
    reap_dead(&mut db, j2_id);

    // Session B: uncoordinated raw SQL `math_job_delete` with long deadlock_timeout ('5s').
    let tb = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_b, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('5s')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_b.send(pid).unwrap();
        let code: String = c
            .query_one(
                "SELECT public.math_job_delete($1::text,$2::uuid)",
                &[&ENV, &j2_id],
            )
            .unwrap()
            .get(0);
        code
    });
    let pid_b = rx_pid_b.recv().unwrap();
    assert!(db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)));

    // Release Session A -> A hits 40P01, rolls back stale output, retries,
    // sees job_id IS NULL in lease_currently_owned, returns Ok(Finish::Fenced).
    pause_holder
        .execute("SELECT pg_advisory_unlock($1)", &[&PAUSE_KEY])
        .unwrap();

    assert_eq!(ta.join().unwrap(), Finish::Fenced);
    assert_eq!(tb.join().unwrap(), "deleted");
    assert!(db.wait_deadlocks_at_least(1, Duration::from_secs(3)) >= 1);
    db.assert_job_gone(j2_id);
    assert_eq!(
        store::input(&mut w, ENV, 1, &sha256_hex(b"stale-victim-input")).unwrap(),
        None
    );
    assert_eq!(
        store::result(&mut w, ENV, j1.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        root_sha
    );
    let chain = store::chain(&mut w, ENV, j1.root_job_id).unwrap().unwrap();
    assert_eq!(chain.consecutive_failures, 0);
    assert_eq!(chain.last_failure_reason, None);
}

#[test]
fn uncoordinated_deadlock_on_valid_finish_charges_zero_retry() {
    let mut db = Db::new();
    db.install_deadlock_timeout_helper();
    db.install_result_insert_pause(PAUSE_KEY);
    let mut w = db.worker();
    let key = ChainKey::of(b"uncoord-valid-finisher-victim");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    finish_ok(&mut w, &lease1, &ctx1, b"root-ok");

    // J2 has max_attempts = 1: charging a retry would kill the job and chain.
    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (lease2, ctx2) = claim_one(&mut w);
    let valid_bytes = b"valid-pca-2-output".to_vec();
    let expected_sha = sha256_hex(&valid_bytes);

    let mut pause_holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let holder_pid: i32 = pause_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    pause_holder
        .execute("SELECT pg_advisory_lock($1)", &[&PAUSE_KEY])
        .unwrap();

    let (tx_pid_a, rx_pid_a) = mpsc::channel();
    let (tx_pid_b, rx_pid_b) = mpsc::channel();
    let db_a = db.name.clone();
    let db_b = db.name.clone();
    let j2_id = j2.job_id;
    let valid_clone = valid_bytes.clone();

    // Session A: ACTUAL `store::finish` for a LIVE, VALID attempt (short deadlock_timeout).
    let ta = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_a, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('40ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_a.send(pid).unwrap();
        let out = Output {
            output: valid_clone,
            input: Some(b"valid-run-record-2".to_vec()),
            facts: json!({"tick": 2}),
            code_digest: CODE.into(),
        };
        store::finish(&mut c, &lease2, &ctx2, &out).unwrap()
    });
    let pid_a = rx_pid_a.recv().unwrap();
    assert!(db.wait_blocked(pid_a, holder_pid, Duration::from_secs(5)));

    // Session B: uncoordinated session holding polis_queue_heads(J2) FOR UPDATE
    // and then asking for math_job_admissions(J2) FOR UPDATE -> blocks on A.
    let product_key = format!("math:{j2_id}");
    let tb = thread::spawn(move || {
        let mut su = Client::connect(&url_for(&db_b, "postgres"), NoTls).unwrap();
        su.batch_execute("SET deadlock_timeout='5s'").unwrap();
        let pid: i32 = su.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pid_b.send(pid).unwrap();
        let mut tx = su.transaction().unwrap();
        tx.query_one(
            "SELECT product_key FROM public.polis_queue_heads \
             WHERE env=$1 AND product_key=$2 FOR UPDATE",
            &[&ENV, &product_key],
        )
        .unwrap();
        // Blocks on Session A's FK key-share on math_job_admissions(J2); once A
        // is aborted with 40P01, this lock succeeds and Session B releases it.
        tx.query_one(
            "SELECT job_id FROM public.math_job_admissions \
             WHERE env=$1 AND job_id=$2 FOR UPDATE",
            &[&ENV, &j2_id],
        )
        .unwrap();
        tx.rollback().unwrap();
    });
    let pid_b = rx_pid_b.recv().unwrap();
    assert!(db.wait_blocked(pid_b, pid_a, Duration::from_secs(5)));

    // Release Session A -> A asks for polis_queue_heads(J2) -> 40P01 aborts A
    // -> B finishes and releases -> A retries in a fresh transaction and commits!
    pause_holder
        .execute("SELECT pg_advisory_unlock($1)", &[&PAUSE_KEY])
        .unwrap();

    tb.join().unwrap();
    let res = ta.join().unwrap();
    assert_eq!(
        res,
        Finish::Succeeded {
            output_sha256: expected_sha.clone()
        }
    );
    assert!(db.wait_deadlocks_at_least(1, Duration::from_secs(3)) >= 1);

    // Verify ZERO retry was charged to the valid computation.
    let (state, attempts): (String, i32) = db
        .su
        .query_one(
            "SELECT state, attempt_count FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &j2_id],
        )
        .map(|r| (r.get(0), r.get(1)))
        .unwrap();
    assert_eq!(state, "succeeded");
    assert_eq!(attempts, 1, "valid computation must not be charged a retry");
    let stored = store::result(&mut w, ENV, j2_id).unwrap().unwrap();
    assert_eq!(stored.output_sha256, expected_sha);
    assert_eq!(stored.output, valid_bytes);
    let chain = store::chain(&mut w, ENV, j1.root_job_id).unwrap().unwrap();
    assert_eq!(chain.consecutive_failures, 0);
}

#[test]
fn uncoordinated_cancel_and_end_attempt_vs_prune_recover() {
    let mut db = Db::new();
    db.install_deadlock_timeout_helper();
    let mut w = db.worker();
    let key = ChainKey::of(b"uncoord-cancel-end-prune");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (lease1, ctx1) = claim_one(&mut w);
    finish_ok(&mut w, &lease1, &ctx1, b"root-ok");

    // (a) Raw SQL pq_cancel (long deadlock_timeout) vs prune_with_replan (short
    // deadlock_timeout): pruner is 40P01 victim, rolls back, replans, deletes J2.
    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    assert!(prune::cancel_job(&mut w, ENV, j2.job_id).unwrap());

    let mut holder = db.worker();
    let holder_pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder_tx = holder.transaction().unwrap();
    holder_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_p, rx_p) = mpsc::channel();
    let (tx_c, rx_c) = mpsc::channel();
    let db_p = db.name.clone();
    let db_c = db.name.clone();
    let j2_id = j2.job_id;
    let root_id = j1.root_job_id;

    let tp = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_p, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('40ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_p.send(pid).unwrap();
        prune::prune_with_replan(&mut c, ENV, prune::DEADLOCK_RETRIES, |tx| {
            let rows = tx.query(
                "SELECT a.job_id FROM public.math_job_admissions a \
                 JOIN public.polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id \
                 WHERE a.env=$1 AND a.root_job_id=$2 AND q.state='cancelled'",
                &[&ENV, &root_id],
            )?;
            Ok(rows
                .into_iter()
                .map(|r| PruneUnit::whole_job(r.get(0)))
                .collect())
        })
        .unwrap()
    });
    let pid_p = rx_p.recv().unwrap();
    assert!(db.wait_blocked(pid_p, holder_pid, Duration::from_secs(5)));

    let tc = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_c, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('5s')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_c.send(pid).unwrap();
        let reply: Value = c
            .query_one(
                "SELECT public.pq_cancel($1::text,$2::uuid,0::bigint)",
                &[&ENV, &j2_id],
            )
            .unwrap()
            .get(0);
        reply
    });
    let pid_c = rx_c.recv().unwrap();
    assert!(db.wait_blocked(pid_c, pid_p, Duration::from_secs(5)));

    holder_tx.rollback().unwrap();
    let cancel_reply = tc.join().unwrap();
    let pass_a = tp.join().unwrap();
    assert_eq!(cancel_reply["outcome"], "conflict");
    assert!(pass_a.deadlocks >= 1, "{pass_a:?}");
    assert!(pass_a.attempts >= 2, "{pass_a:?}");
    assert_eq!(pass_a.outcomes, vec![(j2_id, DeleteOutcome::Deleted)]);
    db.assert_job_gone(j2_id);

    // (b) Raw SQL pq_end_attempt (long deadlock_timeout) vs prune_with_replan
    // (short deadlock_timeout): pruner is 40P01 victim, rolls back, replans, deletes J3.
    let j3 = admit_pca(&mut w, &key, 3, Some(j1.job_id));
    let (lease3, _) = claim_one(&mut w);
    reap_dead(&mut db, j3.job_id);
    let epoch3: i64 = lease3.lease_epoch.parse().unwrap();

    let mut holder2 = db.worker();
    let holder2_pid: i32 = holder2
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder2_tx = holder2.transaction().unwrap();
    holder2_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_p2, rx_p2) = mpsc::channel();
    let (tx_e, rx_e) = mpsc::channel();
    let db_p2 = db.name.clone();
    let db_e = db.name.clone();
    let j3_id = j3.job_id;
    let owner3 = lease3.owner_id;
    let attempt3 = lease3.attempt_id;

    let tp2 = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_p2, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('40ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_p2.send(pid).unwrap();
        prune::prune_with_replan(&mut c, ENV, prune::DEADLOCK_RETRIES, |tx| {
            let rows = tx.query(
                "SELECT a.job_id FROM public.math_job_admissions a \
                 JOIN public.polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id \
                 WHERE a.env=$1 AND a.root_job_id=$2 AND q.state='dead'",
                &[&ENV, &root_id],
            )?;
            Ok(rows
                .into_iter()
                .map(|r| PruneUnit::whole_job(r.get(0)))
                .collect())
        })
        .unwrap()
    });
    let pid_p2 = rx_p2.recv().unwrap();
    assert!(db.wait_blocked(pid_p2, holder2_pid, Duration::from_secs(5)));

    let te = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_e, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('5s')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_e.send(pid).unwrap();
        let reply: Value = c
            .query_one(
                "SELECT public.pq_end_attempt($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,\
                 'retry','legacy_stale',true,NULL)",
                &[&ENV, &j3_id, &owner3, &attempt3, &epoch3],
            )
            .unwrap()
            .get(0);
        reply
    });
    let pid_e = rx_e.recv().unwrap();
    assert!(db.wait_blocked(pid_e, pid_p2, Duration::from_secs(5)));

    holder2_tx.rollback().unwrap();
    let end_reply = te.join().unwrap();
    let pass_b = tp2.join().unwrap();
    assert_eq!(end_reply["outcome"], "fenced");
    assert!(pass_b.deadlocks >= 1, "{pass_b:?}");
    assert!(pass_b.attempts >= 2, "{pass_b:?}");
    assert_eq!(pass_b.outcomes, vec![(j3_id, DeleteOutcome::Deleted)]);
    db.assert_job_gone(j3_id);

    // (c) Concurrent uncoordinated raw SQL math_job_delete paused holding J4
    // (blocked on math_job_chains FOR SHARE) while Rust cancel_job_version and
    // end_attempt run on terminal J4: pre-checks avoid taking R/H/J row locks
    // altogether, so both callers return Conflict/fenced immediately without
    // deadlocking or blocking behind raw SQL math_job_delete.
    let j4 = admit_pca(&mut w, &key, 4, Some(j1.job_id));
    let (lease4, _) = claim_one(&mut w);
    reap_dead(&mut db, j4.job_id);

    let mut holder3 = db.worker();
    let holder3_pid: i32 = holder3
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder3_tx = holder3.transaction().unwrap();
    holder3_tx
        .query_one(
            "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2 FOR SHARE",
            &[&ENV, &j1.root_job_id],
        )
        .unwrap();

    let (tx_raw_pid, rx_raw_pid) = mpsc::channel();
    let db_raw = db.name.clone();
    let j4_id = j4.job_id;
    let t_raw = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_raw, LOGIN), NoTls).unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_raw_pid.send(pid).unwrap();
        c.query_one(
            "SELECT public.math_job_delete($1::text,$2::uuid)",
            &[&ENV, &j4_id],
        )
        .unwrap()
        .get::<_, String>(0)
    });
    let raw_pid = rx_raw_pid.recv().unwrap();
    assert!(db.wait_blocked(raw_pid, holder3_pid, Duration::from_secs(5)));

    // While raw SQL math_job_delete holds polis_queue_jobs(J4) FOR UPDATE,
    // Rust cancel_job_version completes immediately via non-locking pq_job_status,
    // while Rust end_attempt forwards surviving J4 to pq_end_attempt and completes
    // cleanly as fenced once raw SQL math_job_delete finishes.
    assert_eq!(
        prune::cancel_job_version(&mut w, ENV, j4_id, 0).unwrap(),
        CancelOutcome::Conflict
    );
    let db_end = db.name.clone();
    let lease4_c = lease4.clone();
    let t_end = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_end, LOGIN), NoTls).unwrap();
        prune::end_attempt(&mut c, &lease4_c, "retry", "during_raw", true).unwrap()
    });

    holder3_tx.rollback().unwrap();
    assert_eq!(t_raw.join().unwrap(), "deleted");
    let end_during_raw = t_end.join().unwrap();
    assert_eq!(end_during_raw["outcome"], "fenced");
    db.assert_job_gone(j4_id);
    assert!(db.wait_deadlocks_at_least(2, Duration::from_secs(3)) >= 2);
}

// ---------------------------------------------------------------------------
// 5. Repeated contention, multi-job batch splicing, and bounded retry ceiling
// ---------------------------------------------------------------------------

#[test]
fn repeated_contention_multi_job_batch_splice_and_bounded_retry_limit() {
    let mut db = Db::new();
    let mut w = db.worker();
    let key = ChainKey::of(b"repeated-contention-batch");

    // Build a 6-job chain J1 -> J2 -> J3 -> J4 -> J5 -> J6 (all succeeded).
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (l1, c1) = claim_one(&mut w);
    let sha1 = finish_ok(&mut w, &l1, &c1, b"out-1");

    let mut prev = j1.job_id;
    let mut middle = Vec::new();
    for tick in 2..=5 {
        let j = admit_pca(&mut w, &key, tick, Some(prev));
        let (l, c) = claim_one(&mut w);
        let sha = finish_ok(&mut w, &l, &c, format!("out-{tick}").as_bytes());
        middle.push((j.job_id, sha, l, c));
        prev = j.job_id;
    }
    let j6 = admit_pca(&mut w, &key, 6, Some(prev));
    let (l6, c6) = claim_one(&mut w);
    let sha6 = finish_ok(&mut w, &l6, &c6, b"out-6");

    // Admit live tail J7 and claim it while middle jobs J2..J5 are batch-spliced
    // and stale callers hammer J2..J5 concurrently.
    let j7 = admit_pca(&mut w, &key, 7, Some(j6.job_id));
    let (l7, c7) = claim_one(&mut w);

    let db_prune = db.name.clone();
    let batch_units: Vec<PruneUnit> = middle
        .iter()
        .map(|(id, sha, _, _)| PruneUnit::with_result(*id, sha.clone()))
        .collect();
    let tp = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_prune, LOGIN), NoTls).unwrap();
        prune::prune_with_replan(&mut c, ENV, prune::DEADLOCK_RETRIES, |_tx| {
            Ok(batch_units.clone())
        })
        .unwrap()
    });

    // Concurrent stale finish, cancel, and end_attempt across the middle jobs
    // AND live valid finish of J7.
    let mut handles = Vec::new();
    for (id, _, l, c_ctx) in middle.clone() {
        let db_name = db.name.clone();
        handles.push(thread::spawn(move || {
            let mut c = Client::connect(&url_for(&db_name, LOGIN), NoTls).unwrap();
            let stale_out = Output {
                output: b"stale-middle".to_vec(),
                input: None,
                facts: json!({}),
                code_digest: CODE.into(),
            };
            assert_eq!(
                store::finish(&mut c, &l, &c_ctx, &stale_out).unwrap(),
                Finish::Fenced
            );
            assert!(!prune::cancel_job(&mut c, ENV, id).unwrap());
            let end = prune::end_attempt(&mut c, &l, "retry", "stale_mid", true).unwrap();
            assert_eq!(end["outcome"], "fenced");
        }));
    }
    let db_live = db.name.clone();
    let t_live = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_live, LOGIN), NoTls).unwrap();
        finish_ok(&mut c, &l7, &c7, b"out-7-live")
    });

    let pass = tp.join().unwrap();
    for h in handles {
        h.join().unwrap();
    }
    let sha7 = t_live.join().unwrap();

    assert_eq!(pass.deadlocks, 0);
    assert_eq!(pass.attempts, 1);
    assert_eq!(pass.outcomes.len(), 4);
    for (id, outcome) in &pass.outcomes {
        assert_eq!(*outcome, DeleteOutcome::Deleted, "job {id}");
        db.assert_job_gone(*id);
    }

    // Verify J1 (root), J6 (spliced directly onto J1), and J7 (live finish) all intact.
    assert_eq!(
        store::result(&mut w, ENV, j1.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha1
    );
    assert_eq!(
        store::result(&mut w, ENV, j6.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha6
    );
    assert_eq!(
        store::result(&mut w, ENV, j7.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha7
    );
    let adm6 = store::admission(&mut w, ENV, j6.job_id).unwrap().unwrap();
    assert_eq!(adm6.previous_job_id, Some(j1.job_id));
    let attempts7: i32 = db
        .su
        .query_one(
            "SELECT attempt_count FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &j7.job_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(attempts7, 1);

    // Savepoint rollback check: attempting to delete active root J1 with
    // `with_result` gets Refused("named") and preserves J1's result intact.
    let refused_pass = prune::prune_with_replan(&mut w, ENV, 2, |_tx| {
        Ok(vec![PruneUnit::with_result(j1.job_id, sha1.clone())])
    })
    .unwrap();
    assert_eq!(
        refused_pass.outcomes,
        vec![(j1.job_id, DeleteOutcome::Refused("named".into()))]
    );
    assert_eq!(
        store::result(&mut w, ENV, j1.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha1
    );

    // Repeated contention rounds (6 sequential rounds of reaped tail vs prune +
    // stale finish + stale cancel + stale end_attempt): zero deadlocks across all rounds.
    let mut cur_tail = j7.job_id;
    for round in 1..=6i64 {
        let j = admit_pca(&mut w, &key, 10 + round, Some(cur_tail));
        let (l, c_ctx) = claim_one(&mut w);
        reap_dead(&mut db, j.job_id);
        let db1 = db.name.clone();
        let db2 = db.name.clone();
        let db3 = db.name.clone();
        let db4 = db.name.clone();
        let jid = j.job_id;
        let l_a = l.clone();
        let l_b = l.clone();
        let t1 = thread::spawn(move || {
            let mut c = Client::connect(&url_for(&db1, LOGIN), NoTls).unwrap();
            prune::delete_job(&mut c, ENV, jid).unwrap()
        });
        let t2 = thread::spawn(move || {
            let mut c = Client::connect(&url_for(&db2, LOGIN), NoTls).unwrap();
            let out = Output {
                output: b"stale-round".to_vec(),
                input: None,
                facts: json!({}),
                code_digest: CODE.into(),
            };
            store::finish(&mut c, &l_a, &c_ctx, &out).unwrap()
        });
        let t3 = thread::spawn(move || {
            let mut c = Client::connect(&url_for(&db3, LOGIN), NoTls).unwrap();
            prune::cancel_job(&mut c, ENV, jid).unwrap()
        });
        let t4 = thread::spawn(move || {
            let mut c = Client::connect(&url_for(&db4, LOGIN), NoTls).unwrap();
            prune::end_attempt(&mut c, &l_b, "retry", "stale_round", true).unwrap()
        });
        assert_eq!(t1.join().unwrap(), DeleteOutcome::Deleted);
        assert_eq!(t2.join().unwrap(), Finish::Fenced);
        assert!(!t3.join().unwrap());
        assert_eq!(t4.join().unwrap()["outcome"], "fenced");
        db.assert_job_gone(jid);
        cur_tail = j7.job_id;
    }
    assert_eq!(db.deadlocks(), 0);

    // Bounded retry ceiling check: repeated uncoordinated 40P01 beyond
    // max_attempts=2 fails cleanly with 40P01 instead of looping forever.
    db.install_deadlock_timeout_helper();
    let j_bound = admit_pca(&mut w, &key, 99, Some(j7.job_id));
    let (l_bound, c_bound) = claim_one(&mut w);
    reap_dead(&mut db, j_bound.job_id);
    let attempts_seen = Arc::new(AtomicUsize::new(0));
    let attempts_c = Arc::clone(&attempts_seen);

    let (tx_ready, rx_ready) = mpsc::channel();
    let (tx_done, rx_done) = mpsc::channel();
    let db_peer = db.name.clone();
    let db_pr = db.name.clone();
    let jb_id = j_bound.job_id;

    // Peer forces 2 consecutive uncoordinated 40P01 deadlocks against a pruner
    // capped at max_attempts = 2.
    let t_peer = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_peer, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('5s')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        for _ in 0..2 {
            let mut tx = c.transaction().unwrap();
            let out_bytes = b"bound-stale".to_vec();
            let out_sha = sha256_hex(&out_bytes);
            tx.execute(
                "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,\
                 code_digest,input_digest,output,output_sha256,facts) \
                 VALUES($1,$2,$3,$4,$5,$6,$7,NULL,$8,$9,$10)",
                &[
                    &ENV,
                    &c_bound.job_id(),
                    &c_bound.zid(),
                    &c_bound.root_job_id(),
                    &c_bound.chain_key().as_str(),
                    &c_bound.order_key(),
                    &CODE,
                    &out_bytes,
                    &out_sha,
                    &json!({}),
                ],
            )
            .unwrap();
            tx_ready.send(pid).unwrap();
            rx_done.recv().unwrap();
            let epoch: i64 = l_bound.lease_epoch.parse().unwrap();
            let manifest = store::output_manifest(&l_bound, &c_bound, &out_sha, None, CODE);
            let msha = sha256_hex(manifest.as_bytes());
            let _ = tx.query_one(
                "SELECT public.pq_finalize($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,$6::text,$7::text)",
                &[
                    &ENV,
                    &l_bound.job_id,
                    &l_bound.owner_id,
                    &l_bound.attempt_id,
                    &epoch,
                    &store::output_uri(&l_bound),
                    &msha,
                ],
            );
            tx.rollback().unwrap();
        }
    });

    let (tx_pr_pid, rx_pr_pid) = mpsc::channel();
    let t_pr = thread::spawn(move || {
        let mut c = Client::connect(&url_for(&db_pr, LOGIN), NoTls).unwrap();
        c.execute("SELECT public.test_set_deadlock_timeout('60ms')", &[])
            .unwrap();
        let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
        tx_pr_pid.send(pid).unwrap();
        prune::prune_with_replan(&mut c, ENV, 2, |_tx| {
            attempts_c.fetch_add(1, Ordering::SeqCst);
            Ok(vec![PruneUnit::whole_job(jb_id)])
        })
    });
    let pr_pid = rx_pr_pid.recv().unwrap();
    for _ in 0..2 {
        let peer_pid = rx_ready.recv().unwrap();
        assert!(db.wait_blocked(pr_pid, peer_pid, Duration::from_secs(5)));
        tx_done.send(()).unwrap();
    }
    t_peer.join().unwrap();
    let bounded_err = t_pr.join().unwrap().unwrap_err();
    assert!(prune::is_deadlock(&bounded_err), "{bounded_err:?}");
    assert_eq!(attempts_seen.load(Ordering::SeqCst), 2);
    // Once contention clears, a fresh pass reclaims jb_id cleanly.
    assert_eq!(
        prune::delete_job(&mut w, ENV, jb_id).unwrap(),
        DeleteOutcome::Deleted
    );
    db.assert_job_gone(jb_id);
}

// ---------------------------------------------------------------------------
// 6. Least-privilege restricted login & zero participation-path locks
// ---------------------------------------------------------------------------

#[test]
fn late_end_attempt_records_exit_confirmation_on_surviving_terminal_job() {
    let mut db = Db::new();
    let mut w = db.worker();
    let j = admit_pca(&mut w, &ChainKey::of(b"late-exit-ack"), 1, None);
    let (l, _) = claim_one(&mut w);
    reap_dead(&mut db, j.job_id);

    // Surviving reaped dead job: end_attempt acquires lock_job and forwards to
    // pq_end_attempt so process_exit_confirmed_at is recorded before fencing.
    let reply = prune::end_attempt(&mut w, &l, "retry", "late_ack", true).unwrap();
    assert_eq!(reply["outcome"], "fenced");
    let confirmed: bool = db
        .su
        .query_one(
            "SELECT process_exit_confirmed_at IS NOT NULL FROM public.polis_queue_attempts WHERE attempt_id=$1",
            &[&l.attempt_id],
        )
        .unwrap()
        .get(0);
    assert!(
        confirmed,
        "process_exit_confirmed_at must be recorded for surviving dead job"
    );

    // Once the job is pruned, end_attempt short-circuits via pq_job_status.
    assert!(store::end_chain(&mut w, ENV, j.root_job_id, ChainEnd::Superseded, "end").unwrap());
    assert_eq!(
        prune::delete_job(&mut w, ENV, j.job_id).unwrap(),
        DeleteOutcome::Deleted
    );
    let after_prune = prune::end_attempt(&mut w, &l, "retry", "after_prune", true).unwrap();
    assert_eq!(after_prune["outcome"], "fenced");
    assert!(after_prune["state"].is_null());
}

#[test]
fn batch_prune_stops_at_first_refusal_preserving_suffix() {
    let mut db = Db::new();
    let mut w = db.worker();

    // Case 1: refusal at position 0 must leave position 1 completely untouched.
    let active_root = admit_pca(&mut w, &ChainKey::of(b"refused-first"), 1, None);
    let (l1, c1) = claim_one(&mut w);
    let sha1 = finish_ok(&mut w, &l1, &c1, b"keep-first");

    let removable = admit_pca(&mut w, &ChainKey::of(b"removable-second"), 1, None);
    assert!(prune::cancel_job(&mut w, ENV, removable.job_id).unwrap());
    assert!(store::end_chain(&mut w, ENV, removable.job_id, ChainEnd::Superseded, "end").unwrap());

    let p1 = prune::prune_with_replan(&mut w, ENV, prune::DEADLOCK_RETRIES, |_| {
        Ok(vec![
            PruneUnit::with_result(active_root.job_id, sha1.clone()),
            PruneUnit::whole_job(removable.job_id),
        ])
    })
    .unwrap();
    assert_eq!(
        p1.outcomes,
        vec![(active_root.job_id, DeleteOutcome::Refused("named".into()))]
    );
    assert_eq!(
        store::result(&mut w, ENV, active_root.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha1
    );
    assert!(
        store::admission(&mut w, ENV, removable.job_id)
            .unwrap()
            .is_some()
    );

    // Case 2: [Deleted, Refused, suffix] commits strictly the Deleted prefix
    // before the refusal, restores the refused result, and never runs suffix.
    let third = admit_pca(&mut w, &ChainKey::of(b"untouched-third"), 1, None);
    assert!(prune::cancel_job(&mut w, ENV, third.job_id).unwrap());
    assert!(store::end_chain(&mut w, ENV, third.job_id, ChainEnd::Superseded, "end").unwrap());

    let p2 = prune::prune_with_replan(&mut w, ENV, prune::DEADLOCK_RETRIES, |_| {
        Ok(vec![
            PruneUnit::whole_job(removable.job_id),
            PruneUnit::with_result(active_root.job_id, sha1.clone()),
            PruneUnit::whole_job(third.job_id),
        ])
    })
    .unwrap();
    assert_eq!(
        p2.outcomes,
        vec![
            (removable.job_id, DeleteOutcome::Deleted),
            (active_root.job_id, DeleteOutcome::Refused("named".into())),
        ]
    );
    db.assert_job_gone(removable.job_id);
    assert_eq!(
        store::result(&mut w, ENV, active_root.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha1
    );
    assert!(
        store::admission(&mut w, ENV, third.job_id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn batch_prune_with_result_requires_exact_row_match() {
    let db = Db::new();
    let mut w = db.worker();

    // Absent result on an ended cancelled job: with_result must refuse, keep
    // the job intact, and stop the batch before later units.
    let no_res = admit_pca(&mut w, &ChainKey::of(b"absent-result"), 1, None);
    assert!(prune::cancel_job(&mut w, ENV, no_res.job_id).unwrap());
    assert!(store::end_chain(&mut w, ENV, no_res.job_id, ChainEnd::Superseded, "end").unwrap());

    let trailing = admit_pca(&mut w, &ChainKey::of(b"trailing-job"), 1, None);
    assert!(prune::cancel_job(&mut w, ENV, trailing.job_id).unwrap());
    assert!(store::end_chain(&mut w, ENV, trailing.job_id, ChainEnd::Superseded, "end").unwrap());

    let p_absent = prune::prune_with_replan(&mut w, ENV, prune::DEADLOCK_RETRIES, |_| {
        Ok(vec![
            PruneUnit::with_result(no_res.job_id, sha256_hex(b"absent")),
            PruneUnit::whole_job(trailing.job_id),
        ])
    })
    .unwrap();
    assert_eq!(
        p_absent.outcomes,
        vec![(
            no_res.job_id,
            DeleteOutcome::Refused("result_mismatch".into())
        )]
    );
    assert!(
        store::admission(&mut w, ENV, no_res.job_id)
            .unwrap()
            .is_some()
    );
    assert!(
        store::admission(&mut w, ENV, trailing.job_id)
            .unwrap()
            .is_some()
    );

    // Wrong digest on a job with a stored result: must refuse, preserve both
    // the stored result and job, and stop the batch.
    let key = ChainKey::of(b"wrong-digest");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (l1, c1) = claim_one(&mut w);
    let sha1 = finish_ok(&mut w, &l1, &c1, b"real-output");
    assert!(store::end_chain(&mut w, ENV, j1.root_job_id, ChainEnd::Superseded, "end").unwrap());

    let p_wrong = prune::prune_with_replan(&mut w, ENV, prune::DEADLOCK_RETRIES, |_| {
        Ok(vec![
            PruneUnit::with_result(j1.job_id, sha256_hex(b"wrong-output")),
            PruneUnit::whole_job(trailing.job_id),
        ])
    })
    .unwrap();
    assert_eq!(
        p_wrong.outcomes,
        vec![(j1.job_id, DeleteOutcome::Refused("result_mismatch".into()))]
    );
    assert_eq!(
        store::result(&mut w, ENV, j1.job_id)
            .unwrap()
            .unwrap()
            .output_sha256,
        sha1
    );
    assert!(
        store::admission(&mut w, ENV, trailing.job_id)
            .unwrap()
            .is_some()
    );
}

#[test]
fn restricted_login_boundary_and_zero_participation_locks() {
    let mut db = Db::new();
    let mut w = db.worker();
    // Exact 000051 role boundary check: member of polis_queue_executor and
    // polis_math_worker only, not polis_queue_owner, no queue table grants.
    let contract = store::check_database(&mut w).unwrap();
    assert!(!contract.is_empty());

    let key = ChainKey::of(b"restricted-locks");
    let j1 = admit_pca(&mut w, &key, 1, None);
    let (l1, c1) = claim_one(&mut w);
    finish_ok(&mut w, &l1, &c1, b"root-ok");

    let j2 = admit_pca(&mut w, &key, 2, Some(j1.job_id));
    let (_l2, _) = claim_one(&mut w);
    reap_dead(&mut db, j2.job_id);

    let w_pid: i32 = w.query_one("SELECT pg_backend_pid()", &[]).unwrap().get(0);
    let mut tx = w
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .unwrap();
    tx.batch_execute(store::BOUNDS).unwrap();
    prune::lock_job(&mut tx, ENV, j2.job_id).unwrap();
    let outcome =
        prune::delete_job_locked_in_transaction(&mut tx, ENV, &PruneUnit::whole_job(j2.job_id))
            .unwrap();
    assert_eq!(outcome, DeleteOutcome::Deleted);

    // Inspect pg_locks while the deletion transaction holds all its locks:
    // zero locks on votes, comments, participants, or conversations.
    let participation_locks: Vec<String> = db
        .su
        .query(
            "SELECT c.relname::text FROM pg_locks l \
             JOIN pg_class c ON c.oid = l.relation \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE l.pid = $1 AND n.nspname = 'public' \
               AND c.relname IN ('votes', 'comments', 'participants', 'conversations')",
            &[&w_pid],
        )
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        participation_locks.is_empty(),
        "prune transaction locked participation tables: {participation_locks:?}"
    );
    // Confirm the per-job advisory lock is present in pg_locks.
    let advisory_count: i64 = db
        .su
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE pid = $1 AND locktype = 'advisory'",
            &[&w_pid],
        )
        .unwrap()
        .get(0);
    assert_eq!(advisory_count, 1);

    tx.commit().unwrap();
    db.assert_job_gone(j2.job_id);
    assert_eq!(db.deadlocks(), 0);
}
