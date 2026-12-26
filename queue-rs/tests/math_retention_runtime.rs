//! Runtime integration tests for math result retention (`1b`, `1c-i`, `1c-ii`,
//! `1d`, and `1e`) against an isolated PostgreSQL 17 holding the repository's
//! full migration chain under the restricted `polis_math_worker` login.
//!
//! Run with `--features jobs-integration` and `POLIS_JOBS_TEST_DATABASE_URL`.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, Vote};
use polis_queue_adapter::{
    jobs::{
        config::{self, KeepResults, Load},
        math::{
            self, Built, MathKind, Outcome, Pass, Read, Step, StepFailure, Steps,
            admission::{self, Contention, LOCK_HELD_PREFIX},
            due::{self, MathSettings},
            pace::Pace,
            retention::{
                Failure, NoPlan, Read as PlanRead,
                exec::{
                    CommittedRemoval::{ResultOnly, WholeJobWithResult, WholeJobWithoutResult},
                    PassOutcome, PassPolicy, PassStage, RETAIN_PASS_LIMIT, RetentionState,
                    SweepOutcome, run_pass_paced, run_pass_paced_with_hook,
                },
            },
            store::{self, AdmitRequest, ChainKey, Finish, JobContext, Lease, Output},
        },
    },
    math::sha256_hex,
};
use postgres::{Client, IsolationLevel, NoTls};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{Read as IoRead, Write as IoWrite},
    net::{TcpListener, TcpStream},
    num::NonZeroUsize,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const LOGIN: &str = "polis_math_retention_rt_test";
const TEMPLATE: &str = "math_retention_rt_release";
const VW_VOTES: &str = include_str!("../polis-pca-kmeans/tests/fixtures/vw/votes.csv");
const KSWITCH: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-kswitch-documents.json");
const RESTART: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart-documents.json");
const EPOCH_MS: i64 = 1_700_000_000_000;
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
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'conv one' FROM users;
         INSERT INTO conversations(zid,owner,topic) SELECT 2,max(uid),'conv two' FROM users;",
    )
    .unwrap();
    let votes = export_votes();
    seed_votes_for(&mut t, 1, &votes);
    seed_votes_for(&mut t, 2, &votes);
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
    admin: Client,
    worker: Client,
}

impl Db {
    fn fresh(tag: &str) -> Self {
        ensure_template();
        let name = format!("mr_rt_{tag}_{}", &Uuid::new_v4().simple().to_string()[..8]);
        {
            let _serial = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut root_admin = Client::connect(&admin_url(), NoTls).unwrap();
            root_admin
                .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
                .unwrap();
        }
        let admin = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        let worker = Client::connect(&url_for(&name, LOGIN), NoTls).unwrap();
        Self {
            name,
            admin,
            worker,
        }
    }

    fn worker_url(&self) -> String {
        url_for(&self.name, LOGIN)
    }

    fn admin_client(&self) -> Client {
        Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
    }

    fn worker_client(&self) -> Client {
        Client::connect(&self.worker_url(), NoTls).unwrap()
    }

    fn config(&self, keep: &str) -> config::Config {
        self.config_opt(Some(keep), None)
    }

    fn config_opt(&self, keep: Option<&str>, dsn_override: Option<String>) -> config::Config {
        let dsn = dsn_override.unwrap_or_else(|| self.worker_url());
        let mut vars: Vec<(&str, &str)> = vec![
            ("POLIS_JOBS_ENABLED", "1"),
            ("QUEUE_DATABASE_URL", dsn.as_str()),
            ("QUEUE_ENV", ENV),
            ("POLIS_JOBS_TRANSPORT", "loopback"),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute"),
            ("POLIS_JOBS_MATH_WORKER", "1"),
            ("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness"),
            ("POLIS_JOBS_POLL_SECONDS", "1"),
            ("POLIS_JOBS_DATABASE_PACE", "1"),
        ];
        if let Some(k) = keep {
            vars.push(("POLIS_JOBS_MATH_KEEP_RESULTS", k));
        }
        match config::load(|k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        })
        .unwrap()
        {
            Load::Ready(cfg) => *cfg,
            other => panic!("unexpected config load: {other:?}"),
        }
    }

    fn start_worker(&self, keep: &str) -> math::Worker {
        let cfg = self.config(keep);
        math::start(&cfg, Steps::built()).unwrap()
    }

    fn start_worker_with(&self, keep: &str, steps: Steps) -> math::Worker {
        let cfg = self.config(keep);
        math::start(&cfg, steps).unwrap()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Ok(mut root_admin) = Client::connect(&admin_url(), NoTls) {
            let _ = root_admin.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
        }
    }
}

fn export_votes() -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = VW_VOTES.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, choice) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut rows: Vec<(i64, Vote)> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            let t: i64 = cells[time].parse().unwrap();
            let vote = Vote {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                choice: export.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                created: 0,
            };
            (t, vote)
        })
        .collect();
    rows.sort_by_key(|(t, _)| *t);
    rows.into_iter()
        .enumerate()
        .map(|(i, (_, mut v))| {
            v.created = EPOCH_MS + i as i64;
            v
        })
        .collect()
}

#[derive(Clone)]
struct RecordedUpdate {
    votes: usize,
    tick: i64,
    document: Value,
}

fn recorded_updates(raw: &str) -> Vec<RecordedUpdate> {
    let doc: Value = serde_json::from_str(raw).unwrap();
    let ticks = doc["ticks"].as_array().unwrap();
    let total_votes = doc["n_votes"].as_u64().unwrap() as usize;
    let n = ticks.len();
    ticks
        .iter()
        .enumerate()
        .map(|(i, t)| RecordedUpdate {
            votes: ((i + 1) * total_votes) / n,
            tick: (i + 1) as i64,
            document: t["document"].clone(),
        })
        .collect()
}

fn seed_votes_for(admin: &mut Client, zid: i32, votes: &[Vote]) {
    let mut tx = admin.transaction().unwrap();
    let mut pids = BTreeSet::new();
    let mut tids = BTreeSet::new();
    for v in votes {
        pids.insert(v.pid.0);
        tids.insert(v.tid.0);
    }
    for pid in pids {
        tx.execute(
            "INSERT INTO participants(zid, pid, uid) VALUES ($1, $2, 1) ON CONFLICT DO NOTHING",
            &[&zid, &pid],
        )
        .unwrap();
    }
    for tid in tids {
        tx.execute(
            "INSERT INTO comments(zid, tid, pid, uid, txt, created, mod) VALUES ($1, $2, 0, 1, 'c', $3, 1) ON CONFLICT DO NOTHING",
            &[&zid, &tid, &EPOCH_MS],
        )
        .unwrap();
    }
    for v in votes {
        let enc = i16::try_from(StorageConvention::CURRENT.encode(v.choice)).unwrap();
        tx.execute(
            "INSERT INTO votes(zid, tid, pid, vote, created) VALUES ($1, $2, $3, $4, $5)",
            &[&zid, &v.tid.0, &v.pid.0, &enc, &v.created],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

fn write_math_main(admin: &mut Client, zid: i32, tick: i64, doc: &Value, last_vote_ts: i64) {
    let mut d = doc.clone();
    d["lastVoteTimestamp"] = json!(last_vote_ts);
    let data = serde_json::to_string(&d).unwrap();
    admin
        .execute(
            "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified) \
             VALUES ($1, $2, $3::text::jsonb, $4, $5, $5, $4) \
             ON CONFLICT (zid, math_env) DO UPDATE SET \
               data = EXCLUDED.data, last_vote_timestamp = EXCLUDED.last_vote_timestamp, \
               math_tick = EXCLUDED.math_tick, caching_tick = EXCLUDED.caching_tick, \
               modified = EXCLUDED.modified",
            &[&zid, &LABEL, &data, &last_vote_ts, &tick],
        )
        .unwrap();
}

fn settings_for(zids: &[i32]) -> MathSettings {
    MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: zids.iter().copied().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    }
}

/// Runs one full 3-step update (admit PCA -> run PCA -> admit k-means -> run k-means ->
/// admit repness -> run repness), optionally pruning after every step.
fn run_one_update(
    worker: &mut math::Worker,
    settings: &MathSettings,
    policy: Option<PassPolicy>,
    state: &mut RetentionState,
) {
    // Like the math worker, carry lock misses across passes so admission
    // gets its bounded wait even when another remover keeps taking the lock.
    let mut contention = Contention::default();
    let mut pace = Pace::none();
    for kind in [MathKind::Pca, MathKind::Kmeans, MathKind::Repness] {
        let mut skips = 0;
        let admitted = loop {
            let rep = worker
                .admit_paced_with_contention(settings, &mut pace, &mut contention)
                .unwrap();
            assert!(
                rep.failed.is_empty() && rep.database.is_none(),
                "admit failed: {rep:?}"
            );
            let contended = rep.acted.iter().any(|a| {
                matches!(&a.outcome, admission::Outcome::Skipped(s) if s.starts_with(LOCK_HELD_PREFIX))
            });
            if !contended {
                let jobs = rep.admitted();
                assert_eq!(jobs.len(), 1, "expected one {kind:?} admission: {rep:?}");
                assert_eq!(jobs[0].kind, kind);
                break jobs[0].job_id;
            }
            skips += 1;
            assert!(
                skips <= admission::LOCK_SKIPS_BEFORE_WAIT,
                "{kind:?} admission still contended after the bounded wait: {rep:?}"
            );
        };
        match worker.pass().unwrap() {
            Pass::Ran {
                job_id,
                outcome: Outcome::Succeeded,
            } => assert_eq!(job_id, admitted),
            other => panic!("expected {kind:?} job {admitted} to succeed, got {other:?}"),
        }
        if let Some(p) = policy {
            for &zid in &settings.conversations {
                let mut pace = Pace::none();
                let (r, _) = worker
                    .retain_pass(ENV, LABEL, zid, p, state, &mut pace)
                    .unwrap();
                assert!(
                    matches!(
                        r.outcome,
                        PassOutcome::Completed
                            | PassOutcome::NoChains
                            | PassOutcome::LockHeld { .. }
                    ),
                    "unexpected retain outcome: {r:?}"
                );
            }
        }
    }
}

fn count_results(db: &mut Client, zid: i32) -> i64 {
    db.query_one(
        "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND zid=$2",
        &[&ENV, &zid],
    )
    .unwrap()
    .get(0)
}

fn count_admissions(db: &mut Client, zid: i32) -> i64 {
    db.query_one(
        "SELECT count(*) FROM public.math_job_admissions a \
         JOIN public.math_job_chains c ON c.env=a.env AND c.root_job_id=a.root_job_id \
         WHERE a.env=$1 AND c.zid=$2",
        &[&ENV, &zid],
    )
    .unwrap()
    .get(0)
}

fn count_inputs(db: &mut Client, zid: i32) -> i64 {
    db.query_one(
        "SELECT count(*) FROM public.math_job_inputs WHERE env=$1 AND zid=$2",
        &[&ENV, &zid],
    )
    .unwrap()
    .get(0)
}

fn keep_n(n: usize) -> KeepResults {
    KeepResults::Newest(NonZeroUsize::new(n).unwrap())
}

// ============================================================================
// 1b: Setting, Reader, Executor, Pacing, and Quiet-Conversation Tests
// ============================================================================

#[test]
fn setting_keep_results_rejects_invalid_with_exit_code_2() {
    let bin = env!("CARGO_BIN_EXE_polis-jobs");
    for bad in [
        "0", "-1", "101", "foo", " ", " 1", "1 ", " all", "all ", "ALL", "01", "+1",
    ] {
        let out = Command::new(bin)
            .env_clear()
            .env("POLIS_JOBS_ENABLED", "1")
            .env("QUEUE_DATABASE_URL", "postgresql://u@127.0.0.1:1/x")
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("POLIS_JOBS_WORKER_CLASS", "math_compute")
            .env("POLIS_JOBS_MATH_WORKER", "1")
            .env("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness")
            .env("POLIS_JOBS_MATH_KEEP_RESULTS", bad)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for {bad:?}, got {:?}, stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("POLIS_JOBS_MATH_KEEP_RESULTS"),
            "stderr for {bad:?} should name setting: {stderr}"
        );
    }
}

#[test]
fn setting_all_runs_zero_cleanup_sql_and_numeric_keeps_exact_n() {
    let mut db = Db::fresh("setting_n");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut state = RetentionState::default();

    // Run 4 real updates under keep=all.
    for u in &updates[..4] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings, None, &mut state);
    }
    assert_eq!(count_results(&mut db.admin, 1), 12);

    // Explicitly verify KeepResults::All sends ZERO cleanup SQL statements.
    let before_xact: i64 = db
        .admin
        .query_one(
            "SELECT xact_commit + xact_rollback FROM pg_stat_database WHERE datname = $1",
            &[&db.name],
        )
        .unwrap()
        .get(0);
    let mut pace = Pace::none();
    let (rep, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(KeepResults::All),
        &mut state,
        &mut pace,
    )
    .unwrap();
    assert_eq!(rep.outcome, PassOutcome::Disabled);
    // Measure using a separate admin check: only our own admin query incremented xact by 1.
    let after_xact: i64 = db
        .admin
        .query_one(
            "SELECT xact_commit + xact_rollback FROM pg_stat_database WHERE datname = $1",
            &[&db.name],
        )
        .unwrap()
        .get(0);
    assert!(
        after_xact <= before_xact + 2,
        "KeepResults::All must run zero cleanup SQL (before={before_xact}, after={after_xact})"
    );
    assert_eq!(count_results(&mut db.admin, 1), 12);

    // Switch to keep=2: exactly 2 newest per kind (6 results total) remain.
    for _ in 0..4 {
        let (r, _) = run_pass_paced(
            &mut db.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(2)),
            &mut state,
            &mut pace,
        )
        .unwrap();
        if !r.more_work() {
            break;
        }
    }
    assert_eq!(count_results(&mut db.admin, 1), 6);

    // Switch to keep=1: exactly 1 newest per kind (3 results total) remain.
    for _ in 0..4 {
        let (r, _) = run_pass_paced(
            &mut db.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut state,
            &mut pace,
        )
        .unwrap();
        if !r.more_work() {
            break;
        }
    }
    assert_eq!(count_results(&mut db.admin, 1), 3);
    assert!(
        count_inputs(&mut db.admin, 1) < 20,
        "orphan inputs should be swept"
    );
}

#[test]
fn executor_result_job_orphan_order_and_stop_at_first_refusal() {
    let mut db = Db::fresh("refusal_stop");
    let votes = export_votes();
    let updates = recorded_updates(RESTART);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut state = RetentionState::default();

    // Update 6 starts the replacement chains. Stop there so keep=1 protects
    // all their results. At update 7 the active repness root's result could
    // go before the published tail, depending on the two roots' UUID order.
    for u in updates.iter().take(6) {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings, None, &mut state);
    }

    // Find the ended repness root (its tail is the first whole job planned
    // downstream-first!) and its parent k-means + PCA roots.
    let ended_rep_root: Uuid = db
        .admin
        .query_one(
            "SELECT root_job_id FROM public.math_job_chains \
             WHERE env=$1 AND zid=1 AND kind='math_repness' AND state <> 'active' \
             ORDER BY created_at LIMIT 1",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    let ended_rep_tail: Uuid = db
        .admin
        .query_one(
            "SELECT job_id FROM public.math_job_results \
             WHERE env=$1 AND root_job_id=$2 ORDER BY order_key DESC, job_id LIMIT 1",
            &[&ENV, &ended_rep_root],
        )
        .unwrap()
        .get(0);
    let ended_km_root: Uuid = db
        .admin
        .query_one(
            "SELECT root_job_id FROM public.math_job_chains \
             WHERE env=$1 AND zid=1 AND kind='math_kmeans' AND state <> 'active' \
             ORDER BY created_at LIMIT 1",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    let ended_pca_root: Uuid = db
        .admin
        .query_one(
            "SELECT root_job_id FROM public.math_job_chains \
             WHERE env=$1 AND zid=1 AND kind='math_pca' AND state <> 'active' \
             ORDER BY created_at LIMIT 1",
            &[&ENV],
        )
        .unwrap()
        .get(0);

    // Pin the ended repness tail's run as published so math_job_delete returns 'published'!
    db.admin
        .execute(
            "UPDATE public.polis_queue_heads h              SET published_run_id = q.run_id, published_generation = h.requested_generation, published_sha256 = repeat('a', 64)              FROM public.polis_queue_jobs q, public.polis_queue_runs r              WHERE q.env=$1 AND q.job_id=$2                AND r.env=q.env AND r.run_id=q.run_id                AND h.env=r.env AND h.product_key=r.product_key",
            &[&ENV, &ended_rep_tail],
        )
        .unwrap();

    // Allow the pass to reach the refusal even on a busy database.
    let mut policy = PassPolicy::new(keep_n(1));
    policy.pass_limit = Duration::from_secs(5);
    let mut pace = Pace::none();
    let (rep, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
    assert_eq!(rep.outcome, PassOutcome::Completed);
    assert!(rep.committed_removals.is_empty());
    assert!(rep.summary_line().ends_with(" debt=true"));
    let (refused_id, refusal_code) = rep
        .stopped_on_refusal
        .expect("expected refusal on labelled repness tail");
    assert_eq!(refused_id, ended_rep_tail);
    assert_eq!(refusal_code, "published");
    assert!(state.refused_jobs.contains(&ended_rep_tail));

    // Savepoint rollback MUST restore the refused job's result row intact!
    let rep_result_alive: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &ended_rep_tail],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        rep_result_alive, 1,
        "refused job's result must be restored by savepoint rollback"
    );

    // Stop-at-first-refusal MUST protect parent k-means and PCA roots from
    // being deleted in the same pass!
    let parent_roots_alive: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_admissions \
             WHERE env=$1 AND job_id = ANY($2::uuid[])",
            &[&ENV, &vec![ended_km_root, ended_pca_root]],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        parent_roots_alive, 2,
        "parent k-means and PCA roots must remain intact after child refusal"
    );
}

#[test]
fn executor_cleanup_failure_never_rolls_back_completed_job() {
    let mut db = Db::fresh("cleanup_fail_iso");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("1");

    // Seed 2 updates first so update 3 has removable history.
    let mut st = RetentionState::default();
    for u in &updates[..2] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings, None, &mut st);
    }

    // Write tick 3 and admit PCA job.
    let u3 = &updates[2];
    write_math_main(
        &mut db.admin,
        1,
        u3.tick,
        &u3.document,
        votes[u3.votes - 1].created,
    );
    worker.admit(&settings).unwrap();

    // Hold the conversation advisory lock on a second session so retention hits LockHeld,
    // while `drive()` claims, runs, and commits the math job!
    let mut holder = db.worker_client();
    let mut htx = holder
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .unwrap();
    assert!(store::try_lock_conversation(&mut htx, ENV, 1).unwrap());

    // Claim and finish tick 3 PCA job while lock is held.
    let pass = worker.pass().unwrap();
    let job_id = match pass {
        Pass::Ran {
            job_id,
            outcome: Outcome::Succeeded,
        } => job_id,
        other => panic!("expected succeeded job, got {other:?}"),
    };
    assert_eq!(worker.take_succeeded_math_zid(), Some(1));

    // Attempt retention while lock is held: returns LockHeld, NEVER touches committed job!
    let mut pace = Pace::none();
    let (rep, _) = worker
        .retain_pass(
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut st,
            &mut pace,
        )
        .unwrap();
    assert!(matches!(
        rep.outcome,
        PassOutcome::LockHeld { consecutive: 1 }
    ));
    assert!(st.owed.contains(&1));

    // Verify completed job's result and succeeded queue state remain committed!
    let res_ok: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &job_id],
        )
        .unwrap()
        .get(0);
    let q_state: String = db
        .admin
        .query_one(
            "SELECT state FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &job_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(res_ok, 1);
    assert_eq!(q_state, "succeeded");
    htx.rollback().unwrap();
}

#[test]
fn quiet_conversation_drains_backlog_without_another_success_and_unlisted_untouched() {
    let mut db = Db::fresh("quiet_drain");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    let both = settings_for(&[1, 2]);

    // Build backlog: 6 updates (18 results) on conv 1 and 4 updates (12 results) on conv 2.
    for u in &updates[..6] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings_for(&[1]), None, &mut st);
    }
    for u in &updates[..4] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 2, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings_for(&[2]), None, &mut st);
    }
    assert_eq!(count_results(&mut db.admin, 1), 18);
    assert_eq!(count_results(&mut db.admin, 2), 12);

    // Run drive() listing ONLY conv 1 with keep=1 and NO new math updates!
    let cfg = db.config("1");
    let mut w1 = math::start(&cfg, Steps::built()).unwrap();
    let mut prog = Built::with_keep(Steps::built, Some(settings_for(&[1])), keep_n(1));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reader = stop_flag.clone();
    let admin_check_url = url_for(&db.name, "postgres");
    let stopper = thread::spawn(move || {
        let mut c = Client::connect(&admin_check_url, NoTls).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let n: i64 = c
                .query_one(
                    "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND zid=1",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            if n == 3 {
                thread::sleep(Duration::from_millis(150));
                stop_flag.store(true, Ordering::Relaxed);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        stop_flag.store(true, Ordering::Relaxed);
    });
    let stop: math::Stop = Arc::new(move || stop_reader.load(Ordering::Relaxed));
    assert_eq!(math::drive(&cfg, &mut w1, &mut prog, &stop), 0);
    stopper.join().unwrap();

    // Conv 1 drained cleanly to 3 results without any new math job!
    assert_eq!(count_results(&mut db.admin, 1), 3);
    // Unlisted conv 2 remained 100% untouched!
    assert_eq!(count_results(&mut db.admin, 2), 12);

    // Now re-list conv 2 (both listed) and verify conv 2 catches up cleanly!
    let mut prog2 = Built::with_keep(Steps::built, Some(both), keep_n(1));
    let stop_flag2 = Arc::new(AtomicBool::new(false));
    let stop_reader2 = stop_flag2.clone();
    let admin_check_url2 = url_for(&db.name, "postgres");
    let stopper2 = thread::spawn(move || {
        let mut c = Client::connect(&admin_check_url2, NoTls).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let n: i64 = c
                .query_one(
                    "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND zid=2",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            if n == 3 {
                thread::sleep(Duration::from_millis(150));
                stop_flag2.store(true, Ordering::Relaxed);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        stop_flag2.store(true, Ordering::Relaxed);
    });
    let stop2: math::Stop = Arc::new(move || stop_reader2.load(Ordering::Relaxed));
    assert_eq!(math::drive(&cfg, &mut w1, &mut prog2, &stop2), 0);
    stopper2.join().unwrap();
    assert_eq!(count_results(&mut db.admin, 2), 3);
}

#[test]
fn strict_60ms_budget_and_never_sleeps_under_lock() {
    let mut db = Db::fresh("never_sleep_lock");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    for u in &updates[..4] {
        write_math_main(
            &mut db.admin,
            1,
            u.tick,
            &u.document,
            votes[u.votes - 1].created,
        );
        run_one_update(&mut worker, &settings, None, &mut st);
    }

    // Inside the Pace sleeper callback, connect a second session and verify
    // `try_lock_conversation` succeeds immediately (proving COMMIT released
    // the conversation lock BEFORE sleeping!).
    let probe_url = db.worker_url();
    let lock_free_during_sleep = Arc::new(AtomicBool::new(false));
    let sleeps = Arc::new(AtomicUsize::new(0));
    let lf = lock_free_during_sleep.clone();
    let sl = sleeps.clone();
    let mut pace = Pace::new(
        1,
        Box::new(move |_dur| {
            sl.fetch_add(1, Ordering::Relaxed);
            let mut probe = Client::connect(&probe_url, NoTls).unwrap();
            let mut tx = probe
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()
                .unwrap();
            let ok = store::try_lock_conversation(&mut tx, ENV, 1).unwrap();
            tx.rollback().unwrap();
            lf.store(ok, Ordering::Relaxed);
            true
        }),
    )
    .with_bounds(RETAIN_PASS_LIMIT, Duration::from_secs(60));

    let (rep, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(1)),
        &mut st,
        &mut pace,
    )
    .unwrap();
    assert_eq!(rep.outcome, PassOutcome::Completed);
    assert!(rep.committed_whole_jobs + rep.committed_result_only > 0);
    assert!(sleeps.load(Ordering::Relaxed) >= 1);
    assert!(
        lock_free_during_sleep.load(Ordering::Relaxed),
        "conversation lock MUST be released before Pace sleeps"
    );

    // Zero-budget pass fails closed with TimeLimit and deletes 0 rows.
    let before = count_results(&mut db.admin, 1);
    let mut zero_pol = PassPolicy::new(keep_n(1));
    zero_pol.pass_limit = Duration::ZERO;
    let mut nopace = Pace::none();
    let (zrep, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        zero_pol,
        &mut st,
        &mut nopace,
    )
    .unwrap();
    assert_eq!(
        zrep.outcome,
        PassOutcome::NoPlan(NoPlan(PlanRead::Chains, Failure::TimeLimit))
    );
    assert_eq!(count_results(&mut db.admin, 1), before);
}

// ============================================================================
// 1c-i: Admission Revalidation, Lock Fairness, and Mid-Pass Finish Races
// ============================================================================

#[test]
fn admit_pca_revalidates_after_slow_capture_under_conversation_lock() {
    let mut db = Db::fresh("admit_pca_reval");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    write_math_main(
        &mut db.admin,
        1,
        updates[0].tick,
        &updates[0].document,
        votes[updates[0].votes - 1].created,
    );
    run_one_update(&mut worker, &settings, None, &mut st);

    // Case A: math_main row vanishes while slow capture runs -> revalidation under lock skips.
    write_math_main(
        &mut db.admin,
        1,
        updates[1].tick,
        &updates[1].document,
        votes[updates[1].votes - 1].created,
    );
    let due_list = due::due(&mut db.worker, &settings).unwrap().due;
    let pca_due = due_list
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    let mut side = db.admin_client();
    let mut cont = Contention::default();
    let (acted, _) =
        admission::act_with_hooks(&mut db.worker, &settings, &pca_due, &mut cont, &mut || {
            side.execute("DELETE FROM public.math_main WHERE zid=1", &[])
                .unwrap();
        })
        .unwrap();
    assert!(
        matches!(acted.outcome, admission::Outcome::Skipped(ref s) if s.contains("no math_main row")),
        "expected stale source skip, got {acted:?}"
    );

    // Case B: predecessor PCA result deleted while slow capture runs -> revalidation skips.
    write_math_main(
        &mut db.admin,
        1,
        updates[1].tick,
        &updates[1].document,
        votes[updates[1].votes - 1].created,
    );
    let due_list = due::due(&mut db.worker, &settings).unwrap().due;
    let pca_due = due_list
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    let prev_pca_id: Uuid = side
        .query_one(
            "SELECT job_id FROM public.math_job_results r \
             JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
             WHERE r.env=$1 AND r.zid=1 AND c.kind='math_pca' LIMIT 1",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    let (acted, _) =
        admission::act_with_hooks(&mut db.worker, &settings, &pca_due, &mut cont, &mut || {
            side.execute(
                "DELETE FROM public.math_job_results WHERE env=$1 AND job_id=$2",
                &[&ENV, &prev_pca_id],
            )
            .unwrap();
        })
        .unwrap();
    assert!(
        matches!(acted.outcome, admission::Outcome::Skipped(_)),
        "expected skip when predecessor disappeared during capture, got {acted:?}"
    );
}

#[test]
fn admit_downstream_revalidates_newest_upstream_folded_in_and_skip_count() {
    let mut db = Db::fresh("admit_down_reval");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();

    // Update 1 completes all 3 kinds.
    write_math_main(
        &mut db.admin,
        1,
        updates[0].tick,
        &updates[0].document,
        votes[updates[0].votes - 1].created,
    );
    run_one_update(&mut worker, &settings, None, &mut st);

    // Update 2: run PCA only so k-means is due for tick 2.
    write_math_main(
        &mut db.admin,
        1,
        updates[1].tick,
        &updates[1].document,
        votes[updates[1].votes - 1].created,
    );
    worker.admit(&settings).unwrap();
    assert!(matches!(
        worker.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));

    // Read k-means Due for tick 2, then pause before lock while update 3 PCA finishes!
    let due_km = due::due(&mut db.worker, &settings)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Kmeans)
        .unwrap();
    let mut worker_side = db.start_worker("all");
    let mut cont = Contention::default();
    let u3_ts = votes[updates[2].votes - 1].created;
    let u3_tick = updates[2].tick;
    let u3_doc = updates[2].document.clone();
    let mut admin_side = db.admin_client();
    let (acted, _) =
        admission::act_with_hooks(&mut db.worker, &settings, &due_km, &mut cont, &mut || {
            // Finish PCA tick 3 before k-means tick 2 acquires the conversation lock!
            write_math_main(&mut admin_side, 1, u3_tick, &u3_doc, u3_ts);
            let due_pca = due::due(&mut admin_side, &settings)
                .unwrap()
                .due
                .into_iter()
                .find(|d| d.view.kind == MathKind::Pca)
                .unwrap();
            admission::act(&mut admin_side, &settings, &due_pca).unwrap();
            assert!(matches!(
                worker_side.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ));
        })
        .unwrap();
    // Check (b): upstream is no longer the newest!
    assert!(
        matches!(acted.outcome, admission::Outcome::Skipped(ref s) if s.contains("no longer the newest")),
        "expected check (b) newest-upstream skip, got {acted:?}"
    );

    // Check (c): intervening skip count changed! Read k-means Due for tick 3
    // (between = 1 because PCA tick 2 is strictly between tick 1 and tick 3),
    // delete PCA tick 2 result before lock -> between drops from 1 to 0!
    let due_km3 = due::due(&mut db.worker, &settings)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Kmeans)
        .unwrap();
    assert_eq!(due_km3.view.upstream.as_ref().unwrap().between, 1);
    let pca_tick2_id: Uuid = admin_side
        .query_one(
            "SELECT r.job_id FROM public.math_job_results r \
             JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
             WHERE r.env=$1 AND r.zid=1 AND c.kind='math_pca' AND r.order_key=$2",
            &[&ENV, &updates[1].tick],
        )
        .unwrap()
        .get(0);
    // Keep a copy of the row so we can restore it after testing check (c).
    let (acted_c, _) =
        admission::act_with_hooks(&mut db.worker, &settings, &due_km3, &mut cont, &mut || {
            admin_side
                .execute(
                    "UPDATE public.math_job_results SET order_key = 0 \
                     WHERE env=$1 AND job_id=$2",
                    &[&ENV, &pca_tick2_id],
                )
                .unwrap();
        })
        .unwrap();
    admin_side
        .execute(
            "UPDATE public.math_job_results SET order_key = $3 WHERE env=$1 AND job_id=$2",
            &[&ENV, &pca_tick2_id, &updates[1].tick],
        )
        .unwrap();
    assert!(
        matches!(acted_c.outcome, admission::Outcome::Skipped(ref s) if s.contains("skipped updates changed")),
        "expected check (c) skip-count mismatch, got {acted_c:?}"
    );

    // Now let k-means tick 3 actually admit and succeed so Repness tick 3 is due,
    // and test check (a): deleting the folded_in PCA result referenced by k-means tick 3's RunRecord!
    worker.admit(&settings).unwrap();
    assert!(matches!(
        worker.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let due_rep = due::due(&mut db.worker, &settings)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Repness)
        .unwrap();
    let km_input_digest: String = admin_side
        .query_one(
            "SELECT input_digest FROM public.math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &due_rep.view.upstream.as_ref().unwrap().job_id],
        )
        .unwrap()
        .get(0);
    let rec_bytes: Vec<u8> = admin_side
        .query_one(
            "SELECT body FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &km_input_digest],
        )
        .unwrap()
        .get(0);
    let rec_val: Value = serde_json::from_slice(&rec_bytes).unwrap();
    let folded_id = Uuid::parse_str(rec_val["folded_in"]["job_id"].as_str().unwrap()).unwrap();
    let (acted_a, _) =
        admission::act_with_hooks(&mut db.worker, &settings, &due_rep, &mut cont, &mut || {
            admin_side
                .execute(
                    "DELETE FROM public.math_job_results WHERE env=$1 AND job_id=$2",
                    &[&ENV, &folded_id],
                )
                .unwrap();
        })
        .unwrap();
    assert!(
        matches!(acted_a.outcome, admission::Outcome::Skipped(ref s) if s.contains("bound to is gone")),
        "expected check (a) folded_in bound skip, got {acted_a:?}"
    );
}

#[test]
fn refuse_takes_conversation_lock_and_retries_cleanly() {
    let mut db = Db::fresh("refuse_lock");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    // Write a capture larger than max_capture_bytes to force a refusal!
    let u = &updates[0];
    write_math_main(
        &mut db.admin,
        1,
        u.tick,
        &u.document,
        votes[u.votes - 1].created,
    );
    let mut settings = settings_for(&[1]);
    settings.max_capture_bytes = 64; // smaller than any real capture

    // Session 2 holds the conversation advisory lock.
    let mut holder = db.worker_client();
    let mut htx = holder
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .unwrap();
    assert!(store::try_lock_conversation(&mut htx, ENV, 1).unwrap());

    let mut cont = Contention::default();
    let due = due::due(&mut db.worker, &settings).unwrap().due;
    let (acted, _) =
        admission::act_with_contention(&mut db.worker, &settings, &due[0], &mut cont).unwrap();
    assert!(
        matches!(acted.outcome, admission::Outcome::Skipped(ref s) if s.starts_with(LOCK_HELD_PREFIX)),
        "refusal must skip under held conversation lock, got {acted:?}"
    );
    assert_eq!(cont.consecutive_skips(1), 1);

    // Release lock -> refusal now commits cleanly!
    htx.rollback().unwrap();
    let (acted2, _) =
        admission::act_with_contention(&mut db.worker, &settings, &due[0], &mut cont).unwrap();
    assert!(
        matches!(acted2.outcome, admission::Outcome::Refused(_)),
        "expected Refused once lock released, got {acted2:?}"
    );
    assert_eq!(cont.consecutive_skips(1), 0);
}

#[test]
fn repeated_lock_collisions_wait_on_fourth_and_never_multiply_pace_sleep() {
    let mut db = Db::fresh("lock_fairness");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);
    write_math_main(
        &mut db.admin,
        1,
        updates[0].tick,
        &updates[0].document,
        votes[updates[0].votes - 1].created,
    );

    let settings = settings_for(&[1]);
    let holder_url = db.worker_url();
    let (tx_locked, rx_locked) = mpsc::channel();
    let (tx_release, rx_release) = mpsc::channel();
    let holder_handle = thread::spawn(move || {
        let mut holder = Client::connect(&holder_url, NoTls).unwrap();
        let mut htx = holder
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .start()
            .unwrap();
        assert!(store::try_lock_conversation(&mut htx, ENV, 1).unwrap());
        tx_locked.send(()).unwrap();
        rx_release.recv().unwrap();
        thread::sleep(Duration::from_millis(350));
        htx.commit().unwrap();
    });
    rx_locked.recv().unwrap();

    let mut cont = Contention::default();
    let recorded_waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
    let rw = recorded_waits.clone();
    let mut pace = Pace::new(
        3,
        Box::new(move |d| {
            rw.lock().unwrap().push(d);
            true
        }),
    );

    // Attempts 1, 2, 3: non-blocking try-lock skips, ZERO errors, NOT set aside!
    for expected_skip in 1..=3 {
        let rep =
            admission::pass_paced_with_contention(&mut db.worker, &settings, &mut pace, &mut cont)
                .unwrap();
        assert!(rep.failed.is_empty() && rep.database.is_none());
        assert_eq!(cont.consecutive_skips(1), expected_skip);
        assert!(
            matches!(
                rep.acted.first().map(|a| &a.outcome),
                Some(admission::Outcome::Skipped(s)) if s.starts_with(LOCK_HELD_PREFIX)
            ),
            "attempt {expected_skip}: {rep:?}"
        );
        assert!(!pace.is_aside(&due::about(MathKind::Pca, 1)));
    }

    // Attempt 4: waits up to 3s. Holder commits after 350ms -> 4th attempt wins
    // the lock, admits the job, clears skips, and Pace MUST NOT multiply the 350ms wait!
    recorded_waits.lock().unwrap().clear();
    tx_release.send(()).unwrap();
    let t0 = Instant::now();
    let rep4 =
        admission::pass_paced_with_contention(&mut db.worker, &settings, &mut pace, &mut cont)
            .unwrap();
    let elapsed = t0.elapsed();
    holder_handle.join().unwrap();

    assert!(
        elapsed >= Duration::from_millis(250),
        "4th attempt should have waited for lock release ({elapsed:?})"
    );
    assert_eq!(cont.consecutive_skips(1), 0);
    assert!(
        matches!(
            rep4.acted.first().map(|a| &a.outcome),
            Some(admission::Outcome::Admitted(_))
        ),
        "4th attempt should have admitted once lock released: {rep4:?}"
    );
    // Max pace sleep must NOT be 3 * 350ms = 1050ms!
    let max_pace = recorded_waits
        .lock()
        .unwrap()
        .iter()
        .copied()
        .max()
        .unwrap_or(Duration::ZERO);
    assert!(
        max_pace < Duration::from_millis(600),
        "pace must exclude lock-wait duration (got max_pace={max_pace:?})"
    );
}

#[test]
fn finish_between_newest_and_candidate_reads_and_during_sweep_is_safe() {
    let mut db = Db::fresh("finish_mid_pass");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();

    // Run 3 complete updates (ticks 1, 2, 3).
    for u in &updates[..3] {
        write_math_main(
            &mut db.admin,
            1,
            u.tick,
            &u.document,
            votes[u.votes - 1].created,
        );
        run_one_update(&mut worker, &settings, None, &mut st);
    }

    // Admit tick 4 PCA (leave it unfinished as tail U!), then run retention with
    // a barrier at PassStage::AfterNewest where Session 2 finishes tick 4 PCA!
    write_math_main(
        &mut db.admin,
        1,
        updates[3].tick,
        &updates[3].document,
        votes[updates[3].votes - 1].created,
    );
    let rep_adm = worker.admit(&settings).unwrap();
    let tick4_pca_id = rep_adm
        .acted
        .iter()
        .find_map(|a| match &a.outcome {
            admission::Outcome::Admitted(ad) => Some(ad.job_id),
            _ => None,
        })
        .unwrap();

    let cfg2 = db.config("all");
    let mut finisher = math::start(&cfg2, Steps::built()).unwrap();
    let mut pace = Pace::none();
    let finished_at_barrier = Arc::new(AtomicBool::new(false));
    let fab = finished_at_barrier.clone();
    let mut hook_pol = PassPolicy::new(keep_n(1));
    hook_pol.pass_limit = Duration::from_secs(5);
    let (rep, _) = run_pass_paced_with_hook(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        hook_pol,
        &mut st,
        &mut pace,
        &mut |stage| {
            if stage == PassStage::AfterNewest {
                // Session 2 runs and commits tick 4 PCA RIGHT BETWEEN newest-N and candidates!
                match finisher.pass().unwrap() {
                    Pass::Ran {
                        job_id,
                        outcome: Outcome::Succeeded,
                    } => {
                        assert_eq!(job_id, tick4_pca_id);
                        fab.store(true, Ordering::Relaxed);
                    }
                    other => panic!("expected tick 4 PCA finish at barrier, got {other:?}"),
                }
            }
        },
    )
    .unwrap();
    assert!(finished_at_barrier.load(Ordering::Relaxed));
    assert_eq!(rep.outcome, PassOutcome::Completed);

    // Tick 4 PCA's newly committed result MUST be intact (frozen in U)!
    let t4_alive: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &tick4_pca_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(t4_alive, 1, "mid-pass finished job must survive intact");

    // And the rest of tick 4 (real k-means and repness continuations!) must succeed cleanly!
    for _ in 0..2 {
        worker.admit(&settings).unwrap();
        assert!(matches!(
            worker.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        ));
    }

    // Now test PassStage::BeforeSweep: finish tick 5 PCA right before Ts runs ->
    // Ts's under-lock NOT EXISTS(math_job_results WHERE input_digest=...) keeps its run record!
    write_math_main(
        &mut db.admin,
        1,
        updates[4].tick,
        &updates[4].document,
        votes[updates[4].votes - 1].created,
    );
    worker.admit(&settings).unwrap();
    let mut t5_id = None;
    let (rep2, _) = run_pass_paced_with_hook(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        hook_pol,
        &mut st,
        &mut pace,
        &mut |stage| {
            if stage == PassStage::BeforeSweep {
                match finisher.pass().unwrap() {
                    Pass::Ran {
                        job_id,
                        outcome: Outcome::Succeeded,
                    } => t5_id = Some(job_id),
                    other => panic!("expected tick 5 PCA finish before sweep, got {other:?}"),
                }
            }
        },
    )
    .unwrap();
    assert_eq!(rep2.outcome, PassOutcome::Completed);
    let t5_id = t5_id.unwrap();
    let t5_input_alive: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_results r \
             JOIN public.math_job_inputs i \
               ON i.env=r.env AND i.zid=r.zid AND i.digest=r.input_digest \
             WHERE r.env=$1 AND r.job_id=$2",
            &[&ENV, &t5_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        t5_input_alive, 1,
        "run record inserted during BeforeSweep must survive Ts"
    );
}

// ============================================================================
// 1c-ii: Shared-Input Sweep, Immutable Atoms, Fail-Closed Sweep, Crash/Restart
// ============================================================================

#[test]
fn input_sweep_preserves_atoms_routing_inputs_and_prevents_reuse_race() {
    let mut db = Db::fresh("sweep_atoms");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    for u in &updates[..3] {
        write_math_main(
            &mut db.admin,
            1,
            u.tick,
            &u.document,
            votes[u.votes - 1].created,
        );
        run_one_update(&mut worker, &settings, None, &mut st);
    }

    // Insert: (1) an ordinary orphan input, (2) 000056 topic-report immutable atom,
    // (3) 000058 blocs immutable atom, (4) a routing_weights job's chain+input on zid=1!
    let orphan_body = b"{\"schema\":\"polis-math.capture/1\",\"orphan\":true}";
    let orphan_digest = sha256_hex(orphan_body);
    let atom56_body = b"{\"schema\":\"polis-topic-report.inputs/1\",\"inputs\":{}}";
    let atom56_digest = sha256_hex(atom56_body);
    let atom58_body = b"{\"schema\":\"polis-blocs.inputs/1\",\"inputs\":{}}";
    let atom58_digest = sha256_hex(atom58_body);
    for (d, b) in [
        (&orphan_digest, &orphan_body[..]),
        (&atom56_digest, &atom56_body[..]),
        (&atom58_digest, &atom58_body[..]),
    ] {
        db.admin
            .execute(
                "INSERT INTO public.math_job_inputs(env, zid, digest, body) \
                 VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
                &[&ENV, d, &b],
            )
            .unwrap();
    }

    // Admit a routing_weights job on the same conversation zid=1 with its own unique input!
    let routing_input = b"{\"schema\":\"polis-routing.capture/1\",\"zid\":1}";
    let routing_digest = sha256_hex(routing_input);
    let routing_key = ChainKey::parse(&sha256_hex(b"routing:test:1")).unwrap();
    let routing_manifest = json!({
        "schema": "polis-math.routing-admission/1",
        "kind": "routing_weights",
        "zid": 1,
        "math_env": LABEL,
        "chain_key": routing_key.as_str(),
        "capture": { "sha256": routing_digest },
        "refused": null
    });
    let routing_req = AdmitRequest {
        zid: 1,
        kind: MathKind::RoutingWeights,
        chain_key: &routing_key,
        source_id: "tick:1;routing:test",
        order_key: 1,
        code_digest: &"a".repeat(64),
        priority: 1,
        max_attempts: 3,
        manifest: &serde_json::to_vec(&routing_manifest).unwrap(),
        expected_previous: None,
        inputs: &[routing_input],
        refused: None,
    };
    store::admit(&mut db.worker, ENV, &routing_req).unwrap();

    // Run retention until clean.
    let mut pace = Pace::none();
    for _ in 0..4 {
        let (r, _) = run_pass_paced(
            &mut db.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut st,
            &mut pace,
        )
        .unwrap();
        if !r.more_work() {
            break;
        }
    }

    let exists = |c: &mut Client, d: &str| -> bool {
        c.query_one(
            "SELECT count(*) FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &d],
        )
        .unwrap()
        .get::<_, i64>(0)
            == 1
    };
    assert!(
        !exists(&mut db.admin, &orphan_digest),
        "ordinary orphan must be swept"
    );
    assert!(
        exists(&mut db.admin, &atom56_digest),
        "000056 atom must survive"
    );
    assert!(
        exists(&mut db.admin, &atom58_digest),
        "000058 atom must survive"
    );
    assert!(
        exists(&mut db.admin, &routing_digest),
        "routing_weights input on zid=1 must survive"
    );

    // Verify ON CONFLICT DO NOTHING input-reuse race is serialized by the conversation lock:
    // re-insert an orphan digest, pause Ts right before sweep, launch a concurrent
    // store::admit_locked reusing that exact digest -> admit blocks on lock until Ts commits,
    // then re-inserts its own copy cleanly so the admitted job's input is present after both finish!
    let reused_body = b"{\"schema\":\"polis-routing.capture/1\",\"reused\":1}";
    let reused_digest = sha256_hex(reused_body);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) \
             VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &reused_digest, &&reused_body[..]],
        )
        .unwrap();

    let (tx_ready, rx_ready) = mpsc::channel();
    let adm_url = db.worker_url();
    let reused_d_clone = reused_digest.clone();
    let adm_thread = thread::spawn(move || {
        rx_ready.recv().unwrap();
        let mut c = Client::connect(&adm_url, NoTls).unwrap();
        let rk = ChainKey::parse(&sha256_hex(b"routing:reuse:1")).unwrap();
        let rm = serde_json::to_vec(&json!({
            "schema": "polis-math.routing-admission/1",
            "kind": "routing_weights",
            "zid": 1,
            "math_env": LABEL,
            "chain_key": rk.as_str(),
            "capture": { "sha256": reused_d_clone },
            "refused": null
        }))
        .unwrap();
        let req = AdmitRequest {
            zid: 1,
            kind: MathKind::RoutingWeights,
            chain_key: &rk,
            source_id: "tick:2;routing:reuse",
            order_key: 2,
            code_digest: &"b".repeat(64),
            priority: 1,
            max_attempts: 3,
            manifest: &rm,
            expected_previous: None,
            inputs: &[reused_body],
            refused: None,
        };
        store::admit_locked(&mut c, ENV, &req, &[], Some(3_000)).unwrap()
    });

    run_pass_paced_with_hook(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(1)),
        &mut st,
        &mut pace,
        &mut |stage| {
            if stage == PassStage::BeforeSweep {
                tx_ready.send(()).unwrap();
                thread::sleep(Duration::from_millis(60));
            }
        },
    )
    .unwrap();
    let adm_res = adm_thread.join().unwrap();
    assert!(matches!(adm_res, store::LockedAdmit::Admitted(_)));
    assert!(
        exists(&mut db.admin, &reused_digest),
        "input reused by serialized admit must exist after sweep + admit"
    );
}

#[test]
fn input_sweep_fails_closed_on_missing_or_corrupt_manifest_and_respects_200_bound() {
    let mut db = Db::fresh("sweep_fail_closed");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    for u in &updates[..2] {
        write_math_main(
            &mut db.admin,
            1,
            u.tick,
            &u.document,
            votes[u.votes - 1].created,
        );
        run_one_update(&mut worker, &settings, None, &mut st);
    }
    let orphan_body = b"{\"schema\":\"polis-math.capture/1\",\"orphan\":2}";
    let orphan_digest = sha256_hex(orphan_body);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) \
             VALUES ($1, 1, $2, $3)",
            &[&ENV, &orphan_digest, &&orphan_body[..]],
        )
        .unwrap();

    // Case A: delete one surviving admission's frame -> sweep MUST fail closed (0 inputs deleted)!
    let frame_row = db
        .admin
        .query_one(
            "SELECT digest, body FROM public.math_job_inputs \
             WHERE env=$1 AND zid=1 AND octet_length(body) <= 4096 \
               AND substring(body FROM 1 FOR 34) = convert_to('{\"schema\":\"polis-math.admission/1\"', 'UTF8') \
             ORDER BY digest LIMIT 1",
            &[&ENV],
        )
        .unwrap();
    let frame_digest: String = frame_row.get(0);
    let frame_body: Vec<u8> = frame_row.get(1);
    db.admin
        .execute(
            "DELETE FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &frame_digest],
        )
        .unwrap();
    let mut pace = Pace::none();
    let (rep_mf, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(10)), // keep all results so only sweep runs
        &mut st,
        &mut pace,
    )
    .unwrap();
    assert_eq!(rep_mf.sweep, SweepOutcome::Aborted("missing_frame"));
    let orphan_still: i64 = db
        .admin
        .query_one(
            "SELECT count(*) FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &orphan_digest],
        )
        .unwrap()
        .get(0);
    assert_eq!(orphan_still, 1, "missing_frame must delete 0 inputs");

    // Restore frame, then corrupt the manifest it points to -> malformed_manifest aborts sweep!
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3)",
            &[&ENV, &frame_digest, &frame_body],
        )
        .unwrap();
    let mut frame_obj: store::AdmissionFrame = serde_json::from_slice(&frame_body).unwrap();
    let bad_man_body = b"{not valid json";
    let bad_man_digest = sha256_hex(bad_man_body);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &bad_man_digest, &&bad_man_body[..]],
        )
        .unwrap();
    frame_obj.manifest_sha256 = bad_man_digest.clone();
    let bad_frame_body = serde_json::to_vec(&frame_obj).unwrap();
    let bad_frame_digest = sha256_hex(&bad_frame_body);
    db.admin
        .execute(
            "DELETE FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &frame_digest],
        )
        .unwrap();
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3)",
            &[&ENV, &bad_frame_digest, &bad_frame_body],
        )
        .unwrap();
    let (rep_mm, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(10)),
        &mut st,
        &mut pace,
    )
    .unwrap();
    assert_eq!(rep_mm.sweep, SweepOutcome::Aborted("malformed_manifest"));

    // Restore original frame and drop bad manifest -> now test >200 admission bound!
    db.admin
        .execute(
            "DELETE FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest = ANY($2::text[])",
            &[&ENV, &vec![bad_frame_digest, bad_man_digest]],
        )
        .unwrap();
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3)",
            &[&ENV, &frame_digest, &frame_body],
        )
        .unwrap();

    // Admit 205 real routing_weights root jobs on zid=1 via store::admit so total admissions > 200.
    let man_bytes =
        serde_json::to_vec(&json!({"schema": "polis-math.routing-admission/1"})).unwrap();
    let code_d = "c".repeat(64);
    for i in 0..205i64 {
        let rk = ChainKey::parse(&sha256_hex(format!("routing:bound:{i}").as_bytes())).unwrap();
        let src = format!("tick:{i};routing:b");
        let req = AdmitRequest {
            zid: 1,
            kind: MathKind::RoutingWeights,
            chain_key: &rk,
            source_id: &src,
            order_key: i,
            code_digest: &code_d,
            priority: 1,
            max_attempts: 3,
            manifest: &man_bytes,
            expected_previous: None,
            inputs: &[],
            refused: None,
        };
        store::admit(&mut db.worker, ENV, &req).unwrap();
    }

    let (rep_ob, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(1)),
        &mut st,
        &mut pace,
    )
    .unwrap();
    assert!(
        matches!(
            rep_ob.sweep,
            SweepOutcome::SkippedOverBound { admissions: 201 }
        ),
        "expected SkippedOverBound(201), got {:?}",
        rep_ob.sweep
    );
    // Job removal STILL succeeded even though sweep skipped!
    assert!(rep_ob.committed_whole_jobs + rep_ob.committed_result_only > 0);
}

#[test]
fn simulated_crash_mid_drain_recovers_cleanly_from_postgres_on_restart() {
    let mut db = Db::fresh("crash_restart");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    let settings = settings_for(&[1]);
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    // Build 8 updates = 24 jobs/results on conv 1.
    for u in &updates[..8] {
        write_math_main(
            &mut db.admin,
            1,
            u.tick,
            &u.document,
            votes[u.votes - 1].created,
        );
        run_one_update(&mut worker, &settings, None, &mut st);
    }
    assert_eq!(count_results(&mut db.admin, 1), 24);

    // Worker 1 executes ONE bounded pass (max 8 units), then crashes (all local state dropped)!
    let mut pace = Pace::none();
    let (first_rep, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        PassPolicy::new(keep_n(1)),
        &mut st,
        &mut pace,
    )
    .unwrap();
    assert_eq!(first_rep.outcome, PassOutcome::Completed);
    assert!(first_rep.committed_whole_jobs + first_rep.committed_result_only <= 8);
    assert!(
        count_results(&mut db.admin, 1) > 3,
        "backlog remains after 1 pass"
    );
    drop(st); // simulate process crash!

    // Fresh Worker 2 starts with brand-new empty RetentionState and drains the rest via drive()!
    let cfg = db.config("1");
    let mut w2 = math::start(&cfg, Steps::built()).unwrap();
    let mut prog = Built::with_keep(Steps::built, Some(settings), keep_n(1));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_reader = stop_flag.clone();
    let check_url = url_for(&db.name, "postgres");
    let stopper = thread::spawn(move || {
        let mut c = Client::connect(&check_url, NoTls).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            let n: i64 = c
                .query_one(
                    "SELECT count(*) FROM public.math_job_results WHERE env=$1 AND zid=1",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            if n == 3 {
                thread::sleep(Duration::from_millis(200));
                stop_flag.store(true, Ordering::Relaxed);
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        stop_flag.store(true, Ordering::Relaxed);
    });
    let stop: math::Stop = Arc::new(move || stop_reader.load(Ordering::Relaxed));
    assert_eq!(math::drive(&cfg, &mut w2, &mut prog, &stop), 0);
    stopper.join().unwrap();

    assert_eq!(count_results(&mut db.admin, 1), 3);
    assert_eq!(count_admissions(&mut db.admin, 1), 6); // 3 active roots + 3 newest tails (or 3 if root=tail)
}

// ============================================================================
// 1d: Exact Due/Skip Equality Between POLIS_JOBS_MATH_KEEP_RESULTS=1 and all
// ============================================================================

struct FailPcaStep;
impl Step for FailPcaStep {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }
    fn run(&self, _job: &JobContext, _read: Read) -> std::result::Result<Output, StepFailure> {
        Err(StepFailure::permanent("forced_replacement_failure"))
    }
}

fn due_signature(db: &mut Client, settings: &MathSettings) -> Vec<(MathKind, bool, usize)> {
    due::due(db, settings)
        .unwrap()
        .due
        .into_iter()
        .map(|d| {
            let is_after = matches!(d.start, Some(due::Start::After(_)));
            (d.view.kind, is_after, d.ends.len())
        })
        .collect()
}

fn admit_and_run_step_capturing_skips(
    worker: &mut math::Worker,
    settings: &MathSettings,
    policy: Option<PassPolicy>,
    state: &mut RetentionState,
) -> Vec<(MathKind, i64)> {
    let mut skips = Vec::new();
    for _ in 0..3 {
        let rep = worker.admit(settings).unwrap();
        assert!(
            rep.failed.is_empty() && rep.database.is_none(),
            "admit failed: {rep:?}"
        );
        for a in &rep.acted {
            if let admission::Outcome::Admitted(ad) = &a.outcome {
                skips.push((a.kind, ad.skipped_updates));
            }
        }
        match worker.pass().unwrap() {
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            } => {}
            other => panic!("expected succeeded step, got {other:?}"),
        }
        if let Some(p) = policy {
            let mut pace = Pace::none();
            let (r, _) = worker
                .retain_pass(ENV, LABEL, 1, p, state, &mut pace)
                .unwrap();
            assert!(matches!(
                r.outcome,
                PassOutcome::Completed | PassOutcome::NoChains
            ));
        }
    }
    skips
}

#[test]
fn due_and_skip_equality_between_keep_1_and_all_across_all_lifecycle_shapes() {
    let mut db_all = Db::fresh("eq_all");
    let mut db_one = Db::fresh("eq_one");
    let votes = export_votes();
    let restart_updates = recorded_updates(RESTART);

    let settings = settings_for(&[1]);
    let mut w_all = db_all.start_worker("all");
    let mut w_one = db_one.start_worker("1");
    let mut st_all = RetentionState::default();
    let mut st_one = RetentionState::default();
    let keep1 = Some(PassPolicy::new(keep_n(1)));

    // 1. Multi-tick updates including skipped update (ticks 0, 1, skip 2 -> 3, 4)
    //    followed by RESTART re-seed (updates 5, 6, 7)!
    for idx in [0usize, 1, 3, 4, 5, 6, 7] {
        let u = &restart_updates[idx];
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db_all.admin, 1, u.tick, &u.document, ts);
        write_math_main(&mut db_one.admin, 1, u.tick, &u.document, ts);

        assert_eq!(
            due_signature(&mut db_all.worker, &settings),
            due_signature(&mut db_one.worker, &settings),
            "due mismatch before update index {idx}"
        );
        let sk_all = admit_and_run_step_capturing_skips(&mut w_all, &settings, None, &mut st_all);
        let sk_one = admit_and_run_step_capturing_skips(&mut w_one, &settings, keep1, &mut st_one);
        assert_eq!(
            sk_all, sk_one,
            "skipped_updates mismatch at update index {idx}"
        );
    }
    // Drain any remaining ended chains on db_one to steady state.
    let mut pace = Pace::none();
    for _ in 0..4 {
        let (r, _) = run_pass_paced(
            &mut db_one.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut st_one,
            &mut pace,
        )
        .unwrap();
        if !r.more_work() {
            break;
        }
    }
    assert_eq!(count_results(&mut db_one.admin, 1), 3);
    assert!(count_results(&mut db_all.admin, 1) > 15);

    // 2. Legacy stripped chain: remove chain_past from newest PCA result on BOTH
    //    databases -> due rule supersedes and re-seeds identically on both!
    for admin in [&mut db_all.admin, &mut db_one.admin] {
        admin
            .execute(
                "UPDATE public.math_job_results SET facts = facts - 'chain_past' \
                 WHERE env=$1 AND zid=1",
                &[&ENV],
            )
            .unwrap();
    }
    let u8 = &restart_updates[8];
    let ts8 = votes[u8.votes - 1].created;
    write_math_main(&mut db_all.admin, 1, u8.tick, &u8.document, ts8);
    write_math_main(&mut db_one.admin, 1, u8.tick, &u8.document, ts8);
    assert_eq!(
        due_signature(&mut db_all.worker, &settings),
        due_signature(&mut db_one.worker, &settings),
        "legacy stripped chain due mismatch"
    );
    let sk_all = admit_and_run_step_capturing_skips(&mut w_all, &settings, None, &mut st_all);
    let sk_one = admit_and_run_step_capturing_skips(&mut w_one, &settings, keep1, &mut st_one);
    assert_eq!(sk_all, sk_one, "legacy re-seed skip mismatch");

    // 3. Tick reset with FAILED replacement root (tick drops to 1, PCA fails dead):
    //    previous last successful results MUST stay protected on db_one, and due
    //    state stays identical to db_all!
    let u0 = &restart_updates[0];
    let ts0 = votes[u0.votes - 1].created;
    write_math_main(&mut db_all.admin, 1, 1, &u0.document, ts0);
    write_math_main(&mut db_one.admin, 1, 1, &u0.document, ts0);
    assert_eq!(
        due_signature(&mut db_all.worker, &settings),
        due_signature(&mut db_one.worker, &settings),
        "tick-reset due mismatch"
    );
    let mut fail_all = db_all.start_worker_with("all", Steps::built().with(Box::new(FailPcaStep)));
    let mut fail_one = db_one.start_worker_with("1", Steps::built().with(Box::new(FailPcaStep)));
    fail_all.admit(&settings).unwrap();
    fail_one.admit(&settings).unwrap();
    assert!(matches!(
        fail_all.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Failed { .. },
            ..
        }
    ));
    assert!(matches!(
        fail_one.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Failed { .. },
            ..
        }
    ));
    // Run retention on db_one after the failed replacement: MUST keep last
    // successful result for EVERY kind (PCA, k-means, repness = 3 results)!
    for _ in 0..3 {
        run_pass_paced(
            &mut db_one.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut st_one,
            &mut pace,
        )
        .unwrap();
    }
    assert_eq!(
        count_results(&mut db_one.admin, 1),
        3,
        "failed replacement after tick reset must never lose last successful results"
    );
    assert_eq!(
        due_signature(&mut db_all.worker, &settings),
        due_signature(&mut db_one.worker, &settings),
        "post-failed-reset due mismatch"
    );

    // 4. Subsequent tick 2 succeeds after reset -> replaces cleanly on both DBs,
    //    and rollback (1 -> all) + roll-forward (all -> 1) stay identical!
    let u1 = &restart_updates[1];
    let ts1 = votes[u1.votes - 1].created;
    write_math_main(&mut db_all.admin, 1, 2, &u1.document, ts1);
    write_math_main(&mut db_one.admin, 1, 2, &u1.document, ts1);
    let sk_all = admit_and_run_step_capturing_skips(&mut w_all, &settings, None, &mut st_all);
    // Rollback db_one temporarily to keep=all for this update, then roll forward to keep=1!
    let sk_one = admit_and_run_step_capturing_skips(&mut w_one, &settings, None, &mut st_one);
    assert_eq!(sk_all, sk_one);
    for _ in 0..4 {
        let (r, _) = run_pass_paced(
            &mut db_one.worker,
            ENV,
            LABEL,
            1,
            PassPolicy::new(keep_n(1)),
            &mut st_one,
            &mut pace,
        )
        .unwrap();
        if !r.more_work() {
            break;
        }
    }
    assert_eq!(count_results(&mut db_one.admin, 1), 3);

    // 5. Two concurrent worker processes racing on db_one with keep=1 across two updates!
    let u9 = &restart_updates[9];
    let ts9 = votes[u9.votes - 1].created;
    write_math_main(&mut db_all.admin, 1, 3, &u9.document, ts9);
    write_math_main(&mut db_one.admin, 1, 3, &u9.document, ts9);
    let sk_all_final = admit_and_run_step_capturing_skips(&mut w_all, &settings, None, &mut st_all);

    let cfg_a = db_one.config("1");
    let cfg_b = db_one.config("1");
    let stop_two = Arc::new(AtomicBool::new(false));
    let s1 = stop_two.clone();
    let s2 = stop_two.clone();
    let set_a = settings.clone();
    let set_b = settings.clone();
    let t_a = thread::spawn(move || {
        let mut wa = math::start(&cfg_a, Steps::built()).unwrap();
        let mut pa = Built::with_keep(Steps::built, Some(set_a), keep_n(1));
        let stop: math::Stop = Arc::new(move || s1.load(Ordering::Relaxed));
        math::drive(&cfg_a, &mut wa, &mut pa, &stop)
    });
    let t_b = thread::spawn(move || {
        let mut wb = math::start(&cfg_b, Steps::built()).unwrap();
        let mut pb = Built::with_keep(Steps::built, Some(set_b), keep_n(1));
        let stop: math::Stop = Arc::new(move || s2.load(Ordering::Relaxed));
        math::drive(&cfg_b, &mut wb, &mut pb, &stop)
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let done: i64 = db_one
            .admin
            .query_one(
                "SELECT count(*) FROM public.math_job_results r \
                 JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
                 WHERE r.env=$1 AND r.zid=1 AND c.kind='math_repness' AND r.order_key=3",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        if done == 1 && count_results(&mut db_one.admin, 1) == 3 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    stop_two.store(true, Ordering::Relaxed);
    assert_eq!(t_a.join().unwrap(), 0);
    assert_eq!(t_b.join().unwrap(), 0);
    assert!(!sk_all_final.is_empty());
    assert_eq!(count_results(&mut db_one.admin, 1), 3);
    assert_eq!(
        due_signature(&mut db_all.worker, &settings),
        due_signature(&mut db_one.worker, &settings),
        "post-two-worker due mismatch"
    );
}

// ============================================================================
// 1e: Comparison & Observation Preservation Under Immediate Concurrent Pruning
// ============================================================================

fn normalize_obs_line(raw: &str) -> Value {
    let mut v: Value = serde_json::from_str(raw).unwrap();
    // Strip timing & random job_id/chain UUIDs (keep first_chain presence & equality across ticks!).
    if let Some(obj) = v.as_object_mut() {
        obj.remove("read_ms");
        obj.remove("compare_ms");
        obj.remove("job_id");
        obj.remove("chain");
    }
    v
}

#[test]
fn observation_and_comparison_preserved_even_when_second_remover_prunes_immediately() {
    let mut db_all = Db::fresh("obs_all");
    let mut db_pruned = Db::fresh("obs_pruned");
    let votes = export_votes();
    let updates = recorded_updates(RESTART);

    let settings = settings_for(&[1]);
    let lines_all = Arc::new(Mutex::new(Vec::<String>::new()));
    let lines_pruned = Arc::new(Mutex::new(Vec::<String>::new()));

    let mut w_all = db_all.start_worker("all");
    let la = lines_all.clone();
    w_all.observations_to(Box::new(move |l| la.lock().unwrap().push(l.to_owned())));

    let mut w_pruned = db_pruned.start_worker("1");
    let lp = lines_pruned.clone();
    w_pruned.observations_to(Box::new(move |l| lp.lock().unwrap().push(l.to_owned())));

    // Run a second remover aggressively on its own connection while w_pruned runs!
    let stop_remover = Arc::new(AtomicBool::new(false));
    let sr = stop_remover.clone();
    let rem_url = db_pruned.worker_url();
    let remover = thread::spawn(move || {
        let mut c = Client::connect(&rem_url, NoTls).unwrap();
        let mut st = RetentionState::default();
        let mut pace = Pace::none();
        while !sr.load(Ordering::Relaxed) {
            let _ = run_pass_paced(
                &mut c,
                ENV,
                LABEL,
                1,
                PassPolicy::new(keep_n(1)),
                &mut st,
                &mut pace,
            );
            thread::sleep(Duration::from_millis(5));
        }
    });

    let mut st_all = RetentionState::default();
    let mut st_pruned = RetentionState::default();
    for u in updates.iter().take(8) {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db_all.admin, 1, u.tick, &u.document, ts);
        write_math_main(&mut db_pruned.admin, 1, u.tick, &u.document, ts);

        run_one_update(&mut w_all, &settings, None, &mut st_all);
        run_one_update(
            &mut w_pruned,
            &settings,
            Some(PassPolicy::new(keep_n(1))),
            &mut st_pruned,
        );
    }

    stop_remover.store(true, Ordering::Relaxed);
    remover.join().unwrap();

    let obs_all = lines_all.lock().unwrap();
    let obs_pruned = lines_pruned.lock().unwrap();
    assert_eq!(obs_all.len(), 8);
    assert_eq!(obs_pruned.len(), 8);

    // Every update's comparison fields (verdict, judged, updates_since_seed,
    // skipped_since_seed, skipped_updates, differing, unexplained, window_reasons)
    // AND first_chain continuity MUST match verbatim!
    let mut first_chains_all = BTreeSet::new();
    let mut first_chains_pruned = BTreeSet::new();
    for (i, (a, p)) in obs_all.iter().zip(obs_pruned.iter()).enumerate() {
        let mut va = normalize_obs_line(a);
        let mut vp = normalize_obs_line(p);
        let fa = va["first_chain"].as_str().unwrap().to_owned();
        let fp = vp["first_chain"].as_str().unwrap().to_owned();
        first_chains_all.insert(fa);
        first_chains_pruned.insert(fp);
        va.as_object_mut().unwrap().remove("first_chain");
        vp.as_object_mut().unwrap().remove("first_chain");
        assert_eq!(va, vp, "observation diverged at update index {i}");
    }
    assert_eq!(
        first_chains_all.len(),
        1,
        "first_chain must remain constant across re-seed under keep=all"
    );
    // Under keep=1, first_chain is always a valid non-null PCA root UUID and
    // advances from the old PCA root to the new PCA root once the old ended
    // PCA chain is removed after replacement completes (observe.rs:69-72).
    assert!(
        (1..=2).contains(&first_chains_pruned.len()),
        "unexpected first_chain count under keep=1: {first_chains_pruned:?}"
    );
    assert_eq!(
        count_results(&mut db_pruned.admin, 1),
        3,
        "pruned DB should retain only newest 1 result per kind"
    );
}

// ============================================================================
// Runtime Fix-Round Regression Tests (Blocks 1-5 & Format/Counter Fidelity)
// ============================================================================

/// Lightweight PostgreSQL v3 TCP relay that records every simple query (`Q`)
/// and extended-query `Parse` (`P`) SQL string sent by clients through it.
struct SqlRecorder {
    port: u16,
    sqls: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl SqlRecorder {
    fn start(target_host_port: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let sqls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let sqls_bg = sqls.clone();
        let stop_bg = stop.clone();
        let handle = thread::spawn(move || {
            let mut conns = Vec::new();
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((client, _)) => {
                        let _ = client.set_nonblocking(false);
                        let Ok(server) = TcpStream::connect(&target_host_port) else {
                            continue;
                        };
                        let _ = client.set_nodelay(true);
                        let _ = server.set_nodelay(true);
                        let mut c_in = client.try_clone().unwrap();
                        let mut s_out = server.try_clone().unwrap();
                        let mut s_in = server;
                        let mut c_out = client;
                        let log = sqls_bg.clone();
                        let t1 = thread::spawn(move || {
                            let mut buf = Vec::<u8>::new();
                            let mut tmp = [0u8; 8192];
                            let mut startup_done = false;
                            loop {
                                match c_in.read(&mut tmp) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        if s_out.write_all(&tmp[..n]).is_err() {
                                            break;
                                        }
                                        buf.extend_from_slice(&tmp[..n]);
                                        parse_pg_frontend(&mut buf, &mut startup_done, &log);
                                    }
                                }
                            }
                            let _ = s_out.shutdown(std::net::Shutdown::Both);
                        });
                        let t2 = thread::spawn(move || {
                            let mut tmp = [0u8; 8192];
                            loop {
                                match s_in.read(&mut tmp) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        if c_out.write_all(&tmp[..n]).is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            let _ = c_out.shutdown(std::net::Shutdown::Both);
                        });
                        conns.push((t1, t2));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
            for (t1, t2) in conns {
                let _ = t1.join();
                let _ = t2.join();
            }
        });
        Self {
            port,
            sqls,
            stop,
            handle: Some(handle),
        }
    }

    fn url_for(&self, db_name: &str, user: &str) -> String {
        format!("postgresql://{user}@127.0.0.1:{}/{db_name}", self.port)
    }

    fn clear(&self) {
        self.sqls.lock().unwrap().clear();
    }

    fn snapshot(&self) -> Vec<String> {
        self.sqls.lock().unwrap().clone()
    }
}

impl Drop for SqlRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn pg_host_port() -> String {
    let raw = admin_url();
    let rest = raw
        .strip_prefix("postgresql://")
        .or_else(|| raw.strip_prefix("postgres://"))
        .unwrap();
    let after_at = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    let host_port = after_at.split('/').next().unwrap();
    if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:5432")
    }
}

fn parse_pg_frontend(buf: &mut Vec<u8>, startup_done: &mut bool, log: &Arc<Mutex<Vec<String>>>) {
    loop {
        if !*startup_done {
            if buf.len() < 4 {
                return;
            }
            let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if len < 4 || buf.len() < len {
                return;
            }
            let code = if len >= 8 {
                u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]])
            } else {
                0
            };
            buf.drain(..len);
            // SSLRequest (80877103) is followed by another startup message.
            if code != 80877103 {
                *startup_done = true;
            }
            continue;
        }
        if buf.len() < 5 {
            return;
        }
        let tag = buf[0];
        let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        if len < 4 || buf.len() < 1 + len {
            return;
        }
        let body = &buf[5..1 + len];
        match tag {
            b'Q' => {
                if let Some(nul) = body.iter().position(|&b| b == 0)
                    && let Ok(s) = std::str::from_utf8(&body[..nul])
                {
                    log.lock().unwrap().push(s.to_owned());
                }
            }
            b'P' => {
                if let Some(n1) = body.iter().position(|&b| b == 0) {
                    let rest = &body[n1 + 1..];
                    if let Some(n2) = rest.iter().position(|&b| b == 0)
                        && let Ok(s) = std::str::from_utf8(&rest[..n2])
                    {
                        log.lock().unwrap().push(s.to_owned());
                    }
                }
            }
            _ => {}
        }
        buf.drain(..1 + len);
    }
}

fn is_cleanup_sql(s: &str) -> bool {
    let u = s.to_ascii_uppercase();
    u.contains("DELETE FROM PUBLIC.MATH_JOB_RESULTS")
        || u.contains("DELETE FROM PUBLIC.MATH_JOB_INPUTS")
        || u.contains("MATH_JOB_DELETE")
        || u.contains("SAVEPOINT CAND_PAGE")
        || u.contains("SAVEPOINT SWEEP")
        || u.contains("SAVEPOINT ONE_RESULT")
        || u.contains("SAVEPOINT ONE_INPUT")
}

#[test]
fn unset_and_empty_keep_results_run_zero_cleanup_sql_on_success_and_idle() {
    let mut db = Db::fresh("off_by_default");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);
    let settings = settings_for(&[1]);

    // Test BOTH unset (None) AND empty string (Some("")) — plus explicit "all"!
    for (case_idx, keep_env) in [None, Some(""), Some("all")].into_iter().enumerate() {
        let rec = SqlRecorder::start(pg_host_port());
        let cfg = db.config_opt(keep_env, Some(rec.url_for(&db.name, LOGIN)));
        assert_eq!(
            cfg.math_keep_results,
            KeepResults::All,
            "case {case_idx} ({keep_env:?}) must default to KeepResults::All (OFF)"
        );

        let mut worker = math::start(&cfg, Steps::built()).unwrap();
        let mut prog =
            Built::with_keep(Steps::built, Some(settings.clone()), cfg.math_keep_results);

        // Publish one new real update per case and run full drive() through
        // BOTH successful completions AND multiple idle turns!
        let u = &updates[case_idx];
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);

        rec.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let mut check_admin = db.admin_client();
        let expected_results = ((case_idx + 1) * 3) as i64;
        let stopper = thread::spawn(move || {
            let start = Instant::now();
            // Wait for the new update's 3 jobs to succeed, then let idle turns run!
            while start.elapsed() < Duration::from_secs(15) {
                if count_results(&mut check_admin, 1) >= expected_results {
                    thread::sleep(Duration::from_millis(1200));
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            stop_bg.store(true, Ordering::Relaxed);
        });
        let stop_fn: math::Stop = Arc::new(move || stop.load(Ordering::Relaxed));
        let rc = math::drive(&cfg, &mut worker, &mut prog, &stop_fn);
        stopper.join().unwrap();
        assert_eq!(rc, 0);

        let sent = rec.snapshot();
        let cleanup_hits: Vec<&String> = sent.iter().filter(|s| is_cleanup_sql(s)).collect();
        assert!(
            cleanup_hits.is_empty(),
            "case {case_idx} ({keep_env:?}) issued cleanup SQL on success/idle: {cleanup_hits:?}"
        );
        assert_eq!(
            count_results(&mut db.admin, 1),
            expected_results,
            "case {case_idx} ({keep_env:?}) must not delete any stored results"
        );
    }

    // Also verify the real `polis-jobs` binary logs `keep_results=all` at
    // startup when POLIS_JOBS_MATH_KEEP_RESULTS is unset or empty.
    let bin = env!("CARGO_BIN_EXE_polis-jobs");
    for keep_env in [None, Some("")] {
        let mut cmd = Command::new(bin);
        cmd.env_clear()
            .env("POLIS_JOBS_ENABLED", "1")
            .env("QUEUE_DATABASE_URL", "postgresql://u@127.0.0.1:1/x")
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("POLIS_JOBS_WORKER_CLASS", "math_compute")
            .env("POLIS_JOBS_MATH_WORKER", "1")
            .env("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness")
            .stderr(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null());
        if let Some(v) = keep_env {
            cmd.env("POLIS_JOBS_MATH_KEEP_RESULTS", v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut stderr_pipe = child.stderr.take().unwrap();
        let mut collected = String::new();
        let mut buf = [0u8; 512];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !collected.contains("keep_results=") {
            match stderr_pipe.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => collected.push_str(&String::from_utf8_lossy(&buf[..n])),
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            collected.contains("keep_results=all"),
            "startup stderr for {keep_env:?} must report keep_results=all: {collected}"
        );
    }
}

fn claim_and_finish_one(
    worker: &mut Client,
    kind: MathKind,
    expected_job: Uuid,
    code: &str,
    out_bytes: Vec<u8>,
    run_rec: Vec<u8>,
) -> String {
    let owner = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    let kinds: [&str; 1] = [kind.name()];
    let reply: Value = worker
        .query_one(
            "SELECT public.pq_claim($1::text,1::smallint,$2::uuid,$3::uuid,60,'math_compute',$4::text[])",
            &[&ENV, &owner, &attempt, &&kinds[..]],
        )
        .unwrap()
        .get(0);
    assert_eq!(reply["outcome"], "owned", "{reply}");
    let lease = Lease::of_claim(&reply, owner).unwrap();
    assert_eq!(lease.job_id, expected_job);
    let ctx = store::job_context(worker, &lease).unwrap().unwrap();
    let out = Output {
        output: out_bytes,
        input: Some(run_rec),
        facts: json!({}),
        code_digest: code.to_owned(),
    };
    match store::finish(worker, &lease, &ctx, &out).unwrap() {
        Finish::Succeeded { output_sha256 } => output_sha256,
        other => panic!("expected Succeeded, got {other:?}"),
    }
}

/// Seeds a minimal valid active/ended chain graph directly via `store::admit`
/// and `store::finish` so we can place exact active k-means -> active repness
/// ranges under an ended PCA root (both on page 1 and beyond page 1).
fn seed_chain_with_ended_pca(
    db: &mut Db,
    zid: i32,
    km_ticks: usize,
    rep_ticks: usize,
) -> (Uuid, Vec<Uuid>, Vec<Uuid>) {
    let code = sha256_hex(b"ended-pca-range-test");
    let seed_bytes = br#"{"schema":"polis-math.seed/1","zid":1}"#;
    let seed_d = sha256_hex(seed_bytes);
    let votes_ref = json!({
        "exact_duplicates": 0,
        "rows": 10,
        "schema": "polis-math.votes/1",
        "sha256": code,
        "storage_agree": StorageConvention::CURRENT.agree,
        "t": 1000,
    });
    let pca_key = due::chain_key(zid, LABEL, MathKind::Pca, None);

    let mut km_ids = Vec::new();
    let mut rep_ids = Vec::new();
    let mut pca_root = Uuid::nil();
    let mut km_root = Uuid::nil();
    let mut rep_root = Uuid::nil();
    let mut km_key = pca_key.clone();
    let mut rep_key = pca_key.clone();
    let mut prev_pca: Option<(Uuid, String)> = None;
    let mut prev_km: Option<(Uuid, String)> = None;
    let mut prev_rep: Option<(Uuid, String)> = None;

    for i in 0..km_ticks {
        let tick = (i + 1) as i64;
        let cap_bytes = format!(r#"{{"schema":"polis-math.capture/1","zid":{zid},"tick":{tick}}}"#)
            .into_bytes();
        let cap_d = sha256_hex(&cap_bytes);
        let src_id = format!("tick:{tick};capture:{cap_d}");

        // 1. PCA job (ticks 1..=km_ticks)
        let p_man = serde_json::to_vec(&json!({
            "capture": {"math_tick": tick, "schema": "polis-math.capture/1", "sha256": cap_d, "t": 1000 + tick},
            "chain_key": pca_key.as_str(),
            "kind": "math_pca",
            "math_env": LABEL,
            "pca_start": Value::Null,
            "previous": prev_pca.as_ref().map(|(id, sha)| json!({
                "job_id": id.to_string(), "math_tick": tick - 1,
                "output_sha256": sha, "root_job_id": pca_root.to_string(),
            })),
            "reseed": Value::Null,
            "schema": admission::MANIFEST_SCHEMA,
            "seed": if i == 0 { json!({"schema": "polis-math.seed/1", "sha256": seed_d}) } else { Value::Null },
            "skipped_updates": 0,
            "storage_agree": StorageConvention::CURRENT.agree,
            "upstream": Value::Null,
            "zid": zid,
        }))
        .unwrap();
        let p_man_d = sha256_hex(&p_man);
        let p_inputs: Vec<&[u8]> = if i == 0 {
            vec![&seed_bytes[..], &cap_bytes[..]]
        } else {
            vec![&cap_bytes[..]]
        };
        let p_adm = store::admit(
            &mut db.worker,
            ENV,
            &AdmitRequest {
                zid,
                kind: MathKind::Pca,
                chain_key: &pca_key,
                source_id: &src_id,
                order_key: tick,
                code_digest: &code,
                priority: 1,
                max_attempts: 3,
                manifest: &p_man,
                expected_previous: prev_pca.as_ref().map(|(id, _)| *id),
                inputs: &p_inputs,
                refused: None,
            },
        )
        .unwrap()
        .admitted()
        .unwrap();
        if i == 0 {
            pca_root = p_adm.job_id;
            km_key = due::chain_key(zid, LABEL, MathKind::Kmeans, Some(pca_root));
        }
        let p_rec = serde_json::to_vec(&json!({
            "code_digest": code,
            "folded_in": Value::Null,
            "kind": "math_pca",
            "manifest_sha256": p_man_d,
            "previous": prev_pca.as_ref().map(|(id, sha)| json!({"job_id": id.to_string(), "output_sha256": sha})),
            "schema": "polis-math.step-run/1",
            "seed_sha256": if i == 0 { json!(seed_d) } else { Value::Null },
            "upstream": Value::Null,
            "votes": votes_ref,
        }))
        .unwrap();
        let p_out_sha = claim_and_finish_one(
            &mut db.worker,
            MathKind::Pca,
            p_adm.job_id,
            &code,
            format!(r#"{{"pca_tick":{tick}}}"#).into_bytes(),
            p_rec,
        );
        prev_pca = Some((p_adm.job_id, p_out_sha.clone()));

        // 2. K-means job (ticks 1..=km_ticks)
        let k_man = serde_json::to_vec(&json!({
            "capture": {"math_tick": tick, "schema": "polis-math.capture/1", "sha256": cap_d, "t": 1000 + tick},
            "chain_key": km_key.as_str(),
            "kind": "math_kmeans",
            "math_env": LABEL,
            "pca_start": Value::Null,
            "previous": prev_km.as_ref().map(|(id, sha)| json!({
                "job_id": id.to_string(), "math_tick": tick - 1,
                "output_sha256": sha, "root_job_id": km_root.to_string(),
            })),
            "reseed": Value::Null,
            "schema": admission::MANIFEST_SCHEMA,
            "seed": if i == 0 { json!({"schema": "polis-math.seed/1", "sha256": seed_d}) } else { Value::Null },
            "skipped_updates": 0,
            "storage_agree": StorageConvention::CURRENT.agree,
            "upstream": {"job_id": p_adm.job_id.to_string(), "math_tick": tick, "output_sha256": p_out_sha, "root_job_id": pca_root.to_string()},
            "zid": zid,
        }))
        .unwrap();
        let k_man_d = sha256_hex(&k_man);
        let k_adm = store::admit(
            &mut db.worker,
            ENV,
            &AdmitRequest {
                zid,
                kind: MathKind::Kmeans,
                chain_key: &km_key,
                source_id: &src_id,
                order_key: tick,
                code_digest: &code,
                priority: 1,
                max_attempts: 3,
                manifest: &k_man,
                expected_previous: prev_km.as_ref().map(|(id, _)| *id),
                inputs: &[],
                refused: None,
            },
        )
        .unwrap()
        .admitted()
        .unwrap();
        if i == 0 {
            km_root = k_adm.job_id;
            rep_key = due::chain_key(zid, LABEL, MathKind::Repness, Some(km_root));
        }
        let k_rec = serde_json::to_vec(&json!({
            "code_digest": code,
            "folded_in": {"job_id": p_adm.job_id.to_string(), "output_sha256": p_out_sha},
            "kind": "math_kmeans",
            "manifest_sha256": k_man_d,
            "previous": prev_km.as_ref().map(|(id, sha)| json!({"job_id": id.to_string(), "output_sha256": sha})),
            "schema": "polis-math.step-run/1",
            "seed_sha256": if i == 0 { json!(seed_d) } else { Value::Null },
            "upstream": {"job_id": p_adm.job_id.to_string(), "output_sha256": p_out_sha},
            "votes": votes_ref,
        }))
        .unwrap();
        let k_out_sha = claim_and_finish_one(
            &mut db.worker,
            MathKind::Kmeans,
            k_adm.job_id,
            &code,
            format!(r#"{{"km_tick":{tick}}}"#).into_bytes(),
            k_rec,
        );
        km_ids.push(k_adm.job_id);
        prev_km = Some((k_adm.job_id, k_out_sha.clone()));

        // 3. Repness job (ticks 1..=rep_ticks)
        if i < rep_ticks {
            let r_man = serde_json::to_vec(&json!({
                "capture": {"math_tick": tick, "schema": "polis-math.capture/1", "sha256": cap_d, "t": 1000 + tick},
                "chain_key": rep_key.as_str(),
                "kind": "math_repness",
                "math_env": LABEL,
                "pca_start": Value::Null,
                "previous": prev_rep.as_ref().map(|(id, sha)| json!({
                    "job_id": id.to_string(), "math_tick": tick - 1,
                    "output_sha256": sha, "root_job_id": rep_root.to_string(),
                })),
                "reseed": Value::Null,
                "schema": admission::MANIFEST_SCHEMA,
                "seed": Value::Null,
                "skipped_updates": 0,
                "storage_agree": StorageConvention::CURRENT.agree,
                "upstream": {"job_id": k_adm.job_id.to_string(), "math_tick": tick, "output_sha256": k_out_sha, "root_job_id": km_root.to_string()},
                "zid": zid,
            }))
            .unwrap();
            let r_man_d = sha256_hex(&r_man);
            let r_adm = store::admit(
                &mut db.worker,
                ENV,
                &AdmitRequest {
                    zid,
                    kind: MathKind::Repness,
                    chain_key: &rep_key,
                    source_id: &src_id,
                    order_key: tick,
                    code_digest: &code,
                    priority: 1,
                    max_attempts: 3,
                    manifest: &r_man,
                    expected_previous: prev_rep.as_ref().map(|(id, _)| *id),
                    inputs: &[],
                    refused: None,
                },
            )
            .unwrap()
            .admitted()
            .unwrap();
            if i == 0 {
                rep_root = r_adm.job_id;
            }
            let r_rec = serde_json::to_vec(&json!({
                "code_digest": code,
                "folded_in": {"job_id": p_adm.job_id.to_string(), "output_sha256": p_out_sha},
                "kind": "math_repness",
                "manifest_sha256": r_man_d,
                "previous": prev_rep.as_ref().map(|(id, sha)| json!({"job_id": id.to_string(), "output_sha256": sha})),
                "schema": "polis-math.step-run/1",
                "seed_sha256": Value::Null,
                "upstream": {"job_id": k_adm.job_id.to_string(), "output_sha256": k_out_sha},
                "votes": votes_ref,
            }))
            .unwrap();
            let r_out_sha = claim_and_finish_one(
                &mut db.worker,
                MathKind::Repness,
                r_adm.job_id,
                &code,
                format!(r#"{{"rep_tick":{tick}}}"#).into_bytes(),
                r_rec,
            );
            rep_ids.push(r_adm.job_id);
            prev_rep = Some((r_adm.job_id, r_out_sha));
        }
    }

    // End the PCA chain separately while k-means and repness remain ACTIVE!
    db.admin
        .execute(
            "UPDATE public.math_job_chains SET state = 'superseded' \
             WHERE env = $1 AND root_job_id = $2",
            &[&ENV, &pca_root],
        )
        .unwrap();

    (pca_root, km_ids, rep_ids)
}

#[test]
fn summary_lists_committed_job_ids_by_type_in_removal_order() {
    let mut db = Db::fresh("removal_ids");
    let (_, km, rep) = seed_chain_with_ended_pca(&mut db, 1, 5, 5);
    let mut policy = PassPolicy::new(keep_n(1));
    policy.pass_limit = Duration::from_secs(5);
    let (report, _) = run_pass_paced(
        &mut db.worker,
        ENV,
        LABEL,
        1,
        policy,
        &mut RetentionState::default(),
        &mut Pace::none(),
    )
    .unwrap();

    // The first eight removals reach both active chains, leaving PCA for later.
    assert_eq!(
        report.committed_removals,
        [
            ResultOnly(rep[0]),
            WholeJobWithResult(rep[1]),
            WholeJobWithResult(rep[2]),
            WholeJobWithResult(rep[3]),
            ResultOnly(km[0]),
            WholeJobWithResult(km[1]),
            WholeJobWithResult(km[2]),
            WholeJobWithResult(km[3]),
        ]
    );
    let line = report.summary_line();
    assert!(
        line.ends_with(&format!(
            " debt=true committed_whole_job_ids_with_result=[{},{},{},{},{},{}] \
             committed_whole_job_ids_without_result=[] committed_result_only_job_ids=[{},{}]",
            rep[1], rep[2], rep[3], km[1], km[2], km[3], rep[0], km[0]
        )),
        "{line}"
    );
}

fn supersede_chains(db: &mut Db) {
    db.admin
        .execute(
            "UPDATE public.math_job_chains SET state = 'superseded' WHERE env = $1 AND zid = 1",
            &[&ENV],
        )
        .unwrap();
}

#[test]
fn summary_distinguishes_an_ended_job_whose_result_was_already_removed() {
    let mut db = Db::fresh("ended_job_ids");
    let (_, _, rep) = seed_chain_with_ended_pca(&mut db, 1, 2, 2);
    let (root, tail) = (rep[0], rep[1]);
    let mut policy = PassPolicy::new(keep_n(1));
    policy.pass_limit = Duration::from_secs(5);
    let mut state = RetentionState::default();
    let mut pace = Pace::none();

    // The active chain keeps its root job after its result is removed.
    policy.max_jobs = 1;
    let (first, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
    assert_eq!(first.committed_removals, [ResultOnly(root)]);
    assert!(first.summary_line().ends_with(&format!(
        " debt=true committed_whole_job_ids_with_result=[] \
         committed_whole_job_ids_without_result=[] committed_result_only_job_ids=[{root}]"
    )));

    // End the downstream chains and finish a replacement so the old jobs can go.
    supersede_chains(&mut db);
    let update = &recorded_updates(KSWITCH)[2];
    let ts = export_votes()[update.votes - 1].created;
    write_math_main(&mut db.admin, 1, update.tick, &update.document, ts);
    let mut worker = db.start_worker("all");
    run_one_update(&mut worker, &settings_for(&[1]), None, &mut state);
    let results = count_results(&mut db.admin, 1);
    let jobs = count_admissions(&mut db.admin, 1);
    policy.max_jobs = 2;
    let (second, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
    assert_eq!(count_results(&mut db.admin, 1), results - 1);
    assert_eq!(count_admissions(&mut db.admin, 1), jobs - 2);
    assert_eq!(
        second.committed_removals,
        [WholeJobWithResult(tail), WholeJobWithoutResult(root)]
    );
    assert!(second.summary_line().ends_with(&format!(
        " debt=true committed_whole_job_ids_with_result=[{tail}] \
         committed_whole_job_ids_without_result=[{root}] committed_result_only_job_ids=[]"
    )));
}

#[test]
fn ended_pca_still_protects_active_kmeans_repness_range_on_and_beyond_page_one() {
    // Case A (visible contradiction on page 1): ended PCA, active k-means 1..5,
    // active repness 1..2, keep = 1, no unfinished tail.
    {
        let mut db = Db::fresh("ended_pca_p1");
        let (_pca_root, km_ids, _rep_ids) = seed_chain_with_ended_pca(&mut db, 1, 5, 2);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_secs(5);

        let (rep, _) =
            run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
        assert_eq!(
            rep.outcome,
            PassOutcome::Completed,
            "ended PCA must not omit active k-means -> active repness protection range: {rep:?}"
        );

        // Drain completely and assert k-means ticks 3, 4, 5 ALL survive!
        for _ in 0..8 {
            let (r, _) =
                run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace)
                    .unwrap();
            assert_eq!(
                r.outcome,
                PassOutcome::Completed,
                "drain pass failed: {r:?}"
            );
            if !r.more_work() {
                break;
            }
        }
        let surviving_km: Vec<Uuid> = db
            .admin
            .query(
                "SELECT job_id FROM public.math_job_results WHERE env=$1 AND root_job_id=$2 ORDER BY order_key",
                &[&ENV, &km_ids[0]],
            )
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(
            surviving_km,
            vec![km_ids[2], km_ids[3], km_ids[4]],
            "k-means 3, 4 (above repness floor 2) and 5 (newest) must all survive"
        );
    }

    // Case B (protected rows BEYOND page 1): ended PCA, active k-means 1..15,
    // active repness 1..12, keep = 1, max_jobs = 8 (page 1 has k-means 1..8,
    // leaving protected k-means 13 and 14 beyond page 1!).
    {
        let mut db = Db::fresh("ended_pca_p2");
        let (_pca_root, km_ids, _rep_ids) = seed_chain_with_ended_pca(&mut db, 1, 15, 12);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_secs(5);
        policy.max_jobs = 8;

        for pass_i in 0..16 {
            let (r, _) =
                run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace)
                    .unwrap();
            assert_eq!(
                r.outcome,
                PassOutcome::Completed,
                "pass {pass_i} must not hit NoPlan when k-means 13, 14 enter page 2: {r:?}"
            );
            if !r.more_work() {
                break;
            }
        }
        let surviving_km: Vec<Uuid> = db
            .admin
            .query(
                "SELECT job_id FROM public.math_job_results WHERE env=$1 AND root_job_id=$2 ORDER BY order_key",
                &[&ENV, &km_ids[0]],
            )
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(
            surviving_km,
            vec![km_ids[12], km_ids[13], km_ids[14]],
            "k-means 13, 14 (beyond page 1, above repness floor 12) and 15 must all survive"
        );
    }
}

#[test]
fn shared_deadline_stops_between_statements_and_across_deadlock_retries() {
    let mut db = Db::fresh("deadline_bounds");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);
    let settings = settings_for(&[1]);

    // Seed 5 real updates -> 15 results (12 removable).
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    for u in &updates[..5] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings, None, &mut st);
    }
    assert_eq!(count_results(&mut db.admin, 1), 15);

    let rec = SqlRecorder::start(pg_host_port());
    let mut proxy_db = Client::connect(&rec.url_for(&db.name, LOGIN), NoTls).unwrap();

    // 1. Expiry between SAVEPOINT cand_page and candidate SELECT -> ZERO candidate SELECT sent!
    {
        rec.clear();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_millis(80);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut slept = false;
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_db,
            ENV,
            LABEL,
            1,
            policy,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::BeforeCandidateSelect && !slept {
                    slept = true;
                    thread::sleep(Duration::from_millis(100));
                }
            },
        )
        .unwrap();
        assert!(slept);
        assert_eq!(rep.committed_whole_jobs + rep.committed_result_only, 0);
        assert!(rep.cut_candidate_chains >= 1);
        let sent = rec.snapshot();
        assert!(
            !sent
                .iter()
                .any(|s| s.contains("ORDER BY r.order_key, r.job_id LIMIT")),
            "candidate SELECT must NOT be sent after deadline expired at SAVEPOINT cand_page: {sent:?}"
        );
    }

    // Expire after the last variable-length preparation, with work still pending.
    for (boundary, forbidden) in [
        (
            PassStage::BeforeCandidateStateSelect,
            "SELECT job_id, state FROM public.polis_queue_jobs",
        ),
        (PassStage::BeforeJobLock, "polis-math:job"),
    ] {
        rec.clear();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_millis(300);
        let mut reached = false;
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_db,
            ENV,
            LABEL,
            1,
            policy,
            &mut RetentionState::default(),
            &mut Pace::none(),
            &mut |stage| {
                if stage == boundary {
                    reached = true;
                    thread::sleep(Duration::from_millis(350));
                }
            },
        )
        .unwrap();
        assert!(reached, "missed {boundary:?}: {rep:?}");
        let sent = rec.snapshot();
        assert!(
            !sent.iter().any(|sql| sql.contains(forbidden)),
            "SQL after expiry at {boundary:?}: {sent:?}"
        );
        assert_eq!(rep.outcome, PassOutcome::Completed);
        assert_eq!(rep.committed_whole_jobs + rep.committed_result_only, 0);
        assert_eq!(rep.sweep, SweepOutcome::SkippedBudget);
        assert!(rep.remaining_debt);
        if boundary == PassStage::BeforeCandidateStateSelect {
            assert!(rep.cut_candidate_chains > 0);
        } else {
            assert!(rep.planned_whole_jobs + rep.planned_result_only > 0);
        }
    }

    // 2. Expiry right after taking the job locks -> ZERO `SET LOCAL statement_timeout='1s'` and ZERO deletes!
    {
        rec.clear();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_millis(120);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut slept = false;
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_db,
            ENV,
            LABEL,
            1,
            policy,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::AfterJobLock && !slept {
                    slept = true;
                    thread::sleep(Duration::from_millis(140));
                }
            },
        )
        .unwrap();
        assert!(slept);
        assert_eq!(rep.committed_whole_jobs + rep.committed_result_only, 0);
        assert_eq!(rep.sweep, SweepOutcome::SkippedBudget);
        let sent = rec.snapshot();
        assert!(
            !sent
                .iter()
                .any(|s| s.contains("SET LOCAL statement_timeout='1s'")
                    || s.contains("DELETE FROM public.math_job_results")
                    || s.contains("math_job_delete")),
            "SET 1s and DELETEs must NOT be sent after slow job lock exhausted deadline: {sent:?}"
        );
    }

    // 3. Expiry right after SAVEPOINT sweep -> ZERO M1 chain read in sweep!
    {
        // First drain all removable jobs so sweep reaches SAVEPOINT sweep cleanly.
        let mut drain_st = RetentionState::default();
        let mut drain_pace = Pace::none();
        let mut long_pol = PassPolicy::new(keep_n(1));
        long_pol.pass_limit = Duration::from_secs(5);
        for _ in 0..4 {
            let _ = run_pass_paced(
                &mut db.worker,
                ENV,
                LABEL,
                1,
                long_pol,
                &mut drain_st,
                &mut drain_pace,
            )
            .unwrap();
        }
        rec.clear();
        let mut policy = PassPolicy::new(keep_n(1));
        policy.pass_limit = Duration::from_millis(120);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut slept = false;
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_db,
            ENV,
            LABEL,
            1,
            policy,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::BeforeSweepQuery && !slept {
                    slept = true;
                    thread::sleep(Duration::from_millis(140));
                }
            },
        )
        .unwrap();
        assert!(slept);
        assert_eq!(rep.sweep, SweepOutcome::SkippedBudget);
        let sent = rec.snapshot();
        assert!(
            !sent
                .iter()
                .any(|s| s.contains("SELECT root_job_id, chain_key FROM public.math_job_chains")),
            "M1 chain read must NOT be sent after deadline expired at SAVEPOINT sweep: {sent:?}"
        );
    }

    // 4. Shared deadline across deadlock retry: force a real 40P01 deadlock
    //    between a competing transaction and the retention pass after the
    //    pass's shared deadline has elapsed -> ZERO retry attempt starts!
    {
        let mut db_dl = Db::fresh("deadline_retry");
        // Keep the server's default deadlock_timeout (1s on stock PG 17.12) untouched;
        // configure 250ms only inside this disposable test database before opening
        // proxy_dl and rival so 40P01 fires deterministically inside the 500ms lock cap.
        db_dl
            .admin
            .batch_execute(&format!(
                "ALTER DATABASE {} SET deadlock_timeout = '250ms'",
                db_dl.name
            ))
            .unwrap();
        let mut w_dl = db_dl.start_worker("all");
        let mut st_dl = RetentionState::default();
        for u in &updates[..3] {
            let ts = votes[u.votes - 1].created;
            write_math_main(&mut db_dl.admin, 1, u.tick, &u.document, ts);
            run_one_update(&mut w_dl, &settings, None, &mut st_dl);
        }
        // Pick a removable repness job to form a 100% deterministic 2-lock
        // 40P01 cycle between rival and retention:
        //   rival holds prune::lock_job(j_target), then requests conversation lock;
        //   retention holds conversation lock, then calls prune::lock_jobs([.., j_target]).
        let j_target: Uuid = db_dl
            .admin
            .query_one(
                "SELECT r.job_id FROM public.math_job_results r \
                 JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
                 WHERE r.env=$1 AND c.zid=1 AND c.kind='math_repness' \
                 ORDER BY r.order_key ASC LIMIT 1",
                &[&ENV],
            )
            .unwrap()
            .get(0);

        let rec_dl = SqlRecorder::start(pg_host_port());
        let mut proxy_dl = Client::connect(&rec_dl.url_for(&db_dl.name, LOGIN), NoTls).unwrap();
        let (tx_ready, rx_ready) = mpsc::channel();
        let (tx_go, rx_go) = mpsc::channel();
        let mut rival = db_dl.admin_client();
        let rival_handle = thread::spawn(move || {
            let mut rtx = rival.transaction().unwrap();
            rtx.batch_execute("SET LOCAL lock_timeout='3s'").unwrap();
            store::prune::lock_jobs(&mut rtx, ENV, &[j_target]).unwrap();
            tx_ready.send(()).unwrap();
            // Wait until retention is entering prune::lock_jobs, then sleep 60ms so
            // retention's deadlock_timeout fires FIRST and PG picks retention as the 40P01 victim!
            let _ = rx_go.recv();
            thread::sleep(Duration::from_millis(60));
            let _ = store::lock_conversation_wait(&mut rtx, ENV, 1, 3_000);
            let _ = rtx.rollback();
        });
        rx_ready.recv().unwrap();

        let mut policy = PassPolicy::new(keep_n(1));
        // Long enough for T0 + candidates (~20ms) to reach prune::lock_jobs,
        // short enough that the 250ms PG deadlock_timeout exhausts the shared deadline!
        policy.pass_limit = Duration::from_millis(200);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut fired_go = false;
        let mut saw_retry_hook = false;
        rec_dl.clear();
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_dl,
            ENV,
            LABEL,
            1,
            policy,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::AfterCandidates && !fired_go {
                    fired_go = true;
                    let _ = tx_go.send(());
                }
                if stage == PassStage::OnDeadlockRetry {
                    saw_retry_hook = true;
                }
            },
        )
        .unwrap();
        rival_handle.join().unwrap();
        assert!(
            saw_retry_hook,
            "deterministic lock cycle must trigger a real PG 40P01 deadlock (rep={rep:?})"
        );
        let sent = rec_dl.snapshot();
        let try_locks = sent
            .iter()
            .filter(|s| s.contains("pg_try_advisory_xact_lock"))
            .count();
        assert_eq!(
            try_locks, 1,
            "shared deadline must NOT start a second attempt after expiry (rep={rep:?})"
        );
        assert_eq!(rep.deadlocks, 1);
        assert_eq!(
            rep.retries, 0,
            "no retry attempt started after shared deadline expired: {rep:?}"
        );
        assert_eq!(
            rep.outcome,
            PassOutcome::NoPlan(NoPlan(PlanRead::Chains, Failure::TimeLimit))
        );
        assert!(
            rep.summary_line().contains("deadlocks=1 retries=0"),
            "summary_line must distinguish deadlocks=1 from retries=0: {}",
            rep.summary_line()
        );
    }

    // 5. Post-preparation deadline expiry: expiring AFTER building variable-size
    //    argument vectors and BEFORE sending SQL must send ZERO SQL for that step:
    //    (a) M3 frame helper (`BeforeFrameSelect` after `ckeys`/`sids` built),
    //    (b) newest-N batched LATERAL (`BeforeNewestSelect` after `q_roots`/`q_keys`/`q_lims` built),
    //    (c) Ts sweep candidate query (`BeforeSweepCandidatesSelect` after `marked_vec`/`refused_vec` built).
    {
        // (a) Unfinished tail -> `BeforeFrameSelect` in `fetch_frames_matching`
        let mut db_prep = Db::fresh("deadline_prep");
        let mut w_prep = db_prep.start_worker("all");
        let mut st_prep = RetentionState::default();
        for u in &updates[..2] {
            let ts = votes[u.votes - 1].created;
            write_math_main(&mut db_prep.admin, 1, u.tick, &u.document, ts);
            run_one_update(&mut w_prep, &settings, None, &mut st_prep);
        }
        // Admit update 3 PCA job WITHOUT running it so U != empty and M3 runs in T0!
        let ts3 = votes[updates[2].votes - 1].created;
        write_math_main(
            &mut db_prep.admin,
            1,
            updates[2].tick,
            &updates[2].document,
            ts3,
        );
        let _ = admission::pass_paced(w_prep.db().unwrap(), &settings, &mut Pace::none()).unwrap();

        let rec_p = SqlRecorder::start(pg_host_port());
        let mut proxy_p = Client::connect(&rec_p.url_for(&db_prep.name, LOGIN), NoTls).unwrap();

        let mut pol = PassPolicy::new(keep_n(1));
        pol.pass_limit = Duration::from_millis(80);
        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        rec_p.clear();
        let (rep, _) = run_pass_paced_with_hook(
            &mut proxy_p,
            ENV,
            LABEL,
            1,
            pol,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::BeforeFrameSelect {
                    thread::sleep(Duration::from_millis(95));
                }
            },
        )
        .unwrap();
        assert_eq!(
            rep.outcome,
            PassOutcome::NoPlan(NoPlan(PlanRead::Frames, Failure::TimeLimit)),
            "expiry after building M3 ckeys/sids must stop before sending SQL: {rep:?}"
        );
        let sent = rec_p.snapshot();
        assert!(
            !sent.iter().any(|s| s.contains("WITH want(ckey, sid)")),
            "M3 frame SELECT must NOT be sent after post-prep expiry: {sent:?}"
        );

        // (b) `BeforeNewestSelect` after `q_roots`/`q_keys`/`q_lims` built
        let mut pol2 = PassPolicy::new(keep_n(1));
        pol2.pass_limit = Duration::from_millis(80);
        rec_p.clear();
        let (rep2, _) = run_pass_paced_with_hook(
            &mut proxy_p,
            ENV,
            LABEL,
            1,
            pol2,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::BeforeNewestSelect {
                    thread::sleep(Duration::from_millis(95));
                }
            },
        )
        .unwrap();
        assert_eq!(
            rep2.outcome,
            PassOutcome::NoPlan(NoPlan(PlanRead::Results, Failure::TimeLimit)),
            "expiry after building newest-N vectors must stop before sending SQL: {rep2:?}"
        );
        let sent2 = rec_p.snapshot();
        assert!(
            !sent2.iter().any(|s| s.contains("AS q(root_id, ckey, lim)")),
            "newest-N LATERAL SELECT must NOT be sent after post-prep expiry: {sent2:?}"
        );

        // (c) `BeforeSweepCandidatesSelect` after `marked_vec`/`refused_vec` built in Ts
        let orphan_body = br#"{"schema":"polis-math-capture/2","orphan":"prep_expiry"}"#;
        let orphan_d = sha256_hex(orphan_body);
        db_prep
            .admin
            .execute(
                "INSERT INTO public.math_job_inputs(env, zid, digest, body)                  VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
                &[&ENV, &orphan_d, &&orphan_body[..]],
            )
            .unwrap();
        let mut pol3 = PassPolicy::new(keep_n(1));
        pol3.pass_limit = Duration::from_millis(120);
        rec_p.clear();
        let (rep3, _) = run_pass_paced_with_hook(
            &mut proxy_p,
            ENV,
            LABEL,
            1,
            pol3,
            &mut state,
            &mut pace,
            &mut |stage| {
                if stage == PassStage::BeforeSweepCandidatesSelect {
                    thread::sleep(Duration::from_millis(135));
                }
            },
        )
        .unwrap();
        assert_eq!(
            rep3.sweep,
            SweepOutcome::SkippedBudget,
            "expiry after building marked_vec/refused_vec must skip sweep candidate SQL: {rep3:?}"
        );
        let sent3 = rec_p.snapshot();
        assert!(
            !sent3.iter().any(|s| s.contains("pg_column_size(i.body)")),
            "sweep candidate SELECT must NOT be sent after post-prep expiry: {sent3:?}"
        );
    }
}

#[test]
fn refusal_skips_orphan_sweep_and_sweep_stops_at_first_input_refusal() {
    let mut db = Db::fresh("refusal_no_sweep");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);
    let settings = settings_for(&[1]);

    // Pin the ended representativeness root so its tail goes first and the
    // refusal stops the pass before it reaches the upstream chains.
    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    for u in &updates[..2] {
        let ts = votes[u.votes - 1].created;
        write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
        run_one_update(&mut worker, &settings, None, &mut st);
    }
    let ended = db
        .admin
        .query_one(
            "SELECT r.job_id, r.root_job_id FROM public.math_job_results r \
             JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
             WHERE r.env=$1 AND c.zid=1 AND c.kind='math_repness' \
             ORDER BY r.order_key DESC LIMIT 1",
            &[&ENV],
        )
        .unwrap();
    let ended_rep_tail: Uuid = ended.get(0);
    let ended_rep_root: Uuid = ended.get(1);
    supersede_chains(&mut db);
    let u3 = &updates[2];
    write_math_main(
        &mut db.admin,
        1,
        u3.tick,
        &u3.document,
        votes[u3.votes - 1].created,
    );
    run_one_update(&mut worker, &settings, None, &mut st);

    db.admin
        .execute(
            "UPDATE public.polis_queue_heads h \
             SET published_run_id = q.run_id, published_generation = h.requested_generation, \
                 published_sha256 = repeat('a', 64) \
             FROM public.polis_queue_jobs q \
             WHERE q.env = $1 AND q.job_id = $2 \
               AND h.env = q.env AND h.desired_run_id = q.run_id",
            &[&ENV, &ended_rep_root],
        )
        .unwrap();

    // Insert a KNOWN unreferenced orphan input!
    let orphan_body = br#"{"schema":"polis-math.capture/1","known_orphan":true}"#;
    let orphan_digest = sha256_hex(orphan_body);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3)",
            &[&ENV, &orphan_digest, &&orphan_body[..]],
        )
        .unwrap();

    // Pass 1: hits 'published' refusal -> MUST commit only accepted prefix and
    // SKIP orphan sweep completely (`SweepOutcome::NotRun`), so known_orphan SURVIVES!
    let mut state = RetentionState::default();
    let mut pace = Pace::none();
    let mut policy = PassPolicy::new(keep_n(1));
    policy.pass_limit = Duration::from_secs(5);
    let (rep1, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
    assert_eq!(
        rep1.stopped_on_refusal,
        Some((ended_rep_root, "published".to_owned()))
    );
    assert_eq!(
        rep1.committed_removals,
        [WholeJobWithResult(ended_rep_tail)]
    );
    assert!(
        rep1.summary_line().ends_with(&format!(
            " debt=true committed_whole_job_ids_with_result=[{ended_rep_tail}] \
             committed_whole_job_ids_without_result=[] committed_result_only_job_ids=[]"
        )),
        "{rep1:?}"
    );
    assert_eq!(
        rep1.sweep,
        SweepOutcome::NotRun,
        "orphan sweep MUST NOT run in a pass that stopped on refusal: {rep1:?}"
    );
    let orphan_still_there: bool = db
        .admin
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2)",
            &[&ENV, &orphan_digest],
        )
        .unwrap()
        .get(0);
    assert!(
        orphan_still_there,
        "known orphan MUST survive the pass that hit a job refusal"
    );

    // Pass 2 (fresh planning with refused job remembered): no refusal -> removes known orphan cleanly!
    let (rep2, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
    assert!(
        rep2.stopped_on_refusal.is_none(),
        "fresh planning should exclude refused job and not hit refusal: {rep2:?}"
    );
    let orphan_after_p2: bool = db
        .admin
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2)",
            &[&ENV, &orphan_digest],
        )
        .unwrap()
        .get(0);
    assert!(
        !orphan_after_p2,
        "fresh planning on the next pass must sweep the known orphan cleanly"
    );

    // Subcase B: refusal INSIDE orphan sweep stops at the FIRST refused input!
    // Insert two orphan digests where the lexicographically smaller one is
    // refused by an immutable atom trigger (or zero-row delete via concurrent
    // result reference), and verify the SECOND orphan survives that pass!
    let mut db_sw = Db::fresh("sweep_stop_first");
    let mut w_sw = db_sw.start_worker("all");
    let mut st_sw = RetentionState::default();
    let u1 = &updates[0];
    write_math_main(
        &mut db_sw.admin,
        1,
        u1.tick,
        &u1.document,
        votes[u1.votes - 1].created,
    );
    run_one_update(&mut w_sw, &settings, None, &mut st_sw);

    // Insert two unreferenced orphans with controlled digest ordering (0000... < ffff...):
    // Give `0000...` an immutable-trigger rejection on DELETE via a test BEFORE DELETE trigger
    // (purely inside this disposable test DB) OR via concurrent `math_job_results.input_digest`
    // reference inserted on `BeforeSweepQuery` (exact zero-row delete refusal!).
    let body_a = br#"{"schema":"polis-math.capture/1","orphan":"alpha"}"#;
    let body_b = br#"{"schema":"polis-math.capture/1","orphan":"beta"}"#;
    let da = sha256_hex(body_a);
    let db_hex = sha256_hex(body_b);
    let ((d_first, b_first), (d_second, b_second)) = if da < db_hex {
        ((da, &body_a[..]), (db_hex, &body_b[..]))
    } else {
        ((db_hex, &body_b[..]), (da, &body_a[..]))
    };
    db_sw
        .admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) \
             VALUES ($1, 1, $2, $4), ($1, 1, $3, $5)",
            &[&ENV, &d_first, &d_second, &b_first, &b_second],
        )
        .unwrap();
    // Create a test-only BEFORE DELETE trigger on math_job_inputs inside this
    // disposable DB that rejects deleting `d_first` (modeling an immutable-atom
    // or FK refusal on the first candidate).
    db_sw
        .admin
        .batch_execute(&format!(
            "CREATE FUNCTION public.test_refuse_first_input() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN \
               IF OLD.digest = '{d_first}' THEN RAISE EXCEPTION 'refused_first_input'; END IF; \
               RETURN OLD; \
             END $$; \
             CREATE TRIGGER test_refuse_first_input BEFORE DELETE ON public.math_job_inputs \
             FOR EACH ROW EXECUTE FUNCTION public.test_refuse_first_input();"
        ))
        .unwrap();

    let mut sw_state = RetentionState::default();
    let mut sw_pace = Pace::none();
    let mut sw_pol = PassPolicy::new(keep_n(1));
    sw_pol.pass_limit = Duration::from_secs(5);
    let (srep1, _) = run_pass_paced(
        &mut db_sw.worker,
        ENV,
        LABEL,
        1,
        sw_pol,
        &mut sw_state,
        &mut sw_pace,
    )
    .unwrap();
    assert!(
        matches!(srep1.sweep, SweepOutcome::StoppedOnRefusal { ref digest, .. } if digest == &d_first),
        "sweep must stop immediately at first input refusal: {srep1:?}"
    );
    let second_survived_p1: bool = db_sw
        .admin
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2)",
            &[&ENV, &d_second],
        )
        .unwrap()
        .get(0);
    assert!(
        second_survived_p1,
        "second orphan MUST survive the pass that stopped on the first input refusal"
    );

    // Next pass skips remembered `d_first` and deletes `d_second` cleanly!
    let (srep2, _) = run_pass_paced(
        &mut db_sw.worker,
        ENV,
        LABEL,
        1,
        sw_pol,
        &mut sw_state,
        &mut sw_pace,
    )
    .unwrap();
    assert!(
        matches!(srep2.sweep, SweepOutcome::Swept { deleted, .. } if deleted >= 1),
        "next pass must delete second orphan cleanly: {srep2:?}"
    );
    let second_after_p2: bool = db_sw
        .admin
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2)",
            &[&ENV, &d_second],
        )
        .unwrap()
        .get(0);
    assert!(
        !second_after_p2,
        "second orphan should be deleted on next pass"
    );
}

#[test]
fn quiet_fairness_rotates_past_held_key_arms_recheck_on_success_and_backs_off_over_bound() {
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);

    // Subcase A + B: A (conv 1) held, B (conv 2) quiet with backlog after
    // fresh worker start ("restart"); plus success-path recheck arming!
    {
        let mut db = Db::fresh("quiet_fair");
        let settings_both = settings_for(&[1, 2]);
        let mut seeder = db.start_worker("all");
        let mut seed_st = RetentionState::default();
        let s1 = settings_for(&[1]);
        let s2 = settings_for(&[2]);
        for u in &updates[..3] {
            let ts = votes[u.votes - 1].created;
            write_math_main(&mut db.admin, 1, u.tick, &u.document, ts);
            run_one_update(&mut seeder, &s1, None, &mut seed_st);
            write_math_main(&mut db.admin, 2, u.tick, &u.document, ts);
            run_one_update(&mut seeder, &s2, None, &mut seed_st);
        }
        assert_eq!(count_results(&mut db.admin, 1), 9);
        assert_eq!(count_results(&mut db.admin, 2), 9);

        // Hold conv 1's conversation advisory lock on a separate connection!
        let mut holder = db.admin_client();
        let mut htx = holder.transaction().unwrap();
        assert!(store::try_lock_conversation(&mut htx, ENV, 1).unwrap());

        // Fresh Built ("restart") with keep=1 listing [1, 2].
        let mut w = db.start_worker("1");
        let mut prog = Built::with_keep(Steps::built, Some(settings_both.clone()), keep_n(1));
        let mut pace = Pace::none();

        // Idle turn 1 tries conv 1 -> LockHeld, must signal more_work=true so
        // conv 2 runs next instead of monopolizing on conv 1!
        let more1 = prog.retain_turn(&mut w, &mut pace, None);
        assert!(
            more1,
            "idle turn must continue to non-busy conv 2 after conv 1 was held"
        );
        assert_eq!(count_results(&mut db.admin, 1), 9);

        // Next idle turns MUST rotate past held conv 1 and drain conv 2 to 3 results!
        let mut backed_off = false;
        for _ in 0..8 {
            let more = prog.retain_turn(&mut w, &mut pace, None);
            if !more {
                backed_off = true;
                break;
            }
        }
        assert_eq!(
            count_results(&mut db.admin, 2),
            3,
            "conv 2 MUST drain cleanly while conv 1 is held!"
        );
        assert!(
            backed_off,
            "once only held conv 1 remains, idle loop must yield to ordinary cfg.poll backoff"
        );

        // Release conv 1's lock -> next poll round drains conv 1 cleanly!
        htx.rollback().unwrap();
        for _ in 0..8 {
            let more = prog.retain_turn(&mut w, &mut pace, None);
            if !more && count_results(&mut db.admin, 1) == 3 {
                break;
            }
        }
        assert_eq!(
            count_results(&mut db.admin, 1),
            3,
            "conv 1 must drain once released"
        );

        // Subcase B: Success-path recheck arming! Start fresh Built and drain
        // BOTH conversations exclusively through `just_succeeded = Some(zid)`
        // (never calling idle `None`), and assert `quiet_checked_at.is_some()`!
        let mut prog_succ = Built::with_keep(Steps::built, Some(settings_both), keep_n(1));
        assert!(prog_succ.retention_state().quiet_checked_at.is_none());
        prog_succ.retain_turn(&mut w, &mut pace, Some(1));
        prog_succ.retain_turn(&mut w, &mut pace, Some(2));
        assert!(
            prog_succ.retention_state().quiet_checked_at.is_some(),
            "going clean via success passes MUST arm quiet_checked_at so rechecks are never disabled forever"
        );
    }

    // Subcase C: Permanently over-bound `keep = 100` (> 200 admissions, 0 removable)
    // MUST set remaining_debt = false and back off to ordinary poll delay!
    {
        let mut db = Db::fresh("over_bound_100");
        // Seed 70 updates = 210 active admissions (> 200 sweep bound) on zid=1.
        let _ = seed_chain_with_ended_pca(&mut db, 1, 70, 70);
        // Keep PCA active too so all 3 chains are active with 70 results each (210 total <= keep 100 each -> 0 removable!).
        db.admin
            .execute(
                "UPDATE public.math_job_chains SET state = 'active' WHERE env = $1 AND zid = 1",
                &[&ENV],
            )
            .unwrap();
        assert_eq!(count_admissions(&mut db.admin, 1), 210);

        let mut state = RetentionState::default();
        let mut pace = Pace::none();
        let mut policy = PassPolicy::new(keep_n(100));
        policy.pass_limit = Duration::from_secs(5);
        let (rep, _) =
            run_pass_paced(&mut db.worker, ENV, LABEL, 1, policy, &mut state, &mut pace).unwrap();
        assert_eq!(rep.outcome, PassOutcome::Completed);
        assert_eq!(rep.planned_whole_jobs + rep.planned_result_only, 0);
        assert_eq!(rep.committed_whole_jobs + rep.committed_result_only, 0);
        assert!(
            matches!(rep.sweep, SweepOutcome::SkippedOverBound { admissions } if admissions > 200),
            "expected SkippedOverBound at 210 admissions: {rep:?}"
        );
        assert!(
            !rep.remaining_debt && !rep.more_work(),
            "permanently over-bound keep=100 with 0 removable jobs MUST NOT report remaining_debt: {rep:?}"
        );

        let mut w = db.start_worker("100");
        let mut prog = Built::with_keep(Steps::built, Some(settings_for(&[1])), keep_n(100));
        let more = prog.retain_turn(&mut w, &mut pace, None);
        assert!(
            !more,
            "Built::retain MUST return false so drive() sleeps cfg.poll on permanently over-bound keep=100"
        );
    }
}

#[test]
fn sweep_rejects_arbitrary_json_manifest_and_summary_line_reports_cut_chains_and_retries() {
    let mut db = Db::fresh("sweep_manifest_schema");
    let votes = export_votes();
    let updates = recorded_updates(KSWITCH);
    let settings = settings_for(&[1]);

    let mut worker = db.start_worker("all");
    let mut st = RetentionState::default();
    let u = &updates[0];
    write_math_main(
        &mut db.admin,
        1,
        u.tick,
        &u.document,
        votes[u.votes - 1].created,
    );
    run_one_update(&mut worker, &settings, None, &mut st);

    // Insert a known orphan input.
    let orphan_body = br#"{"schema":"polis-math.capture/1","keep_when_aborted":1}"#;
    let orphan_d = sha256_hex(orphan_body);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3)",
            &[&ENV, &orphan_d, &&orphan_body[..]],
        )
        .unwrap();

    // Point one surviving admission's frame to an arbitrary valid JSON object
    // lacking a recognized manifest `"schema"`.
    let bad_man = br#"{"arbitrary":true,"note":"not a manifest"}"#;
    let bad_man_d = sha256_hex(bad_man);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &bad_man_d, &&bad_man[..]],
        )
        .unwrap();
    let frow = db
        .admin
        .query_one(
            "SELECT digest, body FROM public.math_job_inputs \
             WHERE env=$1 AND zid=1 AND octet_length(body) <= 4096 \
               AND substring(body FROM 1 FOR 34) = convert_to($2::text, 'UTF8') \
             LIMIT 1",
            &[&ENV, &"{\"schema\":\"polis-math.admission/1\""],
        )
        .unwrap();
    let frame_d: String = frow.get(0);
    let frame_body: Vec<u8> = frow.get(1);
    let fj: Value = serde_json::from_slice(&frame_body).unwrap();
    let old_man_d = fj["manifest_sha256"].as_str().unwrap();
    let frame_str = std::str::from_utf8(&frame_body).unwrap();
    let new_frame = frame_str.replacen(old_man_d, &bad_man_d, 1).into_bytes();
    let new_frame_d = sha256_hex(&new_frame);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &new_frame_d, &&new_frame[..]],
        )
        .unwrap();
    db.admin
        .execute(
            "DELETE FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &frame_d],
        )
        .unwrap();

    let mut state = RetentionState::default();
    let mut pace = Pace::none();
    let mut pol = PassPolicy::new(keep_n(1));
    pol.pass_limit = Duration::from_secs(5);
    let (rep, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, pol, &mut state, &mut pace).unwrap();
    assert_eq!(
        rep.sweep,
        SweepOutcome::Aborted("unknown_manifest_schema"),
        "arbitrary valid JSON must NOT pass M4 manifest marking: {rep:?}"
    );
    let orphan_intact: bool = db
        .admin
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2)",
            &[&ENV, &orphan_d],
        )
        .unwrap()
        .get(0);
    assert!(orphan_intact, "orphan must survive aborted sweep");

    // A manifest claiming `polis-math.step-admission/1` but missing required
    // fields must also fail closed (`malformed_manifest`) via `Manifest::parse`.
    let partial_man = br#"{"schema":"polis-math.step-admission/1","zid":1}"#;
    let partial_man_d = sha256_hex(partial_man);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &partial_man_d, &&partial_man[..]],
        )
        .unwrap();
    let frame_str2 = std::str::from_utf8(&new_frame).unwrap();
    let frame2 = frame_str2
        .replacen(&bad_man_d, &partial_man_d, 1)
        .into_bytes();
    let frame2_d = sha256_hex(&frame2);
    db.admin
        .execute(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES ($1, 1, $2, $3) ON CONFLICT DO NOTHING",
            &[&ENV, &frame2_d, &&frame2[..]],
        )
        .unwrap();
    db.admin
        .execute(
            "DELETE FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &new_frame_d],
        )
        .unwrap();
    let (rep2, _) =
        run_pass_paced(&mut db.worker, ENV, LABEL, 1, pol, &mut state, &mut pace).unwrap();
    assert_eq!(
        rep2.sweep,
        SweepOutcome::Aborted("malformed_manifest"),
        "incomplete step-admission/1 manifest must fail M4 validation: {rep2:?}"
    );

    // With no removals the summary stays byte-for-byte unchanged.
    assert!(rep.committed_removals.is_empty());
    assert_eq!(
        rep.summary_line(),
        format!(
            "retention conv=1 outcome=completed planned=whole:0/result_only:0 \
             committed=whole:0/result_only:0 cut_chains=0 deadlocks=0 retries=0 \
             sweep=aborted(unknown_manifest_schema) hold_ms={:.1} longest_unit_ms=0.0 debt=false",
            rep.hold.as_secs_f64() * 1000.0
        )
    );
}
