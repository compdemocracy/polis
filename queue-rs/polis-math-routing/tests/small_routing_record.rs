//! Focused real-PostgreSQL tests for the minimal routing scores record:
//! 1. Two different compatible builds sharing one routing environment:
//!    - cross-claiming work and producing identical stored weights for the same
//!      captured input and predecessor;
//!    - held live-lease attempt across a reset (91 -> 1 at next order 92) under
//!      BOTH commit orders (A before B and B before A), asserting zero old
//!      publication, zero partial success, only B active at order 92 with actual
//!      `math_tick = 1`, and ordinary draw fallback during the superseded gap;
//!    - rollback to build A polling unchanged tick 1 with zero churn and the
//!      same active record.
//! 2. Lease expiry, tied/lower order zero-row CAS rollback (never reporting
//!    success and rolling back inputs/results/logs/finalize atomically), and
//!    checked `i64::MAX` overflow refusal.
//! 3. A second valid frame cannot change the order of a claimed job.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../tests/support/teardown.rs"]
mod teardown;
#[path = "../../tests/support/timing.rs"]
mod timing;

use polis_math_routing::{
    KIND,
    admission::{self, Outcome as AdmitOutcome},
    due::{self, ChainView},
    read_pool::ReadPool,
    settings::RoutingSettings,
    step::RoutingStep,
};
use polis_queue_adapter::jobs::math::{
    MathKind, Step,
    store::{self, ChainKey, ChainState, Finish, JobContext, Lease, Output},
};
use polis_routing_plan::{RuleConfig, SourceLimits};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

const ENV: &str = "routing-small-test";
const LABEL: &str = "prod";
const LOGIN: &str = "polis_routing_small_test";
const READER: &str = "polis_routing_small_reader";
const TEMPLATE: &str = "routing_small_release";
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
         INSERT INTO conversations(zid,owner,topic) SELECT 101,max(uid),'reset A before B' FROM users;
         INSERT INTO conversations(zid,owner,topic) SELECT 102,max(uid),'reset B before A' FROM users;",
    )
    .unwrap();
    drop(t);
    admin
        .batch_execute(&format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN
                 CREATE ROLE {LOGIN} LOGIN; END IF;
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{READER}') THEN
                 CREATE ROLE {READER} LOGIN; END IF;
             END $$;
             GRANT polis_queue_executor, polis_math_worker TO {LOGIN};
             GRANT polis_routing_latest_reader TO {READER};"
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
        let name = format!("rs_{}", Uuid::new_v4().simple());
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
        Self { name, su }
    }

    fn worker_client(&self) -> Client {
        let dsn = url_for(&self.name, LOGIN);
        let mut cfg: postgres::Config = dsn.parse().unwrap();
        cfg.options(store::SESSION_OPTIONS);
        cfg.connect(NoTls).unwrap()
    }

    fn reader_client(&self) -> Client {
        Client::connect(&url_for(&self.name, READER), NoTls).unwrap()
    }

    fn pool(&self) -> ReadPool {
        let dsn = url_for(&self.name, LOGIN);
        let connect = Arc::new(move || -> anyhow::Result<Client> {
            let mut cfg: postgres::Config = dsn.parse()?;
            cfg.options(store::SESSION_OPTIONS);
            Ok(cfg.connect(NoTls)?)
        });
        let c1 = Arc::clone(&connect);
        let c2 = Arc::clone(&connect);
        ReadPool::new(move || c1(), move || c2())
    }

    fn write_python_tick(&mut self, zid: i32, tick: i64) {
        let doc = json!({
            "t": tick,
            "comment-priorities": {
                "1": (tick as f64) + 1.5,
                "2": 0.5,
                "3": 2.25
            },
            "mod-in": [1, 2, 3],
            "mod-out": [],
            "meta-tids": [],
            "votes-base": {},
            "group-votes": {}
        })
        .to_string();
        self.su
            .execute(
                "INSERT INTO public.math_main(zid,math_env,math_tick,data,modified,last_vote_timestamp) \
                 VALUES($1,$2,$3,$4::text::json,$5,0) \
                 ON CONFLICT (zid,math_env) DO UPDATE \
                   SET math_tick=EXCLUDED.math_tick, data=EXCLUDED.data, modified=EXCLUDED.modified",
                &[&zid, &LABEL, &tick, &doc, &(1000_i64 + tick)],
            )
            .unwrap();
    }

    fn claim_one(&self, owner: Uuid) -> Option<(Lease, JobContext)> {
        let mut c = self.worker_client();
        let attempt = Uuid::new_v4();
        let kinds = vec!["routing_weights"];
        let reply: Value = c
            .query_one(
                "SELECT public.pq_claim($1::text,$2::smallint,$3::uuid,$4::uuid,$5::integer,'math_compute',$6::text[])",
                &[&ENV, &1_i16, &owner, &attempt, &120_i32, &kinds],
            )
            .unwrap()
            .get(0);
        if reply["outcome"].as_str() != Some("owned") {
            return None;
        }
        let lease = Lease::of_claim(&reply, owner).unwrap();
        let ctx = store::job_context(&mut c, &lease).unwrap().unwrap();
        Some((lease, ctx))
    }

    fn compute_with(&self, ctx: &JobContext, code_digest: &str) -> Output {
        let mut c = self.worker_client();
        let step = RoutingStep::with_code_digest(SourceLimits::default(), code_digest.to_owned());
        let read = step.read(&mut c, ctx).unwrap();
        step.run(ctx, read).unwrap()
    }

    fn latest_view_row(
        &self,
        zid: i32,
        chain_key: &ChainKey,
    ) -> Option<(Uuid, Uuid, i64, String, Option<i64>, String)> {
        let mut r = self.reader_client();
        let ck = chain_key.as_str();
        r.query_opt(
            "SELECT job_id, root_job_id, order_key, code_digest, \
                    (facts->>'math_tick')::bigint, chain_state \
             FROM public.math_routing_weights_latest \
             WHERE env=$1 AND zid=$2 AND chain_key=$3",
            &[&ENV, &zid, &ck],
        )
        .unwrap()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
            )
        })
    }

    fn count(&mut self, sql: &str) -> i64 {
        self.su.query_one(sql, &[]).unwrap().get(0)
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        teardown::database(Client::connect(&admin_url(), NoTls), &self.name, None);
    }
}

fn settings_for(zids: &[i32]) -> RoutingSettings {
    RoutingSettings {
        env: ENV.to_owned(),
        math_env: LABEL.to_owned(),
        conversations: zids.iter().copied().collect::<BTreeSet<_>>(),
        rules: vec![RuleConfig::StoredWeights1],
        every_updates: 1,
        max_capture_bytes: 4 * 1024 * 1024,
        source_limits: SourceLimits::default(),
    }
}

fn admit_pass(db: &Db, s: &RoutingSettings) -> admission::PassReport {
    let mut w = db.worker_client();
    let mut pool = db.pool();
    admission::pass(&mut w, &mut pool, s).unwrap()
}

#[test]
fn alternate_frame_cannot_advance_the_admitted_order() {
    let _timer = timing::start();
    let mut db = Db::new();
    let s = settings_for(&[101]);
    let key = s.chain_key(101, &RuleConfig::StoredWeights1);
    db.write_python_tick(101, 5);
    assert_eq!(admit_pass(&db, &s).admitted().len(), 1);
    let (lease, genuine) = db.claim_one(Uuid::new_v4()).unwrap();
    assert_eq!(genuine.order_key(), 5);
    let out = db.compute_with(&genuine, polis_math_routing::CODE_DIGEST);

    // Stage a second valid frame through the same login. Change only the
    // config digest on a copy of the lease and load its matching context.
    let mut c = db.worker_client();
    let body = store::input(&mut c, ENV, 101, &lease.config_sha256)
        .unwrap()
        .unwrap();
    let mut frame: store::AdmissionFrame = serde_json::from_slice(&body).unwrap();
    frame.order_key = i64::MAX;
    let mut altered = lease.clone();
    altered.config_sha256 =
        store::put_input(&mut c, ENV, 101, &serde_json::to_vec(&frame).unwrap()).unwrap();
    let alternate = store::job_context(&mut c, &altered).unwrap().unwrap();
    assert_eq!(alternate.order_key(), i64::MAX);

    let counts = |db: &mut Db| {
        [
            db.count("SELECT count(*) FROM polis_queue_jobs WHERE state='running'"),
            db.count("SELECT count(*) FROM math_job_results"),
            db.count("SELECT count(*) FROM math_job_inputs"),
            db.count("SELECT count(*) FROM polis_queue_logs"),
            db.count("SELECT count(*) FROM math_routing_latest"),
        ]
    };
    let before = counts(&mut db);
    assert_eq!(
        store::finish(&mut c, &altered, &alternate, &out).unwrap(),
        Finish::Fenced
    );
    assert_eq!(counts(&mut db), before);
    assert!(db.latest_view_row(101, &key).is_none());

    db.write_python_tick(101, 6);
    assert!(admit_pass(&db, &s).admitted().is_empty());
    assert!(matches!(
        store::finish(&mut c, &lease, &genuine, &out).unwrap(),
        Finish::Succeeded { .. }
    ));
    let current = db.latest_view_row(101, &key).unwrap();
    assert_eq!(
        (current.0, current.2, current.4),
        (lease.job_id, 5, Some(5))
    );
    assert_eq!(admit_pass(&db, &s).admitted().len(), 1);
    assert!(admit_pass(&db, &s).admitted().is_empty());
}

/// Exercises the full section 6 rolling-upgrade scenario on real PostgreSQL:
/// two distinct compatible builds (`CODE_A`, `CODE_B`) in one queue env,
/// cross-claiming work with byte-identical output, then holding build A's
/// live-lease attempt across a reset (`91 -> 1` at `order_key = 92`) under BOTH
/// commit orders (A before B on zid 101; B before A on zid 102), verifying
/// ordinary draw fallback in the gap, and rolling back to A on unchanged tick 1
/// with zero churn.
#[test]
fn section_6_two_compatible_builds_reset_race_both_commit_orders_and_rollback_no_churn() {
    let _timer = timing::start();
    let code_a = "aa".repeat(32);
    let code_b = "bb".repeat(32);
    let mut db = Db::new();
    let s = settings_for(&[101, 102]);
    let key_101 = s.chain_key(101, &RuleConfig::StoredWeights1);
    let key_102 = s.chain_key(102, &RuleConfig::StoredWeights1);

    // 1. Cross-claim work & verify both compatible builds compute identical
    //    output for the exact same captured input and predecessor.
    db.write_python_tick(101, 90);
    db.write_python_tick(102, 90);
    let p0 = admit_pass(&db, &s);
    assert_eq!(p0.admitted().len(), 2);
    for _ in 0..2 {
        let (lease, ctx) = db.claim_one(Uuid::new_v4()).unwrap();
        let out_a = db.compute_with(&ctx, &code_a);
        let out_b = db.compute_with(&ctx, &code_b);
        assert_eq!(out_a.output, out_b.output, "compatible builds must match");
        // Build B finishes a job admitted by this build (cross-claim) and
        // records build B's actual computing code_digest.
        let fin = store::finish(&mut db.worker_client(), &lease, &ctx, &out_b).unwrap();
        assert!(matches!(fin, Finish::Succeeded { .. }));
    }

    // Advance both conversations to order_key = 91 (math_tick = 91) with build A
    // continuing from build B's result (verifying cross-build predecessor bind!).
    db.write_python_tick(101, 91);
    db.write_python_tick(102, 91);
    let p1 = admit_pass(&db, &s);
    assert_eq!(p1.admitted().len(), 2);
    for _ in 0..2 {
        let (lease, ctx) = db.claim_one(Uuid::new_v4()).unwrap();
        assert_eq!(ctx.order_key(), 91);
        let out_a = db.compute_with(&ctx, &code_a);
        let fin = store::finish(&mut db.worker_client(), &lease, &ctx, &out_a).unwrap();
        assert!(matches!(fin, Finish::Succeeded { .. }));
    }
    for (zid, ck) in [(101, &key_101), (102, &key_102)] {
        let row = db.latest_view_row(zid, ck).unwrap();
        assert_eq!((row.2, row.4, row.5.as_str()), (91, Some(91), "active"));
        assert_eq!(row.3, code_a);
    }

    // 2. Admit tick 92 (order_key = 92) and HOLD build A's live leases for both!
    db.write_python_tick(101, 92);
    db.write_python_tick(102, 92);
    let p2 = admit_pass(&db, &s);
    assert_eq!(p2.admitted().len(), 2);
    let mut held_a = Vec::new();
    for _ in 0..2 {
        let (lease, ctx) = db.claim_one(Uuid::new_v4()).unwrap();
        assert_eq!(ctx.order_key(), 92);
        let out = db.compute_with(&ctx, &code_a);
        held_a.push((lease, ctx, out));
    }
    held_a.sort_by_key(|(_, ctx, _)| ctx.zid());
    let (lease_a101, ctx_a101, out_a101) = held_a.remove(0);
    let (lease_a102, ctx_a102, out_a102) = held_a.remove(0);

    // 3. Python resets BOTH conversations to tick 1 while A's tick 92 leases are
    //    still live! Build B supersedes A's roots and admits tick 1 at order 92!
    db.write_python_tick(101, 1);
    db.write_python_tick(102, 1);
    let p3 = admit_pass(&db, &s);
    assert_eq!(p3.admitted().len(), 2);
    for a in p3.admitted() {
        assert_eq!((a.math_tick, a.order_key), (1, 92));
    }

    // Gap check: while B has not finished yet, the view shows the old row's
    // chain_state = 'superseded', so active-only web readers fall back to
    // ordinary draws in the gap!
    for (zid, ck) in [(101, &key_101), (102, &key_102)] {
        let gap = db.latest_view_row(zid, ck).unwrap();
        assert_eq!((gap.2, gap.5.as_str()), (91, "superseded"));
    }

    let mut held_b = Vec::new();
    for _ in 0..2 {
        let (lease, ctx) = db.claim_one(Uuid::new_v4()).unwrap();
        assert_eq!(ctx.order_key(), 92);
        let out = db.compute_with(&ctx, &code_b);
        held_b.push((lease, ctx, out));
    }
    held_b.sort_by_key(|(_, ctx, _)| ctx.zid());
    let (lease_b101, ctx_b101, out_b101) = held_b.remove(0);
    let (lease_b102, ctx_b102, out_b102) = held_b.remove(0);

    // 4a. Commit order 1 (zid 101): release A FIRST, then B!
    let res_before_a101 = db.count("SELECT count(*) FROM public.math_job_results WHERE zid=101");
    let fin_a101 =
        store::finish(&mut db.worker_client(), &lease_a101, &ctx_a101, &out_a101).unwrap();
    assert_eq!(fin_a101, Finish::Refused("routing_chain_not_active".into()));
    assert_eq!(
        db.count("SELECT count(*) FROM public.math_job_results WHERE zid=101"),
        res_before_a101,
        "superseded A must write zero result rows"
    );
    let still_gap = db.latest_view_row(101, &key_101).unwrap();
    assert_eq!((still_gap.2, still_gap.5.as_str()), (91, "superseded"));

    let fin_b101 =
        store::finish(&mut db.worker_client(), &lease_b101, &ctx_b101, &out_b101).unwrap();
    assert!(matches!(fin_b101, Finish::Succeeded { .. }));

    // 4b. Commit order 2 (zid 102): release B FIRST, then A!
    let fin_b102 =
        store::finish(&mut db.worker_client(), &lease_b102, &ctx_b102, &out_b102).unwrap();
    assert!(matches!(fin_b102, Finish::Succeeded { .. }));
    let res_before_a102 = db.count("SELECT count(*) FROM public.math_job_results WHERE zid=102");
    let fin_a102 =
        store::finish(&mut db.worker_client(), &lease_a102, &ctx_a102, &out_a102).unwrap();
    assert_eq!(fin_a102, Finish::Refused("routing_chain_not_active".into()));
    assert_eq!(
        db.count("SELECT count(*) FROM public.math_job_results WHERE zid=102"),
        res_before_a102,
        "late superseded A must write zero result rows"
    );

    // Both commit orders leave ONLY B active at order 92 with actual math_tick = 1!
    for (zid, ck, b_job, b_root) in [
        (101, &key_101, ctx_b101.job_id(), ctx_b101.root_job_id()),
        (102, &key_102, ctx_b102.job_id(), ctx_b102.root_job_id()),
    ] {
        let win = db.latest_view_row(zid, ck).unwrap();
        assert_eq!(
            (win.0, win.1, win.2, win.3.as_str(), win.4, win.5.as_str()),
            (b_job, b_root, 92, code_b.as_str(), Some(1), "active")
        );
    }

    // 5. Rollback to build A and poll unchanged tick 1: ZERO churn & SAME answer!
    let chains_before = db.count("SELECT count(*) FROM public.math_job_chains");
    let jobs_before = db.count("SELECT count(*) FROM public.polis_queue_jobs");
    let results_before = db.count("SELECT count(*) FROM public.math_job_results");
    let views: Vec<ChainView> = due::read_views(&mut db.worker_client(), &s).unwrap();
    for v in &views {
        assert_eq!(
            due::decide(v, s.every_updates, &code_a),
            due::Decision::NotDue(due::NotDue::Waiting { advanced: 0 })
        );
    }
    for _ in 0..3 {
        let poll = admit_pass(&db, &s);
        assert!(
            poll.acted.is_empty(),
            "rollback poll must not churn: {poll:?}"
        );
    }
    assert_eq!(
        db.count("SELECT count(*) FROM public.math_job_chains"),
        chains_before
    );
    assert_eq!(
        db.count("SELECT count(*) FROM public.polis_queue_jobs"),
        jobs_before
    );
    assert_eq!(
        db.count("SELECT count(*) FROM public.math_job_results"),
        results_before
    );
    for (zid, ck, b_job) in [
        (101, &key_101, ctx_b101.job_id()),
        (102, &key_102, ctx_b102.job_id()),
    ] {
        assert_eq!(db.latest_view_row(zid, ck).unwrap().0, b_job);
    }
}

/// Verifies:
/// - Expired lease is fenced cleanly with zero writes;
/// - A tied or lower `order_key` zero-row CAS advance on `math_routing_latest`
///   rolls back the ENTIRE transaction (inputs, results, manifest log, and
///   `pq_finalize`) and returns `Finish::Refused("routing_latest_not_advanced")`,
///   never reporting success;
/// - Checked `next_routing_order_key` refuses `i64::MAX` overflow.
#[test]
fn expiry_ties_zero_row_cas_rollback_and_order_overflow() {
    let _timer = timing::start();
    assert!(store::next_routing_order_key(1, Some(i64::MAX)).is_err());
    assert_eq!(store::next_routing_order_key(1, Some(91)).unwrap(), 92);
    assert_eq!(store::next_routing_order_key(95, Some(91)).unwrap(), 95);
    assert_eq!(store::next_routing_order_key(1, None).unwrap(), 1);

    let mut db = Db::new();
    let s = settings_for(&[101]);
    let key_101 = s.chain_key(101, &RuleConfig::StoredWeights1);

    // Seed tick 50 -> order_key 50 in math_routing_latest.
    db.write_python_tick(101, 50);
    assert_eq!(admit_pass(&db, &s).admitted().len(), 1);
    let (lease50, ctx50) = db.claim_one(Uuid::new_v4()).unwrap();
    let out50 = db.compute_with(&ctx50, &"cc".repeat(32));
    assert!(matches!(
        store::finish(&mut db.worker_client(), &lease50, &ctx50, &out50).unwrap(),
        Finish::Succeeded { .. }
    ));

    // (a) Lease expiry: claim tick 51, expire & reap lease, attempt finish -> Fenced + 0 rows!
    db.write_python_tick(101, 51);
    assert_eq!(admit_pass(&db, &s).admitted().len(), 1);
    let (lease51, ctx51) = db.claim_one(Uuid::new_v4()).unwrap();
    let out51 = db.compute_with(&ctx51, &"cc".repeat(32));
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs SET locked_until=clock_timestamp()-interval '5 seconds' \
             WHERE env=$1 AND job_id=$2",
            &[&ENV, &ctx51.job_id()],
        )
        .unwrap();
    db.su
        .query_one("SELECT public.pq_reap($1,NULL,100,'math_compute')", &[&ENV])
        .unwrap();
    let res_before_exp = db.count("SELECT count(*) FROM public.math_job_results");
    assert_eq!(
        store::finish(&mut db.worker_client(), &lease51, &ctx51, &out51).unwrap(),
        Finish::Fenced
    );
    assert_eq!(
        db.count("SELECT count(*) FROM public.math_job_results"),
        res_before_exp
    );

    // Admit a fresh live job at tick 52 (genuine admitted order_key = 52) and
    // keep `ctx_tie` unmodified. Set a competing `math_routing_latest` record
    // directly in the DB fixture at order_key = 52 (tie) and order_key = 53
    // (higher than admitted 52): BOTH must refuse with zero-row CAS rollback and
    // leave `math_job_results`, `math_job_inputs`, `polis_queue_logs`,
    // `polis_queue_jobs`, and `math_routing_latest` completely untouched!
    db.write_python_tick(101, 52);
    assert_eq!(admit_pass(&db, &s).admitted().len(), 1);
    let (lease_tie, ctx_tie) = db.claim_one(Uuid::new_v4()).unwrap();
    assert_eq!(ctx_tie.order_key(), 52);
    let mut out_tie = db.compute_with(&ctx_tie, &"dd".repeat(32));
    out_tie.input = Some(b"unique-rolled-back-run-record-bytes".to_vec());

    let inputs_before = db.count("SELECT count(*) FROM public.math_job_inputs");
    let results_before = db.count("SELECT count(*) FROM public.math_job_results");
    let logs_before = db.count("SELECT count(*) FROM public.polis_queue_logs");

    for competing_order in [52_i64, 53_i64] {
        // Set the competing pointer (and its FK-referenced result row) directly
        // in the fixture while keeping the genuine admitted `ctx_tie` untouched.
        db.su
            .batch_execute(&format!(
                "BEGIN;
                 UPDATE public.math_job_results SET order_key = {competing_order}
                   WHERE env = '{ENV}' AND job_id = '{}';
                 UPDATE public.math_routing_latest SET order_key = {competing_order}
                   WHERE env = '{ENV}' AND zid = 101 AND chain_key = '{}';
                 COMMIT;",
                ctx50.job_id(),
                key_101.as_str(),
            ))
            .unwrap();
        let fin = store::finish(&mut db.worker_client(), &lease_tie, &ctx_tie, &out_tie).unwrap();
        assert_eq!(fin, Finish::Refused("routing_latest_not_advanced".into()));
        assert_eq!(
            db.count("SELECT count(*) FROM public.math_job_inputs"),
            inputs_before
        );
        assert_eq!(
            db.count("SELECT count(*) FROM public.math_job_results"),
            results_before
        );
        assert_eq!(
            db.count("SELECT count(*) FROM public.polis_queue_logs"),
            logs_before
        );
        let qstate: String = db
            .su
            .query_one(
                "SELECT state FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
                &[&ENV, &ctx_tie.job_id()],
            )
            .unwrap()
            .get(0);
        assert_eq!(qstate, "running", "pq_finalize must roll back on 0-row CAS");
        let cur = db.latest_view_row(101, &key_101).unwrap();
        assert_eq!((cur.0, cur.2), (ctx50.job_id(), competing_order));
    }

    // Restore competing fixture row to 50 and confirm genuine strictly greater
    // admitted order_key (52 > 50) commits cleanly!
    db.su
        .batch_execute(&format!(
            "BEGIN;
             UPDATE public.math_job_results SET order_key = 50
               WHERE env = '{ENV}' AND job_id = '{}';
             UPDATE public.math_routing_latest SET order_key = 50
               WHERE env = '{ENV}' AND zid = 101 AND chain_key = '{}';
             COMMIT;",
            ctx50.job_id(),
            key_101.as_str(),
        ))
        .unwrap();
    let ok_fin = store::finish(&mut db.worker_client(), &lease_tie, &ctx_tie, &out_tie).unwrap();
    assert!(matches!(ok_fin, Finish::Succeeded { .. }));
    assert_eq!(
        db.latest_view_row(101, &key_101).unwrap().0,
        ctx_tie.job_id()
    );
    assert_eq!(db.latest_view_row(101, &key_101).unwrap().2, 52);
    assert_eq!(
        db.su
            .query_one(
                "SELECT state FROM public.math_job_chains WHERE env=$1 AND root_job_id=$2",
                &[&ENV, &ctx_tie.root_job_id()],
            )
            .unwrap()
            .get::<_, String>(0),
        ChainState::Active.name()
    );
    assert_eq!(KIND, MathKind::RoutingWeights);
    assert!(matches!(AdmitOutcome::Ended, AdmitOutcome::Ended));
}
