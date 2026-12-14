#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Live PostgreSQL 17 integration tests for migration `000061`
//! (`public.math_routing_heads`, `public.math_routing_source`, write-fence
//! triggers, and the four CAS routines `routing_admit`, `routing_claim`,
//! `routing_settle`, `routing_publish`) covering Acceptance Tests 01..07, 09,
//! and 11..13 on both production `json` and repository `jsonb` shapes.
#![cfg(feature = "jobs-integration")]

use polis_math_routing::admission;
use polis_math_routing::program::{self, Load, Routing};
use polis_math_routing::read_pool::ReadPool;
use polis_math_routing::settings::RoutingSettings;
use polis_math_routing::{
    CODE_DIGEST, ENV_BUILD_RANK, ENV_OVER_LIMIT_RECHECK_SECONDS, ENV_RETRY_BACKOFF_SECONDS,
    HeadRuntime, RELEASE_RANK,
};
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::store::ChainKey;
use polis_queue_adapter::jobs::math::store::{self, RoutingSchemaMode, RoutingSettleParams};
use polis_queue_adapter::jobs::math::{
    self, MathKind, Outcome, Pass, Program, Step, StepFailure, Steps,
};
use polis_routing_plan::RuleConfig;
use postgres::{Client, NoTls};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;
use uuid::Uuid;

const ENV: &str = "routing-heads-test";
const LABEL: &str = "prod";
const LOGIN: &str = "routing_heads_worker";
const READER_LOGIN: &str = "routing_heads_reader";
const TEMPLATE: &str = "polis_routing_heads_template_061";
const BIN: &str = env!("CARGO_BIN_EXE_polis-routing-jobs");

static BUILT: Mutex<bool> = Mutex::new(false);

fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .expect("POLIS_JOBS_TEST_DATABASE_URL must point to PostgreSQL 17")
}

fn url_for(db: &str, user: &str) -> String {
    let base = admin_url();
    let base = base.split('?').next().unwrap_or(&base);
    let after_scheme = base.strip_prefix("postgresql://").unwrap_or(base);
    let host_part = after_scheme
        .split_once('@')
        .map_or(after_scheme, |(_, h)| h);
    let host_port = host_part.split('/').next().unwrap_or(host_part);
    format!("postgresql://{user}@{host_port}/{db}")
}

fn down_sql() -> String {
    std::fs::read_to_string(
        repository().join("server/postgres/migrations/down/000061_remove_math_routing_heads.sql"),
    )
    .unwrap()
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
    let shape = std::env::var("POLIS_TEST_MATH_MAIN_SHAPE").unwrap_or_else(|_| "jsonb".into());
    assert!(
        matches!(shape.as_str(), "json" | "jsonb"),
        "bad shape {shape}"
    );
    if shape == "json" {
        t.batch_execute(
            "ALTER TABLE public.math_main ALTER COLUMN data TYPE json USING data::json;",
        )
        .unwrap();
    }
    t.batch_execute(
        "INSERT INTO users DEFAULT VALUES; \
         INSERT INTO conversations(zid, owner, topic) SELECT 1, max(uid), 'conv A' FROM users; \
         INSERT INTO conversations(zid, owner, topic) SELECT 2, max(uid), 'conv B' FROM users;",
    )
    .unwrap();
    drop(t);
    admin
        .batch_execute(&format!(
            "DO $$ BEGIN \
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN \
                 CREATE ROLE {LOGIN} LOGIN; END IF; \
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{READER_LOGIN}') THEN \
                 CREATE ROLE {READER_LOGIN} LOGIN; END IF; \
             END $$; \
             GRANT polis_queue_executor, polis_math_worker TO {LOGIN}; \
             GRANT polis_routing_reader TO {READER_LOGIN};"
        ))
        .unwrap();
    *built = true;
}

struct KillOnDrop(Option<std::process::Child>);
impl KillOnDrop {
    fn id(&self) -> u32 {
        self.0.as_ref().expect("child active").id()
    }
    fn wait_with_output(mut self) -> std::io::Result<std::process::Output> {
        self.0.take().expect("child active").wait_with_output()
    }
}
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct AlwaysFailStep {
    code: &'static str,
    permanent: bool,
}

impl Step for AlwaysFailStep {
    fn kind(&self) -> MathKind {
        polis_math_routing::KIND
    }

    fn run(
        &self,
        _ctx: &polis_queue_adapter::jobs::math::store::JobContext,
        _db: polis_queue_adapter::jobs::math::Read,
    ) -> std::result::Result<polis_queue_adapter::jobs::math::store::Output, StepFailure> {
        if self.permanent {
            Err(StepFailure::permanent(self.code))
        } else {
            Err(StepFailure::retry(self.code))
        }
    }
}

static CLUSTER_ROLES: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[allow(dead_code)]
enum ClusterRoleLock {
    Shared(std::sync::RwLockReadGuard<'static, ()>),
    Exclusive(std::sync::RwLockWriteGuard<'static, ()>),
}

struct Db {
    name: String,
    su: Client,
    cluster_lock: Rc<ClusterRoleLock>,
}

impl Db {
    fn new() -> Self {
        let lock = ClusterRoleLock::Shared(CLUSTER_ROLES.read().unwrap_or_else(|e| e.into_inner()));
        Self::create_with_lock(Rc::new(lock))
    }

    fn new_exclusive() -> Self {
        let lock =
            ClusterRoleLock::Exclusive(CLUSTER_ROLES.write().unwrap_or_else(|e| e.into_inner()));
        Self::create_with_lock(Rc::new(lock))
    }

    fn create_with_lock(cluster_lock: Rc<ClusterRoleLock>) -> Self {
        ensure_template();
        let name = format!("rh61_{}", Uuid::new_v4().simple());
        {
            let _serial = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
            admin
                .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
                .unwrap();
        }
        let su = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        Self {
            name,
            su,
            cluster_lock,
        }
    }

    fn set_math_main_shape(&mut self, shape: &str) {
        self.su
            .batch_execute(&format!(
                "ALTER TABLE public.math_main ALTER COLUMN data TYPE {shape} USING data::{shape}"
            ))
            .unwrap();
    }

    fn worker_client(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    fn reader_client(&self) -> Client {
        let mut c = Client::connect(&url_for(&self.name, READER_LOGIN), NoTls).unwrap();
        c.batch_execute(
            "SET search_path = pg_catalog; \
             SET default_transaction_read_only = on; \
             SET statement_timeout = 5000;",
        )
        .unwrap();
        c
    }

    fn environment(
        &self,
        zids: &[i32],
        rules: &[RuleConfig],
        more: &[(&str, &str)],
    ) -> HashMap<String, String> {
        let zids_str: String = zids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let rules_str: String = rules
            .iter()
            .map(RuleConfig::to_plain)
            .collect::<Vec<_>>()
            .join("\n");
        let mut m: HashMap<String, String> = [
            (program::ENV_SWITCH, "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "60".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "10".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
            ("POLIS_JOBS_ROUTING_CONVERSATIONS", zids_str),
            ("POLIS_JOBS_ROUTING_RULES", rules_str),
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

    fn program_with(
        &self,
        zids: &[i32],
        rules: &[RuleConfig],
        more: &[(&str, &str)],
        custom_step: Option<Box<dyn Step>>,
    ) -> (Routing, math::Worker, RoutingSettings) {
        let m = self.environment(zids, rules, more);
        let (cfg, settings) = match program::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(cfg, settings) => (cfg, settings),
            Load::Disabled => panic!("routing worker disabled"),
        };
        let mut prog = Routing::connected(&cfg, settings.clone()).unwrap();
        prog.configure(&cfg).unwrap();
        let steps = match custom_step {
            Some(s) => Steps::routing(s),
            None => prog.steps(),
        };
        let worker = math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"));
        (prog, worker, settings)
    }

    fn seed_math_main(&mut self, zid: i32, tick: i64, modified: Option<i64>, vote_ts: i64) {
        self.seed_math_main_weighted(zid, tick, modified, vote_ts, 3.0 + (tick as f64) * 0.1);
    }

    fn seed_math_main_weighted(
        &mut self,
        zid: i32,
        tick: i64,
        modified: Option<i64>,
        vote_ts: i64,
        w1: f64,
    ) {
        let data = json!({
            "comment-priorities": { "1": w1, "2": 1.0, "3": 2.0 },
            "tids": [1, 2, 3],
            "consensus": {"agree": [], "disagree": []},
            "group-votes": {},
            "meta-tids": [],
            "mod-out": [],
            "n": 3,
        })
        .to_string();
        let col_type: String = self
            .su
            .query_one(
                "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
                 WHERE attrelid = 'public.math_main'::regclass AND attname = 'data'",
                &[],
            )
            .unwrap()
            .get(0);
        let sql = format!(
            "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified) \
             VALUES($1, $2, $3::text::{col_type}, $4, $5, 1, $6) \
             ON CONFLICT (zid, math_env) DO UPDATE \
             SET data = EXCLUDED.data, last_vote_timestamp = EXCLUDED.last_vote_timestamp, \
                 math_tick = EXCLUDED.math_tick, modified = EXCLUDED.modified"
        );
        self.su
            .execute(&sql, &[&zid, &LABEL, &data, &vote_ts, &tick, &modified])
            .unwrap();
    }

    fn apply_000061(&self) -> anyhow::Result<()> {
        let release = polis_migrate::load(&repository().join("server/postgres/migrations"))?;
        let dsn = format!("{}?sslmode=disable", url_for(&self.name, "postgres"));
        let mut runner = polis_migrate::connect(&dsn)?;
        polis_migrate::apply(&mut runner, &release)?;
        Ok(())
    }

    fn read_served(&self, zid: i32, ck: &ChainKey) -> Option<(i64, Uuid, String, Vec<u8>)> {
        let mut reader = self.reader_client();
        let row = reader
            .query_opt(
                "SELECT v.order_key::int8, v.job_id, v.output_sha256, v.output \
                 FROM public.math_routing_weights v \
                 WHERE v.env = $1 AND v.zid = $2 AND v.chain_key = $3 \
                 ORDER BY (v.chain_state = 'active') DESC, v.order_key DESC, v.job_id ASC \
                 LIMIT 1",
                &[&ENV, &zid, &ck.as_str()],
            )
            .unwrap()?;
        Some((row.get(0), row.get(1), row.get(2), row.get(3)))
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.su.batch_execute("ROLLBACK");
        if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
            let _ = admin.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
        }
    }
}

/// Test 01: Real `polis-routing-jobs` binary runs on 000060 (Legacy) and
/// 000061 (`math_routing_heads`), refuses partial schema installs, and exits 2
/// on wrong label variable or bare rule string.
#[test]
fn test_01_clean_entry_modes_and_partial_schema_refusal() {
    let rule = RuleConfig::StoredWeights1;

    let bad_rule = std::process::Command::new(BIN)
        .env_clear()
        .env(program::ENV_SWITCH, "1")
        .env("QUEUE_DATABASE_URL", admin_url())
        .env("QUEUE_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1")
        .env("POLIS_JOBS_ROUTING_RULES", "stored-weights/1")
        .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL)
        .output()
        .unwrap();
    assert_eq!(bad_rule.status.code(), Some(2), "bare rule must exit 2");

    let wrong_var = std::process::Command::new(BIN)
        .env_clear()
        .env(program::ENV_SWITCH, "1")
        .env("QUEUE_DATABASE_URL", admin_url())
        .env("QUEUE_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1")
        .env("POLIS_JOBS_ROUTING_RULES", rule.to_plain())
        .env("POLIS_JOBS_ROUTING_LABEL", LABEL)
        .output()
        .unwrap();
    assert_eq!(
        wrong_var.status.code(),
        Some(2),
        "wrong label variable must exit 2"
    );

    let mut db = Db::new();
    db.seed_math_main(1, 4, Some(1000), 1000);
    let child = KillOnDrop(Some(
        std::process::Command::new(BIN)
            .env_clear()
            .env(program::ENV_SWITCH, "1")
            .env("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN))
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("POLIS_JOBS_POLL_SECONDS", "1")
            .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1")
            .env("POLIS_JOBS_ROUTING_RULES", rule.to_plain())
            .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while db
        .su
        .query_one(
            "SELECT count(*) FROM public.math_routing_weights WHERE env=$1 AND order_key=4",
            &[&ENV],
        )
        .unwrap()
        .get::<_, i64>(0)
        == 0
    {
        assert!(
            std::time::Instant::now() < until,
            "daemon did not publish on 000061"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let _ = child.wait_with_output().unwrap();

    // Keep both databases under one read lock. A second read can wait
    // behind a writer that is itself waiting for the first read to finish.
    let mut db_legacy = Db::create_with_lock(Rc::clone(&db.cluster_lock));
    db_legacy.su.batch_execute(&down_sql()).unwrap();
    db_legacy.seed_math_main(1, 7, Some(2000), 2000);
    let child2 = KillOnDrop(Some(
        std::process::Command::new(BIN)
            .env_clear()
            .env(program::ENV_SWITCH, "1")
            .env("QUEUE_DATABASE_URL", url_for(&db_legacy.name, LOGIN))
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("POLIS_JOBS_POLL_SECONDS", "1")
            .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1")
            .env("POLIS_JOBS_ROUTING_RULES", rule.to_plain())
            .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let until2 = std::time::Instant::now() + Duration::from_secs(20);
    while db_legacy
        .su
        .query_one(
            "SELECT count(*) FROM public.math_routing_weights WHERE env=$1 AND order_key=7",
            &[&ENV],
        )
        .unwrap()
        .get::<_, i64>(0)
        == 0
    {
        assert!(
            std::time::Instant::now() < until2,
            "daemon did not publish on legacy 000060"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid2 = child2.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid2])
            .status()
            .unwrap()
            .success()
    );
    let _ = child2.wait_with_output().unwrap();

    db.su
        .batch_execute(
            "DROP FUNCTION public.routing_publish(text,integer,text,uuid,uuid,uuid,bigint,bigint,bigint,text,text,text,bytea,text,jsonb,text)",
        )
        .unwrap();
    let partial = std::process::Command::new(BIN)
        .env_clear()
        .env(program::ENV_SWITCH, "1")
        .env("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN))
        .env("QUEUE_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1")
        .env("POLIS_JOBS_ROUTING_RULES", rule.to_plain())
        .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL)
        .output()
        .unwrap();
    assert!(
        !partial.status.success(),
        "partial schema must refuse startup"
    );
    let stderr = String::from_utf8_lossy(&partial.stderr);
    assert!(
        stderr.contains("routing_weights_partial_schema"),
        "expected partial schema error, got: {stderr}"
    );
}

/// Test 02: SQL owns zero business policy — wrong revision, root, tail,
/// predecessor SHA, error code, attempt presence, or admitted metadata yields
/// zero mutation; priority=2 & max_attempts=3 round-trip from Rust; worker
/// cannot rearm a stopped chain; explicit operator rearm makes unchanged input
/// due once.
#[test]
fn test_02_policy_stale_observation_and_rust_queue_settings() {
    let mut db = Db::new();
    let rule = RuleConfig::StoredWeights1;
    db.seed_math_main(1, 1, Some(1000), 1000);
    let (mut prog, mut worker, settings) = db.program_with(&[1], &[rule], &[], None);
    let ck = settings.chain_key(1, &rule);

    prog.admit(&mut worker, &mut Pace::none()).unwrap();
    let Pass::Ran {
        job_id: first_job,
        outcome: Outcome::Succeeded,
    } = worker.pass().unwrap()
    else {
        panic!("expected tick 1 publish");
    };
    let head = store::read_routing_head(&mut db.su, ENV, 1, ck.as_str())
        .unwrap()
        .unwrap();
    let first_sha: String = db
        .su
        .query_one(
            "SELECT output_sha256 FROM public.math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &first_job],
        )
        .unwrap()
        .get(0);

    db.seed_math_main(1, 2, Some(2000), 2000);
    let mut wc = db.worker_client();
    let fake_man = b"{\"schema\":\"polis-math.routing-admission/2\"}";
    let fake_frame = b"{\"schema\":\"polis-math.admission/1\"}";
    let man_sha = store::put_input(&mut wc, ENV, 1, fake_man).unwrap();
    let frame_sha = store::put_input(&mut wc, ENV, 1, fake_frame).unwrap();
    let frame_json = json!({"schema": "polis-math.admission/1"});
    let probe_job = Uuid::new_v4();
    let probe_run = Uuid::new_v4();

    let call = |wc: &mut Client,
                exp_rev: i64,
                exp_root: Uuid,
                exp_tail: Uuid,
                exp_sha: &str,
                src_mod: Option<i64>| {
        store::call_routing_admit(
            wc,
            &store::RoutingAdmitParams {
                env: ENV,
                zid: 1,
                chain_key: ck.as_str(),
                math_env: LABEL,
                expected_revision: Some(exp_rev),
                build_rank: RELEASE_RANK,
                build_digest: CODE_DIGEST,
                expected_root_job_id: Some(exp_root),
                expected_chain_state: Some("active"),
                expected_tail_job_id: Some(exp_tail),
                expected_tail_state: Some("succeeded"),
                expected_prev_output_sha: Some(exp_sha),
                expected_source: polis_math_routing::policy::SourceTuple {
                    tick: 2,
                    modified: src_mod,
                    vote_ts: Some(2000),
                },
                action: "continue_chain",
                end_state: None,
                end_reason: None,
                refused_order_key: None,
                refused_source_id: None,
                refused_reason: None,
                job_id: Some(probe_job),
                run_id: Some(probe_run),
                source_id: Some("tick:2;probe"),
                priority: Some(2),
                max_attempts: Some(3),
                manifest_sha: Some(&man_sha),
                frame_sha: Some(&frame_sha),
                frame_json: Some(&frame_json),
            },
        )
        .unwrap()
    };

    assert_eq!(
        call(
            &mut wc,
            head.revision + 9,
            first_job,
            first_job,
            &first_sha,
            Some(2000)
        )["outcome"],
        "revision_mismatch"
    );
    assert_eq!(
        call(
            &mut wc,
            head.revision,
            Uuid::new_v4(),
            first_job,
            &first_sha,
            Some(2000)
        )["outcome"],
        "chain_mismatch"
    );
    assert_eq!(
        call(
            &mut wc,
            head.revision,
            first_job,
            Uuid::new_v4(),
            &first_sha,
            Some(2000)
        )["outcome"],
        "tail_mismatch"
    );
    assert_eq!(
        call(
            &mut wc,
            head.revision,
            first_job,
            first_job,
            &"0".repeat(64),
            Some(2000)
        )["outcome"],
        "tail_mismatch"
    );
    assert_eq!(
        call(
            &mut wc,
            head.revision,
            first_job,
            first_job,
            &first_sha,
            None
        )["outcome"],
        "source_changed"
    );

    let ok = call(
        &mut wc,
        head.revision,
        first_job,
        first_job,
        &first_sha,
        Some(2000),
    );
    assert_eq!(ok["outcome"], "ok", "{ok}");
    let qrow = db
        .su
        .query_one(
            "SELECT priority, max_attempts FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &probe_job],
        )
        .unwrap();
    assert_eq!((qrow.get::<_, i16>(0), qrow.get::<_, i32>(1)), (2, 3));

    let obs = store::observe_job_via_pd_view(&mut wc, ENV, probe_job)
        .unwrap()
        .unwrap();
    let head2 = store::read_routing_head(&mut db.su, ENV, 1, ck.as_str())
        .unwrap()
        .unwrap();
    let bad_settle = store::call_routing_settle(
        &mut wc,
        &RoutingSettleParams {
            env: ENV,
            zid: 1,
            chain_key: ck.as_str(),
            expected_revision: head2.revision,
            build_rank: RELEASE_RANK,
            build_digest: CODE_DIGEST,
            action: "cancel_unstarted_and_supersede",
            root_job_id: Some(first_job),
            job_id: Some(probe_job),
            expected_chain_state: Some("active"),
            expected_chain_failure: None,
            expected_job_state: Some(&obs.state),
            expected_job_version: Some(obs.version),
            expected_mgmt_version: Some(obs.mgmt_version),
            expected_attempt_id: obs.attempt_id,
            expected_error_code: Some("wrong_error"),
            expected_has_attempts: Some(false),
            owner: None,
            attempt: None,
            lease_epoch: None,
            end_action: None,
            end_error: None,
            target_chain_state: Some("superseded"),
            target_state_reason: Some("test"),
            target_failure_reason: None,
            advance_fence: false,
        },
    )
    .unwrap();
    assert_eq!(
        bad_settle["outcome"], "observation_mismatch",
        "{bad_settle}"
    );

    let (_, mut failing, _) = db.program_with(
        &[1],
        &[rule],
        &[],
        Some(Box::new(AlwaysFailStep {
            code: "routing_plan_refused",
            permanent: true,
        })),
    );
    let lease = worker.claim().unwrap().expect("claim probe_job");
    assert_eq!(lease.job_id, probe_job);
    assert!(matches!(
        failing.run_claimed(&lease).unwrap(),
        Outcome::Failed { .. }
    ));
    let head3 = store::read_routing_head(&mut db.su, ENV, 1, ck.as_str())
        .unwrap()
        .unwrap();
    let obs3 = store::observe_job_via_pd_view(&mut wc, ENV, probe_job)
        .unwrap()
        .unwrap();
    let forbid = store::call_routing_settle(
        &mut wc,
        &RoutingSettleParams {
            env: ENV,
            zid: 1,
            chain_key: ck.as_str(),
            expected_revision: head3.revision,
            build_rank: RELEASE_RANK,
            build_digest: CODE_DIGEST,
            action: "settle_chain",
            root_job_id: Some(first_job),
            job_id: Some(probe_job),
            expected_chain_state: Some("stopped"),
            expected_chain_failure: obs3.error_code.as_deref(),
            expected_job_state: Some(&obs3.state),
            expected_job_version: Some(obs3.version),
            expected_mgmt_version: Some(obs3.mgmt_version),
            expected_attempt_id: obs3.attempt_id,
            expected_error_code: obs3.error_code.as_deref(),
            expected_has_attempts: Some(obs3.has_attempts),
            owner: None,
            attempt: None,
            lease_epoch: None,
            end_action: None,
            end_error: None,
            target_chain_state: Some("superseded"),
            target_state_reason: Some("operator_rearmed"),
            target_failure_reason: None,
            advance_fence: false,
        },
    )
    .unwrap();
    assert_eq!(forbid["outcome"], "rearm_forbidden", "{forbid}");

    // Explicit owner-role checked rearm transaction (no extra SQL routine):
    // compares exact revision & stopped root, marks only that root superseded
    // with `operator_rearmed`, bumps revision -> unchanged tick 2 becomes due ONCE!
    db.su
        .batch_execute(&format!(
            "BEGIN; \
             UPDATE public.math_job_chains SET state='superseded', state_reason='operator_rearmed', updated_at=clock_timestamp() \
              WHERE env='{ENV}' AND root_job_id='{first_job}' AND state='stopped'; \
             UPDATE public.math_routing_heads SET revision=revision+1 \
              WHERE env='{ENV}' AND zid=1 AND chain_key='{}' AND revision={}; \
             COMMIT;",
            ck.as_str(),
            head3.revision
        ))
        .unwrap();
    prog.admit(&mut worker, &mut Pace::none()).unwrap();
    assert!(matches!(
        worker.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 2);
}

/// Test 03: Incomplete drain refusal across 35 queued jobs AND each state
/// individually (queued, running, retry_wait, parked, expired lease, unswept
/// dead tail) for BOTH `up` AND `down`, on BOTH `json` and `jsonb`!
#[test]
fn test_03_upgrade_race_and_incomplete_drain_all_states() {
    let rule = RuleConfig::StoredWeights1;
    for shape in ["json", "jsonb"] {
        for case in [
            "35_queued",
            "queued",
            "running",
            "retry_wait",
            "parked",
            "expired",
            "unswept_dead",
        ] {
            let mut db = Db::new();
            db.su.batch_execute(&down_sql()).unwrap();
            db.set_math_main_shape(shape);
            db.seed_math_main(1, 1, Some(1000), 1000);
            let (mut prog, mut worker, _) = db.program_with(&[1], &[rule], &[], None);
            prog.admit(&mut worker, &mut Pace::none()).unwrap();
            let job_id: Uuid = db
                .su
                .query_one(
                    "SELECT job_id FROM public.polis_queue_jobs WHERE env=$1 LIMIT 1",
                    &[&ENV],
                )
                .unwrap()
                .get(0);

            match case {
                "35_queued" => {
                    for extra in 2..=35 {
                        let extra_ck = format!("{extra:064x}");
                        let jid = Uuid::new_v4();
                        db.su
                            .execute(
                                "SELECT public.pd_enqueue($1, 1, $2, 'math', $3, $4, $5, $5, 'math-input:'||$4, $4, $4, $6, 1::smallint, 1, 'math_compute', NULL, $2, '{}'::jsonb)",
                                &[&ENV, &format!("math:{jid}"), &format!("math:{extra_ck}:t1"), &"a".repeat(64), &jid, &CODE_DIGEST],
                            )
                            .unwrap();
                        db.su
                            .execute(
                                "INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) VALUES($1, $2, 1, 'routing_weights', $3, 'active')",
                                &[&ENV, &jid, &extra_ck],
                            )
                            .unwrap();
                        db.su
                            .execute(
                                "INSERT INTO public.math_job_admissions(env, job_id, zid, root_job_id, source_id) VALUES($1, $2, 1, $2, 'tick:1')",
                                &[&ENV, &jid],
                            )
                            .unwrap();
                    }
                }
                "queued" => {}
                "running" => {
                    let _lease = worker.claim().unwrap().expect("claim running");
                }
                "expired" => {
                    let _lease = worker.claim().unwrap().expect("claim expired");
                    db.su
                        .execute(
                            "UPDATE public.polis_queue_jobs SET locked_until = clock_timestamp() - interval '60 seconds' WHERE env=$1 AND job_id=$2",
                            &[&ENV, &job_id],
                        )
                        .unwrap();
                }
                "retry_wait" => {
                    db.su
                        .execute(
                            "UPDATE public.polis_queue_jobs SET state='retry_wait' WHERE env=$1 AND job_id=$2",
                            &[&ENV, &job_id],
                        )
                        .unwrap();
                }
                "parked" => {
                    db.su
                        .execute(
                            "UPDATE public.polis_queue_jobs SET state='parked' WHERE env=$1 AND job_id=$2",
                            &[&ENV, &job_id],
                        )
                        .unwrap();
                }
                "unswept_dead" => {
                    db.su
                        .execute(
                            "UPDATE public.polis_queue_jobs SET state='dead', last_error_code='routing_reads_failed' WHERE env=$1 AND job_id=$2",
                            &[&ENV, &job_id],
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }

            drop(prog);
            drop(worker);

            // The catalog is unchanged by in-flight jobs or unsettled tails.
            assert!(report(&db, "postgres").blockers.is_empty());
            let err = db.apply_000061().unwrap_err();
            assert!(
                db.su
                    .query_one(
                        "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NULL",
                        &[],
                    )
                    .unwrap()
                    .get::<_, bool>(0),
                "shape={shape} case={case}: failed up must leave math_routing_heads absent ({err:#})"
            );
        }

        let mut db61 = Db::new();
        db61.set_math_main_shape(shape);
        db61.seed_math_main(1, 1, Some(1000), 1000);
        let (mut prog, mut worker, _) = db61.program_with(&[1], &[rule], &[], None);
        prog.admit(&mut worker, &mut Pace::none()).unwrap();
        drop(prog);
        drop(worker);
        assert!(
            db61.su.batch_execute(&down_sql()).is_err(),
            "down must refuse queued job on {shape}"
        );
        let _ = db61.su.batch_execute("ROLLBACK");
        assert!(
            db61.su
                .query_one(
                    "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NOT NULL",
                    &[],
                )
                .unwrap()
                .get::<_, bool>(0),
            "refused down must preserve 000061 schema on {shape}"
        );
    }
}

/// Test 04: Idle legacy `000060` daemon held across `up` is fenced at the DB
/// boundary (`SECURITY INVOKER` trigger rolls back entire tx + 7-arg `pq_claim`
/// refuses routing & mixed lists) — zero orphan queue jobs, inputs, admissions,
/// or results for tick 4->5 AND first-ever scope, while other kinds still work!
#[test]
fn test_04_idle_and_first_ever_legacy_writer_fenced() {
    let rule = RuleConfig::StoredWeights1;
    for shape in ["json", "jsonb"] {
        let mut db = Db::new();
        db.su.batch_execute(&down_sql()).unwrap();
        db.set_math_main_shape(shape);
        db.seed_math_main(1, 4, Some(4000), 4000);

        let mut daemon = KillOnDrop(Some(
            std::process::Command::new(
                std::env::var("POLIS_LEGACY_ROUTING_JOBS_BIN").unwrap_or_else(|_| BIN.into()),
            )
            .env_clear()
            .env(program::ENV_SWITCH, "1")
            .env("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN))
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback")
            .env("POLIS_JOBS_POLL_SECONDS", "1")
            .env("POLIS_JOBS_ROUTING_CONVERSATIONS", "1,2")
            .env("POLIS_JOBS_ROUTING_RULES", rule.to_plain())
            .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap(),
        ));
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while db
            .su
            .query_one(
                "SELECT count(*) FROM public.math_routing_weights WHERE env=$1 AND zid=1 AND order_key=4",
                &[&ENV],
            )
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {
            assert!(
                std::time::Instant::now() < until,
                "000060 daemon did not publish tick 4 on {shape}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        db.apply_000061().unwrap();
        let before_jobs: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM public.polis_queue_jobs WHERE env=$1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        let before_inputs: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM public.math_job_inputs WHERE env=$1",
                &[&ENV],
            )
            .unwrap()
            .get(0);

        db.su.batch_execute("CREATE SEQUENCE public.legacy_attempt;
            CREATE FUNCTION public.observe_attempt() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path=pg_catalog AS $$
            BEGIN PERFORM nextval('public.legacy_attempt'); RETURN NEW; END $$;
            CREATE TRIGGER before_fence BEFORE INSERT OR UPDATE ON public.math_job_chains
            FOR EACH ROW EXECUTE FUNCTION public.observe_attempt();
            CREATE TRIGGER before_fence BEFORE INSERT ON public.math_job_admissions
            FOR EACH ROW EXECUTE FUNCTION public.observe_attempt()").unwrap();
        db.seed_math_main(1, 5, Some(5000), 5000);
        db.seed_math_main(2, 1, Some(5000), 5000);
        // A sequence witnesses an attempted write even when the fence rolls
        // its transaction back. Check both an update and a first admission.
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while !db
            .su
            .query_one("SELECT is_called FROM public.legacy_attempt", &[])
            .unwrap()
            .get::<_, bool>(0)
        {
            assert!(daemon.0.as_mut().unwrap().try_wait().unwrap().is_none());
            assert!(
                std::time::Instant::now() < until,
                "legacy process never reached the fence"
            );
            std::thread::sleep(Duration::from_millis(50));
        }

        let after_jobs: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM public.polis_queue_jobs WHERE env=$1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        let after_inputs: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM public.math_job_inputs WHERE env=$1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            after_jobs, before_jobs,
            "idle 000060 daemon must leave 0 orphan queue jobs on {shape}"
        );
        assert_eq!(
            after_inputs, before_inputs,
            "idle 000060 daemon must leave 0 orphan inputs on {shape}"
        );

        let mut wc = db.worker_client();
        for kinds in [vec!["routing_weights"], vec!["pca", "routing_weights"]] {
            let err = wc
                .query_one(
                    "SELECT public.pq_claim($1, 1::smallint, $2, $3, 60, 'math_compute', $4::text[])",
                    &[&ENV, &Uuid::new_v4(), &Uuid::new_v4(), &kinds],
                )
                .unwrap_err();
            assert_eq!(
                err.code().map(|c| c.code()),
                Some("42501"),
                "pq_claim({kinds:?}) must refuse with 42501"
            );
        }

        let fake_root = Uuid::new_v4();
        let err_chain = wc
            .execute(
                "INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) \
                 VALUES($1, $2, 1, 'routing_weights', $3, 'active')",
                &[&ENV, &fake_root, &"c".repeat(64)],
            )
            .unwrap_err();
        assert_eq!(
            err_chain.code().map(|c| c.code()),
            Some("42501"),
            "direct routing_weights chain insert must fail 42501"
        );

        let pca_claim: serde_json::Value = wc
            .query_one(
                "SELECT public.pq_claim($1, 1::smallint, $2, $3, 60, 'math_compute', ARRAY['pca'])",
                &[&ENV, &Uuid::new_v4(), &Uuid::new_v4()],
            )
            .unwrap()
            .get(0);
        assert_eq!(pca_claim["outcome"], "none");
        drop(wc);
        assert!(daemon.0.as_mut().unwrap().try_wait().unwrap().is_none());
        drop(daemon);
        db.su.batch_execute(&down_sql()).unwrap();
        let _resumed = KillOnDrop(Some(
            std::process::Command::new(
                std::env::var("POLIS_LEGACY_ROUTING_JOBS_BIN").unwrap_or_else(|_| BIN.into()),
            )
            .env_clear()
            .envs(db.environment(&[1, 2], &[rule], &[]))
            .spawn()
            .unwrap(),
        ));
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while db.su.query_one("SELECT count(*) FROM math_routing_weights WHERE env=$1 AND (zid,order_key) IN ((1,5),(2,1))",&[&ENV]).unwrap().get::<_,i64>(0)!=2 {
            assert!(std::time::Instant::now()<until,"legacy process failed to resume on {shape}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Test 05: Effective terminal (`routing_plan_refused`, with AND without prior
/// result) stays stopped across 000061 upgrade, tick advance, restart, and new
/// build until explicit operator rearm; meanwhile a real stopped
/// `routing_reads_failed` chain at tick 4 advances cleanly to tick 6 like 000060!
#[test]
fn test_05_effective_terminal_vs_lost_reasons_across_upgrade() {
    let rule = RuleConfig::StoredWeights1;
    for shape in ["json", "jsonb"] {
        let mut db = Db::new();
        db.su.batch_execute(&down_sql()).unwrap();
        db.set_math_main_shape(shape);
        db.su
            .execute(
                "INSERT INTO public.conversations(zid, owner, topic) \
                 SELECT 3, max(uid), 'conv C' FROM public.users ON CONFLICT DO NOTHING",
                &[],
            )
            .unwrap();
        db.seed_math_main(1, 1, Some(1000), 1000);
        db.seed_math_main(2, 1, Some(1000), 1000);
        db.seed_math_main(3, 4, Some(1000), 1000);

        let (mut prog0, mut w0, s0) = db.program_with(&[1, 2, 3], &[rule], &[], None);
        let (_, mut perm_fail0, _) = db.program_with(
            &[1, 2, 3],
            &[rule],
            &[],
            Some(Box::new(AlwaysFailStep {
                code: "routing_plan_refused",
                permanent: true,
            })),
        );
        let (_, mut lost_fail0, _) = db.program_with(
            &[1, 2, 3],
            &[rule],
            &[],
            Some(Box::new(AlwaysFailStep {
                code: "routing_reads_failed",
                permanent: true,
            })),
        );
        let ck1 = s0.chain_key(1, &rule);
        let ck2 = s0.chain_key(2, &rule);
        let ck3 = s0.chain_key(3, &rule);

        prog0.admit(&mut w0, &mut Pace::none()).unwrap();
        for _ in 0..3 {
            let lease = w0.claim().unwrap().expect("claim initial");
            let zid: i32 = db
                .su
                .query_one(
                    "SELECT c.zid FROM public.math_job_admissions a JOIN public.math_job_chains c \
                     ON c.env=a.env AND c.root_job_id=a.root_job_id WHERE a.env=$1 AND a.job_id=$2",
                    &[&ENV, &lease.job_id],
                )
                .unwrap()
                .get(0);
            if zid == 2 {
                assert!(matches!(
                    perm_fail0.run_claimed(&lease).unwrap(),
                    Outcome::Failed { .. }
                ));
            } else {
                assert_eq!(w0.run_claimed(&lease).unwrap(), Outcome::Succeeded);
            }
        }
        db.seed_math_main(1, 2, Some(2000), 2000);
        db.seed_math_main(3, 5, Some(2000), 2000);
        prog0.admit(&mut w0, &mut Pace::none()).unwrap();
        for _ in 0..2 {
            let lease = w0.claim().unwrap().expect("claim second");
            let zid: i32 = db
                .su
                .query_one(
                    "SELECT c.zid FROM public.math_job_admissions a JOIN public.math_job_chains c \
                     ON c.env=a.env AND c.root_job_id=a.root_job_id WHERE a.env=$1 AND a.job_id=$2",
                    &[&ENV, &lease.job_id],
                )
                .unwrap()
                .get(0);
            if zid == 1 {
                assert!(matches!(
                    perm_fail0.run_claimed(&lease).unwrap(),
                    Outcome::Failed { .. }
                ));
            } else {
                assert!(matches!(
                    lost_fail0.run_claimed(&lease).unwrap(),
                    Outcome::Failed { .. }
                ));
            }
        }
        drop(prog0);
        drop(w0);
        drop(perm_fail0);
        drop(lost_fail0);

        db.apply_000061().unwrap();

        db.seed_math_main(1, 6, Some(6000), 6000);
        db.seed_math_main(2, 6, Some(6000), 6000);
        db.seed_math_main(3, 6, Some(6000), 6000);
        let (mut prog1, mut w1, _) = db.program_with(&[1, 2, 3], &[rule], &[], None);
        prog1.admit(&mut w1, &mut Pace::none()).unwrap();
        assert!(matches!(
            w1.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        ));
        assert!(matches!(w1.pass().unwrap(), Pass::Idle));

        assert_eq!(
            db.read_served(1, &ck1).unwrap().0,
            1,
            "zid=1 permanent stop violated on {shape}"
        );
        assert!(
            db.read_served(2, &ck2).is_none(),
            "zid=2 first-job permanent stop violated on {shape}"
        );
        assert_eq!(
            db.read_served(3, &ck3).unwrap().0,
            6,
            "zid=3 recoverable routing_reads_failed must advance to 6 on {shape}"
        );
    }
}

/// Test 06: Tick reset (`4 -> 1` stopped -> `down` refuses) AND equal-tick
/// `4 -> 1 -> 4` with DIFFERENT output weights proving exact `ASC` tiebreak
/// preservation across `before/up/down/reapply` and `down` refusal when the
/// pointer diverges from M51's ASC winner!
#[test]
fn test_06_tick_reset_and_equal_tick_asc_uuid_tiebreak_bytes() {
    let rule = RuleConfig::StoredWeights1;
    for shape in ["json", "jsonb"] {
        {
            let mut db = Db::new();
            db.set_math_main_shape(shape);
            let (mut prog, mut w, settings) = db.program_with(&[1], &[rule], &[], None);
            let ck = settings.chain_key(1, &rule);
            db.seed_math_main(1, 4, Some(4000), 4000);
            prog.admit(&mut w, &mut Pace::none()).unwrap();
            assert!(matches!(
                w.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ));

            db.seed_math_main(1, 1, Some(5000), 5000);
            prog.admit(&mut w, &mut Pace::none()).unwrap();
            assert!(matches!(
                w.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ));

            db.seed_math_main(1, 2, Some(6000), 6000);
            let (_, mut fail_w, _) = db.program_with(
                &[1],
                &[rule],
                &[],
                Some(Box::new(AlwaysFailStep {
                    code: "routing_plan_refused",
                    permanent: true,
                })),
            );
            prog.admit(&mut w, &mut Pace::none()).unwrap();
            let lease = w.claim().unwrap().expect("claim tick 2");
            assert!(matches!(
                fail_w.run_claimed(&lease).unwrap(),
                Outcome::Failed { .. }
            ));
            drop(prog);
            drop(w);
            drop(fail_w);

            assert_eq!(db.read_served(1, &ck).unwrap().0, 1);
            let err = db.su.batch_execute(&down_sql()).unwrap_err();
            let _ = db.su.batch_execute("ROLLBACK");
            let msg = err.as_db_error().map(|d| d.message()).unwrap_or("");
            assert!(
                msg.contains("would change the selected result"),
                "expected down refusal on {shape}: {msg}"
            );
            assert_eq!(db.read_served(1, &ck).unwrap().0, 1);
        }

        // Equal-tick 4 -> 1 -> 4 with different weights: force BOTH UUID orderings!
        let mut saw_smaller_newer = false;
        let mut saw_larger_newer = false;
        for _ in 0..32 {
            if saw_smaller_newer && saw_larger_newer {
                break;
            }
            let mut db = Db::new();
            db.su.batch_execute(&down_sql()).unwrap();
            db.set_math_main_shape(shape);
            let (mut prog0, mut w0, settings0) = db.program_with(&[1], &[rule], &[], None);
            let ck = settings0.chain_key(1, &rule);

            db.seed_math_main_weighted(1, 4, Some(4000), 4000, 3.0);
            prog0.admit(&mut w0, &mut Pace::none()).unwrap();
            let Pass::Ran {
                job_id: job_a,
                outcome: Outcome::Succeeded,
            } = w0.pass().unwrap()
            else {
                panic!()
            };

            db.seed_math_main_weighted(1, 1, Some(5000), 5000, 5.0);
            prog0.admit(&mut w0, &mut Pace::none()).unwrap();
            assert!(matches!(
                w0.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ));

            db.seed_math_main_weighted(1, 4, Some(6000), 6000, 9.5);
            prog0.admit(&mut w0, &mut Pace::none()).unwrap();
            let Pass::Ran {
                job_id: job_b,
                outcome: Outcome::Succeeded,
            } = w0.pass().unwrap()
            else {
                panic!()
            };

            let newer_smaller = job_b < job_a;
            if newer_smaller && saw_smaller_newer {
                continue;
            }
            if !newer_smaller && saw_larger_newer {
                continue;
            }
            if newer_smaller {
                saw_smaller_newer = true;
            } else {
                saw_larger_newer = true;
            }

            db.su
                .execute(
                    "UPDATE public.math_job_chains SET state='stopped', state_reason='tiebreak_test' \
                     WHERE env=$1 AND state='active'",
                    &[&ENV],
                )
                .unwrap();

            let expected_asc_winner = if job_a < job_b { job_a } else { job_b };
            let before = db.read_served(1, &ck).unwrap();
            assert_eq!(
                before.1, expected_asc_winner,
                "M51 reader must pick ASC job_id"
            );
            drop(prog0);
            drop(w0);

            db.apply_000061().unwrap();
            let after_up = db.read_served(1, &ck).unwrap();
            assert_eq!(
                after_up, before,
                "000061 up must preserve exact ASC winner job/sha/bytes on {shape}"
            );

            db.su.batch_execute(&down_sql()).unwrap();
            let after_down = db.read_served(1, &ck).unwrap();
            assert_eq!(
                after_down, before,
                "000061 down must preserve exact bytes on {shape}"
            );

            db.apply_000061().unwrap();
            let after_reapply = db.read_served(1, &ck).unwrap();
            assert_eq!(
                after_reapply, before,
                "000061 reapply must preserve exact bytes on {shape}"
            );

            let other = if expected_asc_winner == job_a {
                job_b
            } else {
                job_a
            };
            db.su
                .execute(
                    "UPDATE public.math_routing_heads SET published_job_id=$3, revision=revision+1 \
                     WHERE env=$1 AND zid=1 AND chain_key=$2",
                    &[&ENV, &ck.as_str(), &other],
                )
                .unwrap();
            assert!(
                db.su.batch_execute(&down_sql()).is_err(),
                "down must refuse when pointer differs from ASC winner"
            );
            let _ = db.su.batch_execute("ROLLBACK");
        }
        assert!(
            saw_smaller_newer && saw_larger_newer,
            "failed to exercise both UUID orderings on {shape}"
        );
    }
}

/// Test 07: Exact ACL preservation (zero `math_main` grant/revoke, zero ledger
/// dependency, grants added after `up` preserved across `down`), restricted
/// reader boundary, 8 historical rows remain 8, and `public.migrations` 0->1->0->1->1!
#[test]
fn test_07_acl_preservation_no_ledger_and_runner_history() {
    let rule = RuleConfig::StoredWeights1;
    let acl_snapshot = |c: &mut Client| -> (Option<String>, Vec<(String, Option<String>)>) {
        let rel: Option<String> = c
            .query_one(
                "SELECT relacl::text FROM pg_catalog.pg_class WHERE oid = 'public.math_main'::regclass",
                &[],
            )
            .unwrap()
            .get(0);
        let cols: Vec<(String, Option<String>)> = c
            .query(
                "SELECT attname, attacl::text FROM pg_catalog.pg_attribute \
                 WHERE attrelid = 'public.math_main'::regclass AND attnum > 0 AND NOT attisdropped \
                 ORDER BY attnum",
                &[],
            )
            .unwrap()
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        (rel, cols)
    };

    for shape in ["json", "jsonb"] {
        for prior_grant in [
            None,
            Some("GRANT SELECT(zid) ON public.math_main TO polis_queue_owner"),
            Some(
                "GRANT SELECT(zid, math_env) ON public.math_main TO polis_queue_owner WITH GRANT OPTION",
            ),
            Some("GRANT SELECT ON public.math_main TO polis_queue_owner"),
        ] {
            let mut db = Db::new();
            db.su.batch_execute(&down_sql()).unwrap();
            db.set_math_main_shape(shape);
            if let Some(sql) = prior_grant {
                db.su.batch_execute(sql).unwrap();
            }
            let pre_acl = acl_snapshot(&mut db.su);

            let (mut prog0, mut w0, _) = db.program_with(&[1, 2], &[rule], &[], None);
            for tk in 1..=4 {
                db.seed_math_main(1, tk, Some(tk * 1000), tk * 1000);
                db.seed_math_main(2, tk, Some(tk * 1000), tk * 1000);
                prog0.admit(&mut w0, &mut Pace::none()).unwrap();
                assert!(matches!(
                    w0.pass().unwrap(),
                    Pass::Ran {
                        outcome: Outcome::Succeeded,
                        ..
                    }
                ));
                assert!(matches!(
                    w0.pass().unwrap(),
                    Pass::Ran {
                        outcome: Outcome::Succeeded,
                        ..
                    }
                ));
            }
            drop(prog0);
            drop(w0);

            let mig_count = |su: &mut Client| -> i64 {
                su.query_one(
                    "SELECT count(*) FROM public.migrations WHERE name='000061_add_math_routing_heads.sql'",
                    &[],
                )
                .unwrap()
                .get(0)
            };
            assert_eq!(mig_count(&mut db.su), 0);

            db.apply_000061().unwrap();
            assert_eq!(mig_count(&mut db.su), 1);
            assert_eq!(
                acl_snapshot(&mut db.su),
                pre_acl,
                "000061 must not touch math_main ACL on {shape}"
            );

            let mut reader = db.reader_client();
            let vis: i64 = reader
                .query_one(
                    "SELECT count(*) FROM public.math_routing_weights WHERE env=$1",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            assert_eq!(vis, 2);
            for forbidden_rel in [
                "public.math_routing_heads",
                "public.math_routing_source",
                "public.math_job_results",
                "public.math_job_chains",
            ] {
                assert!(
                    reader
                        .query_one(&format!("SELECT count(*) FROM {forbidden_rel}"), &[])
                        .is_err(),
                    "polis_routing_reader must not read {forbidden_rel}"
                );
            }
            let hist: i64 = db
                .su
                .query_one(
                    "SELECT count(*) FROM public.math_job_results WHERE env=$1",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            assert_eq!(hist, 8, "all 8 historical rows must remain intact");

            db.su
                .batch_execute("GRANT SELECT(math_tick) ON public.math_main TO polis_queue_owner")
                .unwrap();
            let post_extra_acl = acl_snapshot(&mut db.su);

            db.su.batch_execute(&down_sql()).unwrap();
            assert_eq!(mig_count(&mut db.su), 0);
            assert_eq!(
                acl_snapshot(&mut db.su),
                post_extra_acl,
                "down must preserve grants added after up"
            );

            db.apply_000061().unwrap();
            assert_eq!(mig_count(&mut db.su), 1);
            db.apply_000061().unwrap();
            assert_eq!(mig_count(&mut db.su), 1);

            db.su
                .execute(
                    "DELETE FROM public.migrations WHERE name='000061_add_math_routing_heads.sql'",
                    &[],
                )
                .unwrap();
            assert!(
                db.su.batch_execute(&down_sql()).is_err(),
                "missing migrations row must refuse down"
            );
            let _ = db.su.batch_execute("ROLLBACK");
        }
    }
}

/// Test 09: Exact paired `(zid, chain_key)` claim fencing, kind/env-scoped
/// reaping via `pq_reap_one`, higher-rank unstarted replacement without
/// stealing live leases, visible failure on same-rank digest conflict, and
/// explicit higher-rank rollback override!
#[test]
fn test_09_claim_build_rank_and_recovery_scope() {
    let r1 = RuleConfig::StoredWeights1;
    let r2 = RuleConfig::Uniform1;
    let mut db = Db::new();
    db.seed_math_main(1, 1, Some(1000), 1000);
    db.seed_math_main(2, 1, Some(1000), 1000);

    let (mut prog_a1, mut w_a1, s_a1) = db.program_with(&[1], &[r1], &[], None);
    let (_, mut w_cross, _) = db.program_with(&[1], &[r2], &[], None);
    let ck1 = s_a1.chain_key(1, &r1);

    prog_a1.admit(&mut w_a1, &mut Pace::none()).unwrap();
    assert!(
        w_cross.claim().unwrap().is_none(),
        "crossed (zid, chain_key) pair must never claim"
    );
    assert!(matches!(
        w_a1.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck1).unwrap().0, 1);

    let other_digest = "f".repeat(64);
    db.su
        .execute(
            "UPDATE public.math_routing_heads SET build_digest=$3 WHERE env=$1 AND zid=1 AND chain_key=$2",
            &[&ENV, &ck1.as_str(), &other_digest],
        )
        .unwrap();
    db.seed_math_main(1, 2, Some(2000), 2000);
    let d1 = url_for(&db.name, LOGIN);
    let d2 = d1.clone();
    let mut pool = ReadPool::new(
        move || Ok(Client::connect(&d1, NoTls)?),
        move || Ok(Client::connect(&d2, NoTls)?),
    );
    let report = admission::pass_with_mode(
        w_a1.db().unwrap(),
        &mut pool,
        &s_a1,
        &mut Pace::none(),
        &mut Default::default(),
        RoutingSchemaMode::ComputedHeads,
        &HeadRuntime::default(),
    )
    .unwrap();
    assert!(
        report
            .failed
            .iter()
            .any(|(_, _, why)| why.contains("routing_same_rank_digest_conflict")),
        "same rank + different digest MUST fail visibly: {report:?}"
    );

    let higher = (RELEASE_RANK + 1).to_string();
    let (mut prog_hi, mut w_hi, _) =
        db.program_with(&[1], &[r1], &[(ENV_BUILD_RANK, &higher)], None);
    prog_hi.admit(&mut w_hi, &mut Pace::none()).unwrap();
    assert!(matches!(
        w_hi.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck1).unwrap().0, 2);

    db.seed_math_main(1, 3, Some(3000), 3000);
    prog_a1.admit(&mut w_a1, &mut Pace::none()).unwrap();
    assert!(matches!(w_a1.pass().unwrap(), Pass::Idle));
    assert_eq!(db.read_served(1, &ck1).unwrap().0, 2);

    prog_hi.admit(&mut w_hi, &mut Pace::none()).unwrap();
    let queued_job: Uuid = db
        .su
        .query_one(
            "SELECT job_id FROM public.polis_queue_jobs WHERE env=$1 AND state='queued' LIMIT 1",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    let higher2 = (RELEASE_RANK + 2).to_string();
    let (mut prog_hi2, mut w_hi2, _) =
        db.program_with(&[1], &[r1], &[(ENV_BUILD_RANK, &higher2)], None);
    prog_hi2.admit(&mut w_hi2, &mut Pace::none()).unwrap();
    let old_q_state: String = db
        .su
        .query_one(
            "SELECT state FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &queued_job],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        old_q_state, "cancelled",
        "higher rank must cancel unstarted queued job"
    );
    assert!(matches!(
        w_hi2.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck1).unwrap().0, 3);

    db.seed_math_main(1, 4, Some(4000), 4000);
    prog_hi2.admit(&mut w_hi2, &mut Pace::none()).unwrap();
    let live_lease = w_hi2.claim().unwrap().expect("claim tick 4 live lease");
    let higher3 = (RELEASE_RANK + 3).to_string();
    let (mut prog_hi3, mut w_hi3, _) =
        db.program_with(&[1], &[r1], &[(ENV_BUILD_RANK, &higher3)], None);
    prog_hi3.admit(&mut w_hi3, &mut Pace::none()).unwrap();
    assert!(
        w_hi3.claim().unwrap().is_none(),
        "higher rank must not steal live lease"
    );
    assert_eq!(w_hi2.run_claimed(&live_lease).unwrap(), Outcome::Succeeded);
    assert_eq!(db.read_served(1, &ck1).unwrap().0, 4);

    let other_job = Uuid::new_v4();
    db.su
        .execute(
            "SELECT public.pd_enqueue('other-env', 1, $1, 'math', 'other:k:1', $2, $3, $3, 'math-input:'||$2, $2, $2, $4, 1::smallint, 1, 'math_compute', NULL, $1, '{}'::jsonb)",
            &[&format!("math:{other_job}"), &"b".repeat(64), &other_job, &CODE_DIGEST],
        )
        .unwrap();
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs SET state='running', owner_id=gen_random_uuid(), attempt_id=gen_random_uuid(), lease_epoch=1, attempt_count=1, locked_until=clock_timestamp()-interval '60 seconds' WHERE env='other-env' AND job_id=$1",
            &[&other_job],
        )
        .unwrap();
    let _ = w_hi3.reap().unwrap();
    let other_state: String = db
        .su
        .query_one(
            "SELECT state FROM public.polis_queue_jobs WHERE env='other-env' AND job_id=$1",
            &[&other_job],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        other_state, "running",
        "reap must never touch another environment"
    );
}

/// Test 11: Stale publish fencing — advance tick, delete source, reset tick,
/// and change ONLY `modified`/`last_vote_timestamp` metadata after capture ->
/// ZERO stale publish, atomic `routing_source_superseded` settle + supersede,
/// then clean recovery on live source with zero failure charge!
#[test]
fn test_11_captured_inputs_and_stale_publish_fenced() {
    let rule = RuleConfig::StoredWeights1;
    let mut db = Db::new();
    let (mut prog, mut w, settings) = db.program_with(&[1], &[rule], &[], None);
    let ck = settings.chain_key(1, &rule);

    db.seed_math_main(1, 1, Some(1000), 1000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 1);

    db.seed_math_main(1, 2, Some(2000), 2000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let lease2 = w.claim().unwrap().expect("claim tick 2");
    db.seed_math_main(1, 2, Some(2999), 2000);
    let out2 = w.run_claimed(&lease2).unwrap();
    assert!(
        matches!(out2, Outcome::Failed { ref code, .. } if code == "routing_source_superseded"),
        "changed metadata at same tick must end as routing_source_superseded, got {out2:?}"
    );
    assert_eq!(db.read_served(1, &ck).unwrap().0, 1);

    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 2);

    db.seed_math_main(1, 3, Some(3000), 3000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let lease3 = w.claim().unwrap().expect("claim tick 3");
    db.su
        .execute(
            "DELETE FROM public.math_main WHERE zid=1 AND math_env=$1",
            &[&LABEL],
        )
        .unwrap();
    let out3 = w.run_claimed(&lease3).unwrap();
    assert!(
        matches!(out3, Outcome::Failed { ref code, .. } if code == "routing_source_superseded")
    );
    assert_eq!(db.read_served(1, &ck).unwrap().0, 2);

    db.seed_math_main(1, 1, Some(4000), 4000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 1);
}

/// Test 12: Uncommitted pointer change is invisible to a second reader session
/// (and after rollback), and `55P03` lock contention on the head retries with
/// jitter while lease holds and publishes cleanly once lock releases!
#[test]
fn test_12_uncommitted_visibility_and_lock_contention_retry() {
    let rule = RuleConfig::StoredWeights1;
    let mut db = Db::new();
    let (mut prog, mut w, settings) = db.program_with(&[1], &[rule], &[], None);
    let ck = settings.chain_key(1, &rule);

    db.seed_math_main(1, 4, Some(4000), 4000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let Pass::Ran {
        job_id: j4,
        outcome: Outcome::Succeeded,
    } = w.pass().unwrap()
    else {
        panic!()
    };
    assert_eq!(db.read_served(1, &ck).unwrap().0, 4);

    db.seed_math_main(1, 3, Some(5000), 5000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 3);

    let mut blocker = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let mut btx = blocker.transaction().unwrap();
    btx.execute(
        "UPDATE public.math_routing_heads SET published_job_id=$3, revision=revision+1 \
         WHERE env=$1 AND zid=1 AND chain_key=$2",
        &[&ENV, &ck.as_str(), &j4],
    )
    .unwrap();
    assert_eq!(
        db.read_served(1, &ck).unwrap().0,
        3,
        "second session must not see uncommitted pointer"
    );
    btx.rollback().unwrap();
    assert_eq!(
        db.read_served(1, &ck).unwrap().0,
        3,
        "second session must still see tick 3 after rollback"
    );

    db.seed_math_main(1, 5, Some(6000), 6000);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let lease5 = w.claim().unwrap().expect("claim tick 5");
    let hold_dsn = url_for(&db.name, "postgres");
    let ck_str = ck.as_str().to_owned();
    let (tx_ready, rx_ready) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        let mut c = Client::connect(&hold_dsn, NoTls).unwrap();
        let mut tx = c.transaction().unwrap();
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array('routing_weights', $1::text, 1, $2::text)::text, 0))",
            &[&ENV, &ck_str],
        )
        .unwrap();
        tx_ready.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(180));
        tx.commit().unwrap();
    });
    rx_ready.recv().unwrap();
    assert_eq!(w.run_claimed(&lease5).unwrap(), Outcome::Succeeded);
    holder.join().unwrap();
    assert_eq!(db.read_served(1, &ck).unwrap().0, 5);
}

/// Test 13: Pre-capture backoff skip (panicking capture pool proves ZERO
/// `math_main.data` reads while backing off) AND `over_limit` refusal skips
/// unchanged generation, then recovers cleanly once document shrinks!
#[test]
fn test_13_backoff_skips_capture_and_over_limit_recovers_on_shrink() {
    let rule = RuleConfig::StoredWeights1;
    let mut db = Db::new();
    db.seed_math_main(1, 1, Some(1000), 1000);

    let (mut prog, mut w, settings) = db.program_with(
        &[1],
        &[rule],
        &[
            (ENV_RETRY_BACKOFF_SECONDS, "60,120"),
            (ENV_OVER_LIMIT_RECHECK_SECONDS, "300"),
        ],
        None,
    );
    let ck = settings.chain_key(1, &rule);

    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let lease = w.claim().unwrap().expect("claim tick 1");
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs SET locked_until = clock_timestamp() - interval '60 seconds' WHERE env=$1 AND job_id=$2",
            &[&ENV, &lease.job_id],
        )
        .unwrap();
    w.reap().unwrap();

    let due_dsn = url_for(&db.name, LOGIN);
    let mut no_capture = ReadPool::new(
        move || Ok(Client::connect(&due_dsn, NoTls)?),
        || panic!("admission tried to capture math_main.data while backing off"),
    );
    let runtime = HeadRuntime {
        build_rank: RELEASE_RANK,
        policy: polis_math_routing::policy::RoutingHeadPolicy {
            transient_backoff_secs: vec![60, 120],
            over_limit_recheck_secs: 300,
        },
        require_dedicated_env: false,
    };
    let mut wdb = db.worker_client();
    let r_skip = admission::pass_with_mode(
        &mut wdb,
        &mut no_capture,
        &settings,
        &mut Pace::none(),
        &mut Default::default(),
        RoutingSchemaMode::ComputedHeads,
        &runtime,
    )
    .unwrap();
    assert!(
        r_skip.acted.is_empty(),
        "backing-off head must skip before capture"
    );

    db.su
        .execute(
            "UPDATE public.polis_queue_jobs SET updated_at = clock_timestamp() - interval '65 seconds' WHERE env=$1 AND job_id=$2",
            &[&ENV, &lease.job_id],
        )
        .unwrap();
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 1);

    let mut small_settings = settings.clone();
    small_settings.max_capture_bytes = 64;
    db.seed_math_main(1, 2, Some(2000), 2000);
    let cap_dsn1 = url_for(&db.name, LOGIN);
    let cap_dsn2 = cap_dsn1.clone();
    let mut cap_pool = ReadPool::new(
        move || Ok(Client::connect(&cap_dsn1, NoTls)?),
        move || Ok(Client::connect(&cap_dsn2, NoTls)?),
    );
    let r_over = admission::pass_with_mode(
        &mut wdb,
        &mut cap_pool,
        &small_settings,
        &mut Pace::none(),
        &mut Default::default(),
        RoutingSchemaMode::ComputedHeads,
        &runtime,
    )
    .unwrap();
    assert_eq!(r_over.acted.len(), 1);
    assert!(matches!(
        r_over.acted[0].outcome,
        admission::Outcome::Refused(_)
    ));

    let r_still = admission::pass_with_mode(
        &mut wdb,
        &mut no_capture,
        &small_settings,
        &mut Pace::none(),
        &mut Default::default(),
        RoutingSchemaMode::ComputedHeads,
        &runtime,
    )
    .unwrap();
    assert!(r_still.acted.is_empty());

    db.seed_math_main(1, 3, Some(3000), 3000);
    db.su
        .execute(
            "UPDATE public.math_job_chains SET updated_at = clock_timestamp() - interval '305 seconds' WHERE env=$1 AND zid=1",
            &[&ENV],
        )
        .unwrap();
    let mut rec_settings = settings.clone();
    rec_settings.max_capture_bytes = 64 * 1024;
    let r_rec = admission::pass_with_mode(
        &mut wdb,
        &mut cap_pool,
        &rec_settings,
        &mut Pace::none(),
        &mut Default::default(),
        RoutingSchemaMode::ComputedHeads,
        &runtime,
    )
    .unwrap();
    assert_eq!(
        r_rec.admitted().len(),
        1,
        "over_limit must recover cleanly on shrink/limit change"
    );
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_eq!(db.read_served(1, &ck).unwrap().0, 3);
    // A completed retry must stay quiet even after losing all process state.
    drop(w);
    for restart in [false, true] {
        if restart {
            wdb = db.worker_client();
            let url = url_for(&db.name, LOGIN);
            no_capture = ReadPool::new(
                move || Ok(Client::connect(&url, NoTls)?),
                || panic!("captured a recovered tick after restart"),
            );
        }
        for _ in 0..2 {
            let pass = admission::pass_with_mode(
                &mut wdb,
                &mut no_capture,
                &rec_settings,
                &mut Pace::none(),
                &mut Default::default(),
                RoutingSchemaMode::ComputedHeads,
                &runtime,
            )
            .unwrap();
            assert!(pass.acted.is_empty() && pass.admitted().is_empty());
        }
    }
}

fn run_queued(w: &mut math::Worker) -> Vec<Uuid> {
    let mut out = Vec::new();
    while let Pass::Ran { job_id, .. } = w.pass().unwrap() {
        out.push(job_id);
    }
    out
}

/// Block 1: `down/000061` MUST refuse independently when:
///   (a) `polis-migrate`'s exact runner advisory lock (`5795970445610936679`)
///       is held in another session,
///   (b) `public.migrations.checksum` for `000061` is tampered (64 zeros),
///   (c) a retained `000061`-only `v2:` refusal cannot be recovered by `000060`.
#[test]
fn test_block1_down_runner_lock_tampered_checksum_and_legacy_stop() {
    for shape in ["json", "jsonb"] {
        let mut db = Db::new();
        db.set_math_main_shape(shape);
        let down = down_sql();

        // (a) Hold polis-migrate's EXACT runner advisory lock key (5795970445610936679)!
        let mut holder = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        let got: bool = holder
            .query_one(
                "SELECT pg_catalog.pg_try_advisory_lock(5795970445610936679::bigint)",
                &[],
            )
            .unwrap()
            .get(0);
        assert!(got, "holder must acquire runner advisory lock");

        let mut d1 = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        let err1 = d1.batch_execute(&down).unwrap_err();
        let msg1 = err1.as_db_error().map(|e| e.message()).unwrap_or("");
        assert!(
            msg1.contains("advisory lock"),
            "down must refuse when runner advisory lock is held ({shape}): {err1}"
        );
        let _ = d1.batch_execute("ROLLBACK");
        assert!(
            db.su
                .query_one(
                    "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NOT NULL",
                    &[],
                )
                .unwrap()
                .get::<_, bool>(0),
            "heads table must remain intact after lock refusal"
        );
        holder
            .execute(
                "SELECT pg_catalog.pg_advisory_unlock(5795970445610936679::bigint)",
                &[],
            )
            .unwrap();
        drop(holder);

        // (b) Tamper 000061's checksum in public.migrations to 64 zeros -> MUST refuse!
        let real_checksum: String = db
            .su
            .query_one(
                "SELECT checksum FROM public.migrations WHERE name = '000061_add_math_routing_heads.sql'",
                &[],
            )
            .unwrap()
            .get(0);
        db.su
            .execute(
                "UPDATE public.migrations SET checksum = repeat('0', 64) WHERE name = '000061_add_math_routing_heads.sql'",
                &[],
            )
            .unwrap();
        let mut d2 = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        let err2 = d2.batch_execute(&down).unwrap_err();
        let msg2 = err2.as_db_error().map(|e| e.message()).unwrap_or("");
        assert!(
            msg2.contains("checksum mismatch"),
            "down must refuse tampered 64-zero checksum ({shape}): {err2}"
        );
        let _ = d2.batch_execute("ROLLBACK");
        let rows_left: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM public.migrations WHERE name = '000061_add_math_routing_heads.sql'",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(rows_left, 1, "tampered history row must not be deleted");
        db.su
            .execute(
                "UPDATE public.migrations SET checksum = $1 WHERE name = '000061_add_math_routing_heads.sql'",
                &[&real_checksum],
            )
            .unwrap();

        // (c) Retain a 000061-only v2: refusal -> down MUST refuse as unrecoverable by 000060!
        db.seed_math_main(1, 1, Some(1000), 1000);
        let (mut p_cap, mut w_cap, _) = db.program_with(
            &[1],
            &[RuleConfig::StoredWeights1],
            &[("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "64")],
            None,
        );
        p_cap.admit(&mut w_cap, &mut Pace::none()).unwrap();
        let mut d3 = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        let err3 = d3.batch_execute(&down).unwrap_err();
        let msg3 = err3.as_db_error().map(|e| e.message()).unwrap_or("");
        assert!(
            msg3.contains("legacy 000060"),
            "down must refuse when 000061-only refusal state is retained ({shape}): {err3}"
        );
        let _ = d3.batch_execute("ROLLBACK");
    }
}

/// Block 2: `down/000061` MUST NEVER take `ACCESS EXCLUSIVE` on `public.math_main`
/// at any point through `COMMIT`, and MUST bound its transaction. Proven live on
/// BOTH `json` and `jsonb` while holding `down/000061` open right before `COMMIT`!
#[test]
fn test_block2_down_never_locks_math_main_through_commit() {
    for shape in ["json", "jsonb"] {
        let mut db = Db::new();
        db.set_math_main_shape(shape);
        db.seed_math_main(1, 1, Some(1000), 1000);
        let (mut prog, mut w, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);

        let down = down_sql();
        assert!(
            down.contains("SET LOCAL transaction_timeout"),
            "down/000061 must set transaction_timeout"
        );
        assert!(
            !down.contains("public.math_routing_source\n  IN ACCESS EXCLUSIVE"),
            "down/000061 must never recursively lock math_routing_source"
        );
        let down_open = down
            .rsplit_once("COMMIT;")
            .expect("down ends with COMMIT;")
            .0
            .to_owned();

        let mut migrator = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        migrator.batch_execute(&down_open).unwrap();

        let bad_locks: Vec<String> = db
            .su
            .query(
                "SELECT c.relname || ':' || l.mode \
                 FROM pg_locks l \
                 JOIN pg_class c ON c.oid = l.relation \
                 WHERE l.pid = (SELECT pid FROM pg_stat_activity WHERE datname = current_database() AND state = 'idle in transaction' LIMIT 1) \
                   AND c.relnamespace = 'public'::regnamespace \
                   AND ( \
                     (c.relname = 'math_main' AND l.mode <> 'AccessShareLock') \
                     OR c.relname IN ('votes','votes_latest_unique','comments','participants','conversations','zinvites') \
                   )",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect();
        assert!(
            bad_locks.is_empty(),
            "down/000061 held forbidden locks through commit ({shape}): {bad_locks:?}"
        );

        // Second session acquires ACCESS SHARE NOWAIT on math_main & zinvites
        // AND ROW EXCLUSIVE NOWAIT on all five participation tables with ZERO wait!
        let mut peer = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
        peer.batch_execute(
            "BEGIN; \
             LOCK TABLE public.math_main, public.zinvites IN ACCESS SHARE MODE NOWAIT; \
             LOCK TABLE public.votes, public.votes_latest_unique, public.comments, \
                        public.participants, public.conversations IN ROW EXCLUSIVE MODE NOWAIT; \
             SELECT count(*) FROM public.math_main; \
             COMMIT;",
        )
        .unwrap_or_else(|e| panic!("participation/math_main blocked during down ({shape}): {e}"));

        migrator.batch_execute("COMMIT;").unwrap();
        assert!(
            db.su
                .query_one(
                    "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NULL",
                    &[],
                )
                .unwrap()
                .get::<_, bool>(0),
            "down/000061 committed cleanly on {shape}"
        );
    }
}

/// Block 3:
///   (a) `ALTER DEFAULT PRIVILEGES FOR ROLE polis_queue_owner IN SCHEMA public
///       GRANT INSERT ON TABLES TO polis_math_worker` BEFORE applying `000061`
///       MUST NOT leave `polis_math_worker` with `INSERT` on `math_routing_heads`.
///   (b) Unexpected inherited role grant (`GRANT polis_math_worker TO polis_routing_reader`)
///       must block serving in the report and still allow installation.
///   (c) `detect_routing_schema_mode` MUST refuse disabled trigger or unreplaced reader view.
#[test]
fn test_block3_default_privileges_inherited_grants_and_full_protocol_check() {
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();

    // (a) Schema default granting INSERT/UPDATE/DELETE to worker and SELECT to reader!
    db.su
        .batch_execute(
            "ALTER DEFAULT PRIVILEGES FOR ROLE polis_queue_owner IN SCHEMA public \
             GRANT INSERT, UPDATE, DELETE ON TABLES TO polis_math_worker; \
             ALTER DEFAULT PRIVILEGES FOR ROLE polis_queue_owner IN SCHEMA public \
             GRANT SELECT ON TABLES TO polis_routing_reader;",
        )
        .unwrap();

    db.apply_000061().unwrap();

    let w_ins: bool = db
        .su
        .query_one(
            "SELECT has_table_privilege('polis_math_worker', 'public.math_routing_heads', 'INSERT')",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(
        !w_ins,
        "ALTER DEFAULT PRIVILEGES must not leave INSERT on math_routing_heads for polis_math_worker"
    );

    let mut worker = db.worker_client();
    let ins_err = worker
        .execute(
            "INSERT INTO public.math_routing_heads(env, zid, chain_key) VALUES('x', 1, repeat('a', 64))",
            &[],
        )
        .unwrap_err();
    assert_eq!(
        ins_err.as_db_error().map(|e| e.code().code()),
        Some("42501"),
        "actual restricted worker login must be denied INSERT on math_routing_heads"
    );

    let mut reader = db.reader_client();
    let r_err = reader
        .query("SELECT * FROM public.math_routing_heads", &[])
        .unwrap_err();
    assert_eq!(
        r_err.as_db_error().map(|e| e.code().code()),
        Some("42501"),
        "actual restricted reader login must be denied SELECT on math_routing_heads"
    );

    // (b) Inherited access matters both before and after installation.
    db.su.batch_execute(&down_sql()).unwrap();
    db.su
        .batch_execute("GRANT polis_math_worker TO polis_routing_reader;")
        .unwrap();
    let before = report(&db, "postgres");
    let install = db.apply_000061();
    let after = report(&db, "postgres");
    db.su
        .batch_execute("REVOKE polis_math_worker FROM polis_routing_reader;")
        .unwrap();
    install.unwrap();
    for verdict in [before, after] {
        assert!(
            verdict
                .blockers
                .iter()
                .any(|r| r == "conflicting routing memberships")
        );
    }
    assert_eq!(report(&db, "postgres").status, "CLEAR FOR CHECKS SHOWN");

    // (c) Full installed protocol check: disabling one trigger MUST refuse startup!
    assert_eq!(
        store::detect_routing_schema_mode(&mut db.su).unwrap(),
        RoutingSchemaMode::ComputedHeads
    );
    db.su
        .batch_execute(
            "ALTER TABLE public.math_job_results DISABLE TRIGGER math_job_results_routing_write_fence;",
        )
        .unwrap();
    let err_trig = store::detect_routing_schema_mode(&mut db.su).unwrap_err();
    assert!(
        err_trig
            .to_string()
            .contains("routing_weights_partial_schema"),
        "disabled trigger must be rejected: {err_trig}"
    );
    db.su
        .batch_execute(
            "ALTER TABLE public.math_job_results ENABLE TRIGGER math_job_results_routing_write_fence;",
        )
        .unwrap();
    assert_eq!(
        store::detect_routing_schema_mode(&mut db.su).unwrap(),
        RoutingSchemaMode::ComputedHeads
    );

    // Restoring unreplaced 000051 reader view without dropping heads MUST refuse startup!
    db.su
        .batch_execute(
            "SET ROLE polis_queue_owner; \
             CREATE OR REPLACE VIEW public.math_routing_weights WITH (security_barrier=true) AS \
             SELECT r.env,r.zid,r.chain_key,r.root_job_id,r.job_id,r.order_key,r.code_digest,r.output,r.output_sha256,r.facts,r.created_at, \
                    c.state AS chain_state,c.state_reason AS chain_state_reason \
             FROM public.math_job_results r JOIN public.math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id \
             WHERE c.kind='routing_weights'; \
             RESET ROLE;",
        )
        .unwrap();
    let err_view = store::detect_routing_schema_mode(&mut db.su).unwrap_err();
    assert!(
        err_view
            .to_string()
            .contains("routing_weights_partial_schema"),
        "unreplaced reader view must be rejected: {err_view}"
    );
}

/// Block 4:
///   (a) Reviewer's exact failing case: tick 2, BOTH stamps unchanged, refusal
///       aged 305 s, byte cap raised `64 -> 65,536` -> MUST admit & publish!
///   (b) Same-tick shrink with changed metadata (`modified` changed at tick 2)
///       after 305 s -> MUST admit & publish!
///   (c) Zero captures during backoff (panicking capture session proves 0 reads!).
///   (d) O(1) manifest-only discovery + once-only legacy V1 recapture!
///   (e) Tick reset between discovery and capture MUST NOT carry `continue_chain`
///       from the higher tick (and SQL `routing_admit` also rejects it!).
#[test]
fn test_block4_refusal_retry_limit_raised_same_tick_shrink_o1_discovery_and_reset_race() {
    // --- (a) Limit raised at UNCHANGED tick 2 & UNCHANGED stamps -> 1 admission! ---
    {
        let mut db = Db::new();
        db.seed_math_main(1, 1, Some(1000), 1000);
        let (mut p1, mut w1, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
        p1.admit(&mut w1, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w1).len(), 1);

        db.seed_math_main(1, 2, Some(2000), 2000);
        let (mut p_small, mut w_small, _) = db.program_with(
            &[1],
            &[RuleConfig::StoredWeights1],
            &[("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "64")],
            None,
        );
        p_small.admit(&mut w_small, &mut Pace::none()).unwrap();
        let ref_tick: Option<i64> = db
            .su
            .query_one(
                "SELECT refused_order_key FROM public.math_job_chains WHERE env=$1 AND state='active'",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        assert_eq!(ref_tick, Some(2));

        // Age refusal 305s, keep tick=2 AND modified=2000 AND last_vote_timestamp=2000 UNCHANGED,
        // raise cap 64 -> 65,536 -> MUST admit 1 job and publish tick 2!
        db.su
            .execute(
                "UPDATE public.math_job_chains SET updated_at = clock_timestamp() - interval '305 seconds' WHERE env=$1",
                &[&ENV],
            )
            .unwrap();
        let (mut p_big, mut w_big, _) = db.program_with(
            &[1],
            &[RuleConfig::StoredWeights1],
            &[("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "65536")],
            None,
        );
        p_big.admit(&mut w_big, &mut Pace::none()).unwrap();
        let ran = run_queued(&mut w_big);
        assert_eq!(
            ran.len(),
            1,
            "raising byte cap at unchanged tick 2 & unchanged stamps must admit and publish 1 job"
        );
        let pub_tick: i64 = db
            .su
            .query_one(
                "SELECT order_key FROM public.math_routing_weights WHERE env=$1 AND zid=1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        assert_eq!(pub_tick, 2);
    }

    // --- (b) & (c) Zero captures during backoff + same-tick shrink with changed metadata! ---
    {
        let mut db = Db::new();
        db.seed_math_main(1, 1, Some(1000), 1000);
        let (mut p1, mut w1, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
        p1.admit(&mut w1, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w1).len(), 1);

        // Large doc at tick 2 -> refused under 400-byte cap!
        let mut big_p = serde_json::Map::new();
        for i in 1..=40 {
            big_p.insert(i.to_string(), json!(1.0 + f64::from(i) * 0.1));
        }
        let big_doc = json!({
            "comment-priorities": big_p,
            "tids": (1..=40).collect::<Vec<_>>(),
            "consensus": {"agree": [], "disagree": []},
            "group-votes": {},
            "meta-tids": [],
            "mod-out": [],
            "n": 40
        })
        .to_string();
        let col_type: String = db
            .su
            .query_one(
                "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
                 WHERE attrelid = 'public.math_main'::regclass AND attname = 'data'",
                &[],
            )
            .unwrap()
            .get(0);
        db.su
            .execute(
                &format!(
                    "UPDATE public.math_main SET data = $1::text::{col_type}, math_tick = 2, modified = 2000, last_vote_timestamp = 2000 WHERE zid = 1 AND math_env = $2"
                ),
                &[&big_doc, &LABEL],
            )
            .unwrap();
        let (mut p_cap, mut w_cap, settings_cap) = db.program_with(
            &[1],
            &[RuleConfig::StoredWeights1],
            &[("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "400")],
            None,
        );
        p_cap.admit(&mut w_cap, &mut Pace::none()).unwrap();

        // Change metadata at SAME tick 2 (shrink doc & bump modified) BEFORE 300s backoff expires ->
        // panicking capture session MUST NOT be opened (0 captures during backoff!)!
        db.seed_math_main(1, 2, Some(7000), 2000);
        let due_url = url_for(&db.name, LOGIN);
        let mut panic_pool = ReadPool::new(
            move || Ok(Client::connect(&due_url, NoTls)?),
            || panic!("capture session MUST NOT be opened during over_limit backoff"),
        );
        let mut w_db = db.worker_client();
        let acted = admission::pass_with_mode(
            &mut w_db,
            &mut panic_pool,
            &settings_cap,
            &mut Pace::none(),
            &mut admission::Repairs::default(),
            RoutingSchemaMode::ComputedHeads,
            &HeadRuntime::default(),
        )
        .unwrap();
        assert_eq!(acted.acted.len(), 0, "must skip capture during backoff");

        // Age refusal 305s (SAME tick 2, changed modified=7000, shrunk doc!) -> MUST admit & publish!
        db.su
            .execute(
                "UPDATE public.math_job_chains SET updated_at = clock_timestamp() - interval '305 seconds' WHERE env=$1",
                &[&ENV],
            )
            .unwrap();
        let (mut p_cap2, mut w_cap2, _) = db.program_with(
            &[1],
            &[RuleConfig::StoredWeights1],
            &[("POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES", "400")],
            None,
        );
        p_cap2.admit(&mut w_cap2, &mut Pace::none()).unwrap();
        assert_eq!(
            run_queued(&mut w_cap2).len(),
            1,
            "same-tick shrink with changed metadata after 305s must admit and publish"
        );
    }

    // --- (d) O(1) manifest-only discovery + once-only legacy V1 recapture! ---
    {
        let mut db = Db::new();
        db.seed_math_main(1, 1, Some(1000), 1000);
        let (mut prog, mut w, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);

        let row = db
            .su
            .query_one(
                "SELECT job_id, input_digest FROM public.math_job_results WHERE env=$1",
                &[&ENV],
            )
            .unwrap();
        let job_id: Uuid = row.get(0);
        let old_in_dig: String = row.get(1);
        let frame_body: Vec<u8> = db
            .su
            .query_one(
                "SELECT body FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
                &[&ENV, &old_in_dig],
            )
            .unwrap()
            .get(0);
        let mut frame_json: serde_json::Value = serde_json::from_slice(&frame_body).unwrap();
        let old_man_sha = frame_json["manifest_sha256"].as_str().unwrap().to_owned();
        let man_body: Vec<u8> = db
            .su
            .query_one(
                "SELECT body FROM public.math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
                &[&ENV, &old_man_sha],
            )
            .unwrap()
            .get(0);
        let mut v1_man: serde_json::Value = serde_json::from_slice(&man_body).unwrap();
        v1_man["schema"] = json!("polis-math.routing-admission/1");
        let v1_man_bytes = serde_json::to_vec(&v1_man).unwrap();
        let v1_man_sha = polis_queue_adapter::math::sha256_hex(&v1_man_bytes);
        frame_json["manifest_sha256"] = json!(v1_man_sha);
        let v1_frame_bytes = serde_json::to_vec(&frame_json).unwrap();
        let v1_frame_sha = polis_queue_adapter::math::sha256_hex(&v1_frame_bytes);
        db.su
            .batch_execute("SET session_replication_role = replica;")
            .unwrap();
        db.su
            .execute(
                "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES($1, 1, $2, $3) ON CONFLICT DO NOTHING",
                &[&ENV, &v1_man_sha, &v1_man_bytes],
            )
            .unwrap();
        db.su
            .execute(
                "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES($1, 1, $2, $3) ON CONFLICT DO NOTHING",
                &[&ENV, &v1_frame_sha, &v1_frame_bytes],
            )
            .unwrap();
        db.su
            .execute(
                "UPDATE public.math_job_results SET input_digest = $1 WHERE env=$2 AND job_id=$3",
                &[&v1_frame_sha, &ENV, &job_id],
            )
            .unwrap();
        db.su
            .batch_execute("SET session_replication_role = origin;")
            .unwrap();

        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(
            run_queued(&mut w).len(),
            1,
            "legacy V1 succeeded tail must trigger one V2 recapture"
        );
        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(
            run_queued(&mut w).len(),
            0,
            "after V2 recapture, unchanged tick 1 must stay idle"
        );
    }

    // --- (e) SQL defense-in-depth + post-capture tick reset race! ---
    {
        let mut db = Db::new();
        db.seed_math_main(1, 5, Some(5000), 5000);
        let (mut prog, mut w, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);

        db.seed_math_main(1, 1, Some(6000), 6000);
        let r = db
            .su
            .query_one(
                "SELECT r.root_job_id, r.job_id, r.output_sha256, h.revision, h.chain_key \
                 FROM public.math_job_results r \
                 JOIN public.math_routing_heads h ON h.env=r.env AND h.published_job_id=r.job_id \
                 WHERE r.env=$1 AND r.zid=1",
                &[&ENV],
            )
            .unwrap();
        let root_id: Uuid = r.get(0);
        let tail_id: Uuid = r.get(1);
        let tail_sha: String = r.get(2);
        let rev: i64 = r.get(3);
        let ck: String = r.get(4);
        let dummy = b"{}";
        let dummy_sha = polis_queue_adapter::math::sha256_hex(dummy);
        db.su
            .execute(
                "INSERT INTO public.math_job_inputs(env, zid, digest, body) VALUES($1, 1, $2, $3) ON CONFLICT DO NOTHING",
                &[&ENV, &dummy_sha, &dummy.as_slice()],
            )
            .unwrap();
        let mut w_db = db.worker_client();
        let bad_cont: serde_json::Value = w_db
            .query_one(
                "SELECT public.routing_admit(\
                   $1, 1, $2, $3, $4, $5, $6, $7, 'active', $8, 'succeeded', $9, \
                   1::bigint, 6000::bigint, 6000::bigint, 'continue_chain', NULL, NULL, NULL, NULL, NULL, \
                   gen_random_uuid(), gen_random_uuid(), 'tick:1;capture:' || $10, \
                   1::smallint, 1, $10, $10, '{}'::jsonb)",
                &[
                    &ENV,
                    &ck,
                    &LABEL,
                    &rev,
                    &RELEASE_RANK,
                    &CODE_DIGEST,
                    &root_id,
                    &tail_id,
                    &tail_sha,
                    &dummy_sha,
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(bad_cont["outcome"], "invalid_transition");
        assert_eq!(bad_cont["reason"], "continue_requires_higher_tick");

        prog.admit(&mut w, &mut Pace::none()).unwrap();
        assert_eq!(run_queued(&mut w).len(), 1);
        let new_root: Uuid = db
            .su
            .query_one(
                "SELECT root_job_id FROM public.math_routing_weights WHERE env=$1 AND zid=1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        assert_ne!(new_root, root_id, "tick reset must start a new root");
    }
}

/// Block 5:
///   (a) Dedicated routing environment enforced on BOTH startup paths (routing
///       worker AND ordinary math worker, including across restarts!).
///   (b) A prefix of 100 older `queued` jobs with remaining attempt budget MUST
///       NEVER hide a 101st expired `running` lease; another kind stays untouched!
#[test]
fn test_block5_dedicated_env_both_workers_and_100_queued_prefix_expiry() {
    let mut db = Db::new();
    db.seed_math_main(1, 1, Some(1000), 1000);

    // (a1) Ordinary math worker MUST refuse startup in an env with routing_weights state!
    let (mut prog, mut w, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    assert_eq!(run_queued(&mut w).len(), 1);

    let m_math: HashMap<String, String> = [
        ("POLIS_JOBS_ENABLED", "1".to_owned()),
        ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("QUEUE_ENV", ENV.to_owned()),
        ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
        ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
        ("POLIS_JOBS_MATH_KINDS", "math_pca".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let math_cfg =
        match polis_queue_adapter::jobs::config::load(|k| m_math.get(k).cloned()).unwrap() {
            polis_queue_adapter::jobs::config::Load::Ready(c) => *c,
            polis_queue_adapter::jobs::config::Load::Disabled => panic!("math worker disabled"),
        };
    match math::start(&math_cfg, Steps::built()) {
        Err(math::StartError::Config(msg)) => assert!(
            msg.contains("math_worker_routing_env_conflict"),
            "unexpected math worker error: {msg}"
        ),
        Ok(_) => panic!("ordinary math worker must refuse routing env"),
        Err(e) => panic!("unexpected error: {e:?}"),
    }

    // (a2) Routing worker MUST refuse startup in an env holding non-routing math_pca chains!
    let mixed_env = "routing-mixed-pca";
    let pca_key = ChainKey::parse(&"e".repeat(64)).unwrap();
    store::admit(
        &mut db.worker_client(),
        mixed_env,
        &store::AdmitRequest {
            zid: 1,
            kind: MathKind::Pca,
            chain_key: &pca_key,
            source_id: "tick:1;capture:x",
            order_key: 1,
            code_digest: CODE_DIGEST,
            priority: 1,
            max_attempts: 3,
            manifest: b"pca",
            expected_previous: None,
            inputs: &[],
            refused: None,
        },
    )
    .unwrap();
    let m_mix = db.environment(
        &[1],
        &[RuleConfig::StoredWeights1],
        &[("QUEUE_ENV", mixed_env)],
    );
    let (mixed_cfg, _) = match program::load(|k| m_mix.get(k).cloned()).unwrap() {
        Load::Ready(cfg, s) => (cfg, s),
        Load::Disabled => panic!("disabled"),
    };
    match math::start(&mixed_cfg, prog.steps()) {
        Err(math::StartError::Config(msg)) => assert!(
            msg.contains("routing_weights_shared_env"),
            "unexpected routing worker error: {msg}"
        ),
        Ok(_) => panic!("routing worker must refuse shared env with PCA chains"),
        Err(e) => panic!("unexpected error: {e:?}"),
    }

    // (b) 100 older `queued` routing_weights jobs with remaining budget + 1 newer
    //     EXPIRED `running` routing_weights lease (row 101!) + 1 expired PCA lease
    //     in `mixed_env`: `reap_routing_weights_jobs(ENV, 100)` MUST reap row 101!
    let dummy_frame = json!({"schema": "polis-math.admission/1"});
    let dummy_sha = polis_queue_adapter::math::sha256_hex(b"{}");
    db.su
        .batch_execute("SET session_replication_role = replica;")
        .unwrap();
    for i in 0..100i32 {
        let jid = Uuid::new_v4();
        let rid = Uuid::new_v4();
        let ck = format!("{:064x}", i + 10);
        let req_key = format!("math:{ck}:tick:1");
        let prod = format!("math:{jid}");
        db.su
            .execute(
                "SELECT public.pd_enqueue($1, 1, $2, 'math', $3, $4, $5, $6, \
                   'math-input:' || $4, $4, $4, $7, 1::smallint, 3, 'math_compute', NULL, $2, $8)",
                &[
                    &ENV,
                    &prod,
                    &req_key,
                    &dummy_sha,
                    &rid,
                    &jid,
                    &CODE_DIGEST,
                    &dummy_frame,
                ],
            )
            .unwrap();
        db.su
            .execute(
                "INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) \
                 VALUES($1, $2, 1, 'routing_weights', $3, 'active')",
                &[&ENV, &jid, &ck],
            )
            .unwrap();
        db.su
            .execute(
                "INSERT INTO public.math_job_admissions(env, job_id, zid, root_job_id, source_id, previous_job_id) \
                 VALUES($1, $2, 1, $2, 'tick:1;capture:' || $3, NULL)",
                &[&ENV, &jid, &dummy_sha],
            )
            .unwrap();
        db.su
            .execute(
                "UPDATE public.polis_queue_jobs SET updated_at = clock_timestamp() - interval '2 hours' WHERE env=$1 AND job_id=$2",
                &[&ENV, &jid],
            )
            .unwrap();
    }
    let exp_jid = Uuid::new_v4();
    let exp_rid = Uuid::new_v4();
    let exp_ck = format!("{:064x}", 999);
    let exp_prod = format!("math:{exp_jid}");
    let exp_rk = format!("math:{exp_ck}:tick:1");
    db.su
        .execute(
            "SELECT public.pd_enqueue($1, 1, $2, 'math', $3, $4, $5, $6, \
               'math-input:' || $4, $4, $4, $7, 1::smallint, 1, 'math_compute', NULL, $2, $8)",
            &[
                &ENV,
                &exp_prod,
                &exp_rk,
                &dummy_sha,
                &exp_rid,
                &exp_jid,
                &CODE_DIGEST,
                &dummy_frame,
            ],
        )
        .unwrap();
    db.su
        .execute(
            "INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) \
             VALUES($1, $2, 1, 'routing_weights', $3, 'active')",
            &[&ENV, &exp_jid, &exp_ck],
        )
        .unwrap();
    db.su
        .execute(
            "INSERT INTO public.math_job_admissions(env, job_id, zid, root_job_id, source_id, previous_job_id) \
             VALUES($1, $2, 1, $2, 'tick:1;capture:' || $3, NULL)",
            &[&ENV, &exp_jid, &dummy_sha],
        )
        .unwrap();
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs \
             SET state='running', owner_id=gen_random_uuid(), attempt_id=gen_random_uuid(), \
                 lease_epoch=1, attempt_count=1, locked_until=clock_timestamp() - interval '60 seconds', \
                 updated_at=clock_timestamp() \
             WHERE env=$1 AND job_id=$2",
            &[&ENV, &exp_jid],
        )
        .unwrap();
    db.su
        .execute(
            "UPDATE public.polis_queue_jobs \
             SET state='running', owner_id=gen_random_uuid(), attempt_id=gen_random_uuid(), \
                 lease_epoch=1, attempt_count=1, locked_until=clock_timestamp() - interval '60 seconds' \
             WHERE env=$1",
            &[&mixed_env],
        )
        .unwrap();
    db.su
        .batch_execute("SET session_replication_role = origin;")
        .unwrap();

    let reaped = store::reap_routing_weights_jobs(&mut db.worker_client(), ENV, 100).unwrap();
    assert_eq!(
        reaped, 1,
        "must reap expired running job behind 100 queued jobs"
    );
    let exp_state: String = db
        .su
        .query_one(
            "SELECT state FROM public.polis_queue_jobs WHERE env=$1 AND job_id=$2",
            &[&ENV, &exp_jid],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        exp_state, "dead",
        "101st expired lease must be reaped to dead"
    );
    let queued_left: i64 = db
        .su
        .query_one(
            "SELECT count(*) FROM public.polis_queue_jobs WHERE env=$1 AND state='queued'",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        queued_left, 100,
        "all 100 healthy queued jobs must remain queued"
    );
    let pca_state: String = db
        .su
        .query_one(
            "SELECT state FROM public.polis_queue_jobs WHERE env=$1",
            &[&mixed_env],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        pca_state, "running",
        "other env/kind expired lease must stay untouched"
    );
}

#[test]
fn test_block1_reverse_around_effective_rearm() {
    let mut db = Db::new();
    let rule = RuleConfig::StoredWeights1;
    db.seed_math_main(1, 1, Some(1000), 1000);
    let (mut program, mut worker, settings) = db.program_with(
        &[1],
        &[rule],
        &[],
        Some(Box::new(AlwaysFailStep {
            code: "routing_plan_refused",
            permanent: true,
        })),
    );
    program.admit(&mut worker, &mut Pace::none()).unwrap();
    let lease = worker.claim().unwrap().unwrap();
    assert!(matches!(
        worker.run_claimed(&lease).unwrap(),
        Outcome::Failed { .. }
    ));
    drop((program, worker));
    let key = settings.chain_key(1, &rule);
    let mut tx = db.su.transaction().unwrap();
    let revision: i64 = tx.query_one("SELECT revision FROM math_routing_heads WHERE env=$1 AND zid=1 AND chain_key=$2 FOR UPDATE",
        &[&ENV,&key.as_str()]).unwrap().get(0);
    assert_eq!(tx.execute("UPDATE math_job_chains SET state='superseded',state_reason='operator_rearmed' WHERE env=$1 AND root_job_id=$2 AND state='stopped'",
        &[&ENV,&lease.job_id]).unwrap(),1);
    assert_eq!(tx.execute("UPDATE math_routing_heads SET revision=revision+1 WHERE env=$1 AND zid=1 AND chain_key=$2 AND revision=$3",
        &[&ENV,&key.as_str(),&revision]).unwrap(),1);
    tx.commit().unwrap();
    let err = db.su.batch_execute(&down_sql()).unwrap_err();
    assert!(
        err.as_db_error()
            .unwrap()
            .message()
            .contains("unconsumed operator rearm")
    );
    db.su.batch_execute("ROLLBACK").unwrap();
    let (mut program, mut worker, _) = db.program_with(&[1], &[rule], &[], None);
    program.admit(&mut worker, &mut Pace::none()).unwrap();
    assert_eq!(run_queued(&mut worker).len(), 1);
    drop((program, worker));
    let served = db.read_served(1, &key).unwrap();
    assert_eq!(served.0, 1);
    db.su.batch_execute(&down_sql()).unwrap();
    assert_eq!(db.read_served(1, &key).unwrap(), served);
    db.apply_000061().unwrap();
    assert_eq!(db.read_served(1, &key).unwrap(), served);
}

#[test]
fn test_block3_preserve_reader_acl_and_report_drift() {
    fn acl(db: &mut Db) -> String {
        db.su
            .query_one(
                "SELECT jsonb_build_array(relowner,relacl,
            (SELECT jsonb_agg(attacl ORDER BY attnum) FROM pg_attribute WHERE attrelid=c.oid))::text
            FROM pg_class c WHERE oid='math_routing_weights'::regclass",
                &[],
            )
            .unwrap()
            .get(0)
    }
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();
    db.su
        .batch_execute(&format!(
            "GRANT SELECT ON math_routing_weights TO polis_routing_reader WITH GRANT OPTION;
        GRANT SELECT(env) ON math_routing_weights TO {READER_LOGIN}"
        ))
        .unwrap();
    let before = acl(&mut db);
    db.apply_000061().unwrap();
    assert_eq!(acl(&mut db), before);
    db.reader_client()
        .query("SELECT * FROM public.math_routing_weights", &[])
        .unwrap();
    assert!(
        db.worker_client()
            .query("SELECT env FROM public.math_routing_weights", &[])
            .is_err()
    );
    db.su
        .batch_execute(&format!(
            "GRANT SELECT(zid) ON math_routing_weights TO {READER_LOGIN}"
        ))
        .unwrap();
    let after = acl(&mut db);
    assert_ne!(before, after);
    db.su.batch_execute(&down_sql()).unwrap();
    assert_eq!(acl(&mut db), after);
    for (grant, undo) in [
        (
            "GRANT polis_math_worker,polis_queue_executor TO @reader",
            "REVOKE polis_math_worker,polis_queue_executor FROM @reader",
        ),
        (
            "ALTER VIEW math_routing_weights SET (security_barrier=false)",
            "ALTER VIEW math_routing_weights SET (security_barrier=true)",
        ),
        (
            "GRANT polis_queue_owner TO @reader WITH INHERIT FALSE, SET TRUE",
            "REVOKE polis_queue_owner FROM @reader",
        ),
        (
            "GRANT polis_queue_executor TO @reader",
            "REVOKE polis_queue_executor FROM @reader",
        ),
        (
            "GRANT polis_queue_owner TO @worker",
            "REVOKE polis_queue_owner FROM @worker",
        ),
        (
            "GRANT SELECT(env) ON math_routing_weights TO @worker",
            "REVOKE SELECT(env) ON math_routing_weights FROM @worker",
        ),
        (
            "GRANT SELECT ON math_main TO @reader",
            "REVOKE SELECT ON math_main FROM @reader",
        ),
        (
            "GRANT SELECT ON polis_queue_jobs TO @worker",
            "REVOKE SELECT ON polis_queue_jobs FROM @worker",
        ),
        (
            "REVOKE SELECT ON math_routing_weights FROM polis_routing_reader",
            "GRANT SELECT ON math_routing_weights TO polis_routing_reader WITH GRANT OPTION",
        ),
    ] {
        let sql = |s: &str| s.replace("@reader", READER_LOGIN).replace("@worker", LOGIN);
        db.su.batch_execute(&sql(grant)).unwrap();
        let snapshot = acl(&mut db);
        let verdict = report(&db, "postgres");
        let installed = db.apply_000061();
        let result = acl(&mut db);
        db.su.batch_execute(&sql(undo)).unwrap();
        assert_eq!(verdict.status, "BLOCKED", "{grant}");
        if grant.starts_with("ALTER VIEW") || grant.starts_with("REVOKE SELECT") {
            assert!(installed.is_err(), "accepted {grant}");
            no_install(&mut db);
        } else {
            installed.unwrap();
            db.su.batch_execute(&down_sql()).unwrap();
        }
        assert_eq!(result, snapshot);
    }
    db.apply_000061().unwrap();
}

#[test]
#[ignore = "requires POLIS_MATH_JOBS_BIN pointing to polis-jobs"]
fn test_disjoint_process_startup() {
    use std::io::{BufRead, BufReader};
    fn launch(bin: &str, env: &HashMap<String, String>, rejected: Option<&str>) -> KillOnDrop {
        let mut child = KillOnDrop(Some(
            std::process::Command::new(bin)
                .env_clear()
                .envs(env)
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap(),
        ));
        let stderr = child.0.as_mut().unwrap().stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let mut log = String::new();
        loop {
            if let Some(status) = child.0.as_mut().unwrap().try_wait().unwrap() {
                for line in rx {
                    log.push_str(&line);
                }
                assert_eq!(status.code(), Some(2), "{log}");
                assert!(rejected.is_some_and(|reason| log.contains(reason)), "{log}");
                return child;
            }
            if let Ok(line) = rx.recv_timeout(Duration::from_millis(50)) {
                log.push_str(&line);
                if line.contains("started owner=") {
                    assert!(rejected.is_none(), "unexpected startup: {log}");
                    return child;
                }
            }
            assert!(std::time::Instant::now() < until, "{log}");
        }
    }
    let mut db = Db::new();
    let mut m_math: HashMap<String, String> = [
        ("POLIS_JOBS_ENABLED", "1".to_owned()),
        ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("QUEUE_ENV", ENV.to_owned()),
        ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
        ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
        ("POLIS_JOBS_MATH_KINDS", "math_pca".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();

    let math = std::env::var("POLIS_MATH_JOBS_BIN").unwrap();
    let mut routing = db.environment(&[1], &[RuleConfig::StoredWeights1], &[]);
    m_math.insert("POLIS_JOBS_MATH_ENV".into(), LABEL.into());
    m_math.insert("POLIS_JOBS_MATH_CONVERSATIONS".into(), "1".into());
    m_math.insert("POLIS_JOBS_POLL_SECONDS".into(), "1".into());
    for (valid, other, name, reason) in [
        (
            math.as_str(),
            BIN,
            "math-empty",
            "routing_weights_shared_env",
        ),
        (BIN, math.as_str(), ENV, "math_worker_routing_env_conflict"),
    ] {
        m_math.insert("QUEUE_ENV".into(), name.into());
        routing.insert("QUEUE_ENV".into(), name.into());
        let (good, bad) = if valid == BIN {
            (&routing, &m_math)
        } else {
            (&m_math, &routing)
        };
        for _ in 0..2 {
            let _first = launch(valid, good, None);
            launch(other, bad, Some(reason));
        }
        assert_eq!(
            db.su
                .query_one(
                    "SELECT count(*) FROM math_job_chains WHERE env=$1",
                    &[&name]
                )
                .unwrap()
                .get::<_, i64>(0),
            0
        );
    }

    // An ordinary class sweep on its own queue cannot kill a routing lease.
    m_math.insert("QUEUE_ENV".into(), "math-empty".into());
    let cfg = match polis_queue_adapter::jobs::config::load(|k| m_math.get(k).cloned()).unwrap() {
        polis_queue_adapter::jobs::config::Load::Ready(c) => *c,
        _ => panic!("disabled"),
    };
    let mut ordinary = math::start(&cfg, Steps::built()).unwrap();
    db.seed_math_main(1, 1, Some(1000), 1000);
    let (mut prog, mut worker, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
    prog.admit(&mut worker, &mut Pace::none()).unwrap();
    let id = worker.claim().unwrap().unwrap().job_id;
    assert_eq!(db.su.execute("UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 minute' WHERE env=$1 AND job_id=$2",&[&ENV,&id]).unwrap(),1);
    assert_eq!(ordinary.reap().unwrap(), 0);
    assert_eq!(
        db.su
            .query_one(
                "SELECT state FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
                &[&ENV, &id]
            )
            .unwrap()
            .get::<_, String>(0),
        "running"
    );
    assert_eq!(worker.reap().unwrap(), 1);
}

#[test]
fn test_rank_expiry() {
    let mut db = Db::new();
    db.seed_math_main(1, 1, Some(1000), 1000);
    let (mut prog, mut w, _) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
    prog.admit(&mut w, &mut Pace::none()).unwrap();
    let lease = w.claim().unwrap().unwrap();
    let higher = (RELEASE_RANK + 1).to_string();
    let (_, mut newer, _) = db.program_with(
        &[1],
        &[RuleConfig::StoredWeights1],
        &[(ENV_BUILD_RANK, &higher)],
        None,
    );
    assert_eq!(newer.reap().unwrap(), 0);
    db.su.execute("UPDATE public.polis_queue_jobs SET locked_until=clock_timestamp()-interval '60 seconds' WHERE job_id=$1",&[&lease.job_id]).unwrap();
    assert_eq!(newer.reap().unwrap(), 1);
    let state: String = db
        .su
        .query_one(
            "SELECT state FROM math_job_chains WHERE root_job_id=$1",
            &[&lease.job_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(state, "stopped");
}

#[test]
fn test_reset_during_capture() {
    let mut db = Db::new();
    db.seed_math_main(1, 5, Some(5000), 5000);
    let (mut prog, mut worker, settings) =
        db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
    prog.admit(&mut worker, &mut Pace::none()).unwrap();
    assert_eq!(run_queued(&mut worker).len(), 1);
    db.seed_math_main(1, 6, Some(6000), 6000);
    let d = url_for(&db.name, LOGIN);
    let r = d.clone();
    let s = url_for(&db.name, "postgres");
    let mut pool = ReadPool::new(
        move || Ok(Client::connect(&d, NoTls)?),
        move || {
            Client::connect(&s, NoTls)?.batch_execute(
                "UPDATE math_main SET math_tick=1,modified=7000,last_vote_timestamp=7000",
            )?;
            Ok(Client::connect(&r, NoTls)?)
        },
    );
    admission::pass_paced(
        &mut db.worker_client(),
        &mut pool,
        &settings,
        &mut Pace::none(),
    )
    .unwrap();
    assert_eq!(run_queued(&mut worker).len(), 1);
    let roots: i64 = db
        .su
        .query_one(
            "SELECT count(distinct root_job_id) FROM math_job_results",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(roots, 2);
    assert_eq!(
        db.read_served(1, &settings.chain_key(1, &RuleConfig::StoredWeights1))
            .unwrap()
            .0,
        1
    );
}

#[test]
fn test_shared_queue_history_prevents_silent_scope_change() {
    let mut db = Db::new();
    let m = db.environment(&[1], &[RuleConfig::StoredWeights1], &[]);
    let cfg = match program::load(|k| m.get(k).cloned()).unwrap() {
        Load::Ready(c, _) => c,
        _ => panic!("disabled"),
    };
    let (program, _, settings) = db.program_with(&[1], &[RuleConfig::StoredWeights1], &[], None);
    let key = settings.chain_key(1, &RuleConfig::StoredWeights1);
    db.su
        .execute(
            "INSERT INTO math_routing_heads(env,zid,chain_key)
        VALUES('math-old',1,$1)",
            &[&key.as_str()],
        )
        .unwrap();
    assert!(
        matches!(math::start(&cfg,program.steps()),Err(math::StartError::Config(e)) if e.contains("routing_weights_legacy_scope"))
    );
}

/// Non-fixture / production-like role topology test: proves 000061 installs
/// cleanly alongside realistic outside roles it does not own (managed-platform
/// rds_superuser + non-superuser master, read-only capture login holding
/// polis_math_worker alone without polis_queue_executor, application role with
/// polis_queue_executor & SELECT on math_routing_weights, analytics role with
/// pg_read_all_data, reporting role with SELECT on math_routing_weights, and
/// report page reader logins). Only the report flags conflicting memberships.
#[test]
fn test_block3_non_fixture_production_like_roles_install_cleanly() {
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();
    let tag = &Uuid::new_v4().simple().to_string()[..8];
    let rds_master = format!("administrator_{tag}");
    let maintenance = format!("maintenance_{tag}");
    let old_writer = format!("old_writer_{tag}");
    let unused = format!("unused_{tag}");
    let capture_ro = format!("capture_ro_{tag}");
    let app_role = format!("app_srv_{tag}");
    let analytics_ro = format!("analytics_ro_{tag}");
    let reporting_ro = format!("reporting_ro_{tag}");
    let page_ro = format!("page_ro_{tag}");
    let bad_rds_reader = format!("bad_rds_reader_{tag}");

    db.su
        .batch_execute(&format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'rds_superuser') THEN
                 CREATE ROLE rds_superuser NOLOGIN CREATEROLE CREATEDB;
                 GRANT pg_read_all_data, pg_write_all_data TO rds_superuser;
               END IF;
             END $$;
             CREATE ROLE {rds_master} LOGIN IN ROLE rds_superuser;
             GRANT polis_math_worker, polis_routing_reader TO {rds_master} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE;
             CREATE ROLE {maintenance} LOGIN IN ROLE pg_maintain;
             CREATE ROLE {old_writer} LOGIN IN ROLE pg_maintain, pg_write_all_data;
             CREATE ROLE {unused} NOLOGIN IN ROLE polis_routing_reader, polis_math_worker;
             CREATE ROLE {capture_ro} LOGIN IN ROLE polis_math_worker;
             CREATE ROLE {app_role} LOGIN IN ROLE polis_queue_executor;
             GRANT SELECT ON public.math_routing_weights TO {app_role};
             CREATE ROLE {analytics_ro} LOGIN IN ROLE pg_read_all_data;
             CREATE ROLE {reporting_ro} LOGIN;
             GRANT UPDATE(env) ON public.math_routing_weights TO {reporting_ro};
             GRANT SELECT ON public.math_routing_weights TO {reporting_ro};
             CREATE ROLE {page_ro} LOGIN IN ROLE polis_topic_report_page_reader, polis_blocs_page_reader;"
        ))
        .unwrap();

    let verdict = report(&db, "postgres");
    assert!(
        verdict.blockers.is_empty() && verdict.other_writers >= 3,
        "{verdict:?}"
    );
    db.apply_000061().unwrap();

    // 2. Verify effective rights:
    //    - capture_ro (polis_math_worker alone, no polis_queue_executor) can SELECT heads, NOT weights/source.
    //    - reporting_ro & app_role kept their pre-existing SELECT on math_routing_weights, cannot write heads or call routing_*.
    //    - page_ro cannot SELECT heads/source/weights or call routing_*.
    let mut c_cap = Client::connect(&url_for(&db.name, &capture_ro), NoTls).unwrap();
    c_cap
        .query("SELECT count(*) FROM public.math_routing_heads", &[])
        .unwrap();
    assert!(
        c_cap
            .query("SELECT * FROM public.math_routing_weights", &[])
            .is_err()
    );
    assert!(
        c_cap
            .query("SELECT * FROM public.math_routing_source", &[])
            .is_err()
    );
    drop(c_cap);

    let mut c_rep = Client::connect(&url_for(&db.name, &reporting_ro), NoTls).unwrap();
    c_rep
        .query("SELECT count(*) FROM public.math_routing_weights", &[])
        .unwrap();
    assert!(
        c_rep
            .query("SELECT * FROM public.math_routing_heads", &[])
            .is_err()
    );
    drop(c_rep);

    let mut c_app = Client::connect(&url_for(&db.name, &app_role), NoTls).unwrap();
    c_app
        .query("SELECT count(*) FROM public.math_routing_weights", &[])
        .unwrap();
    assert!(
        c_app
            .query("SELECT * FROM public.math_routing_heads", &[])
            .is_err()
    );
    drop(c_app);

    let mut c_page = Client::connect(&url_for(&db.name, &page_ro), NoTls).unwrap();
    assert!(
        c_page
            .query("SELECT * FROM public.math_routing_heads", &[])
            .is_err()
    );
    assert!(
        c_page
            .query("SELECT * FROM public.math_routing_weights", &[])
            .is_err()
    );
    drop(c_page);

    // Active memberships on the administrator and a platform role on a
    // reader both block serving. Neither prevents the migration.
    db.su.batch_execute(&down_sql()).unwrap();
    for options in [
        "INHERIT TRUE, SET FALSE",
        "INHERIT FALSE, SET TRUE",
        "INHERIT TRUE, SET TRUE",
    ] {
        db.su.batch_execute(&format!(
            "GRANT polis_math_worker, polis_routing_reader TO {rds_master} WITH ADMIN TRUE, {options}"
        )).unwrap();
        let verdict = report(&db, "postgres");
        let install = db.apply_000061();
        db.su.batch_execute(&format!(
            "GRANT polis_math_worker, polis_routing_reader TO {rds_master} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE"
        )).unwrap();
        assert_eq!(verdict.status, "BLOCKED", "{options}");
        install.unwrap();
        db.su.batch_execute(&down_sql()).unwrap();
    }
    db.su
        .batch_execute(&format!(
            "CREATE ROLE {bad_rds_reader} LOGIN IN ROLE rds_superuser, polis_routing_reader;"
        ))
        .unwrap();
    assert_eq!(report(&db, "postgres").status, "BLOCKED");
    db.apply_000061().unwrap();

    // Cleanup cluster-wide roles created by this test so later tests see a clean cluster.
    db.su
        .batch_execute(&format!(
            "REVOKE ALL ON public.math_routing_weights FROM {app_role}, {reporting_ro};
             DROP ROLE IF EXISTS {maintenance}, {old_writer}, {unused}, {bad_rds_reader}, {page_ro}, {reporting_ro}, {analytics_ro}, {app_role}, {capture_ro}, {rds_master};"
        ))
        .unwrap();
    assert_eq!(report(&db, "postgres").status, "CLEAR FOR CHECKS SHOWN");
}

const PRIVILEGE_REPORT: &str =
    include_str!("../../../server/postgres/migrations/report/routing-privileges.sql");

#[derive(Debug, PartialEq)]
struct PrivilegeReport {
    status: String,
    blockers: Vec<String>,
    other_writers: i64,
    objects_present: bool,
}

fn report(db: &Db, installer: &str) -> PrivilegeReport {
    // Run as the restricted reader even when reporting on another login.
    let mut observer = db.reader_client();
    let id: u32 = observer
        .query_one(
            "SELECT coalesce((SELECT oid FROM pg_roles WHERE rolname = $1), 0::oid)",
            &[&installer],
        )
        .unwrap()
        .get(0);
    let row = observer.query_one(PRIVILEGE_REPORT, &[&id]).unwrap();
    assert!(
        row.get::<_, String>("installation")
            .contains("Cannot certify installation")
    );
    PrivilegeReport {
        status: row.get("catalog_status"),
        blockers: row.get("blockers"),
        other_writers: row.get("other_writers_or_maintainers"),
        objects_present: row.get("routing_objects_present"),
    }
}

fn no_install(db: &mut Db) {
    let clean: bool = db
        .su
        .query_one(
            "SELECT to_regclass('public.math_routing_heads') IS NULL
           AND to_regclass('public.math_routing_source') IS NULL
           AND NOT EXISTS (SELECT FROM migrations WHERE name LIKE '000061%')",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(clean);
}

#[test]
fn routing_report_separates_access_findings_from_install_requirements() {
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();
    for invalid in ["absent_installer", "polis_queue_owner"] {
        assert_eq!(report(&db, invalid).blockers, ["installer login missing"]);
    }
    let tag = Uuid::new_v4().simple().to_string();
    let sql = |s: &str| {
        s.replace("@reader", READER_LOGIN)
            .replace("@worker", LOGIN)
            .replace("@tag", &tag)
            .replace("@db", &db.name)
    };
    let cases = [
        ("CREATE ROLE elevated_@tag LOGIN SUPERUSER IN ROLE polis_routing_reader",
         "DROP ROLE elevated_@tag"),
        ("CREATE ROLE rds_mix_@tag LOGIN IN ROLE polis_routing_reader,polis_math_worker,polis_queue_executor",
         "DROP ROLE rds_mix_@tag"),
        ("GRANT polis_math_worker TO @reader WITH ADMIN TRUE, INHERIT TRUE, SET FALSE",
         "REVOKE polis_math_worker FROM @reader"),
        ("GRANT polis_math_worker TO @reader WITH ADMIN TRUE, INHERIT FALSE, SET TRUE",
         "REVOKE polis_math_worker FROM @reader"),
        ("CREATE ROLE hop_@tag; GRANT polis_math_worker,polis_queue_executor TO hop_@tag WITH INHERIT TRUE, SET FALSE;
          GRANT hop_@tag TO @reader WITH INHERIT FALSE, SET TRUE", "DROP ROLE hop_@tag"),
        ("CREATE ROLE hop_@tag; GRANT SELECT(zid) ON math_main TO hop_@tag;
          GRANT hop_@tag TO @reader WITH INHERIT FALSE, SET TRUE",
         "REVOKE SELECT(zid) ON math_main FROM hop_@tag; DROP ROLE hop_@tag"),
        ("CREATE ROLE hop_@tag; GRANT UPDATE(stage) ON polis_queue_jobs TO hop_@tag;
          GRANT hop_@tag TO @worker WITH INHERIT FALSE, SET TRUE",
         "REVOKE UPDATE(stage) ON polis_queue_jobs FROM hop_@tag; DROP ROLE hop_@tag"),
        ("CREATE ROLE limited_@tag LOGIN; GRANT polis_routing_reader TO limited_@tag WITH INHERIT FALSE, SET TRUE",
         "DROP ROLE limited_@tag"),
        ("GRANT SELECT(env) ON math_routing_weights TO PUBLIC", "REVOKE SELECT(env) ON math_routing_weights FROM PUBLIC"),
        ("GRANT UPDATE(env) ON math_routing_weights TO @reader", "REVOKE UPDATE(env) ON math_routing_weights FROM @reader"),
        ("ALTER TABLE polis_queue_requests RENAME TO saved_requests", "ALTER TABLE saved_requests RENAME TO polis_queue_requests"),
        ("GRANT SELECT(zid) ON math_main TO @worker WITH GRANT OPTION",
         "REVOKE GRANT OPTION FOR SELECT(zid) ON math_main FROM @worker"),
        ("GRANT pg_read_all_data TO @reader WITH INHERIT FALSE, SET TRUE", "REVOKE pg_read_all_data FROM @reader"),
        ("CREATE ROLE hop_@tag; GRANT polis_math_worker TO hop_@tag WITH INHERIT FALSE, SET TRUE;
          GRANT hop_@tag TO @reader WITH INHERIT FALSE, SET TRUE", "DROP ROLE hop_@tag"),
        ("GRANT polis_queue_owner TO @reader WITH ADMIN TRUE, INHERIT FALSE, SET FALSE",
         "REVOKE polis_queue_owner FROM @reader"),
        ("GRANT polis_math_worker TO @reader WITH ADMIN TRUE, INHERIT FALSE, SET FALSE",
         "REVOKE polis_math_worker FROM @reader"),
        ("CREATE ROLE hop_@tag; GRANT polis_queue_owner TO hop_@tag WITH ADMIN TRUE, INHERIT FALSE, SET FALSE;
          GRANT hop_@tag TO @reader WITH INHERIT TRUE, SET FALSE", "DROP ROLE hop_@tag"),
        ("CREATE ROLE hop_@tag; GRANT polis_queue_owner TO hop_@tag WITH ADMIN TRUE, INHERIT FALSE, SET FALSE;
          GRANT hop_@tag TO @worker WITH INHERIT FALSE, SET TRUE", "DROP ROLE hop_@tag"),
        ("CREATE TABLE restricted_test(i int); ALTER TABLE restricted_test OWNER TO @reader;
          REVOKE ALL ON restricted_test FROM @reader", "DROP TABLE restricted_test"),
    ].map(|(setup,undo)| (sql(setup),sql(undo)));
    for (setup, undo) in cases {
        db.su.batch_execute(&setup).unwrap();
        let before = report(&db, "postgres");
        let install = db.apply_000061();
        let after = report(&db, "postgres");
        db.su.batch_execute(&undo).unwrap();
        install.unwrap();
        assert!(!before.objects_present && after.objects_present, "{setup}");
        for verdict in [before, after] {
            assert_eq!(verdict.status, "BLOCKED", "{setup}: {verdict:?}");
            if setup.contains("ADMIN TRUE, INHERIT FALSE, SET FALSE") {
                assert_eq!(
                    verdict.blockers,
                    ["restricted role administration"],
                    "{setup}"
                );
            }
            if setup.contains("restricted_test") {
                assert_eq!(verdict.blockers, ["reader access outside weights"]);
            }
        }
        assert_eq!(
            report(&db, "postgres").status,
            "CLEAR FOR CHECKS SHOWN",
            "{setup}"
        );
        db.su.batch_execute(&down_sql()).unwrap();
    }

    // Missing required access and incompatible schema still stop the runner.
    let cases = [
        ("REVOKE SELECT ON math_routing_weights FROM polis_routing_reader; GRANT SELECT ON math_routing_weights TO PUBLIC",
         "REVOKE SELECT ON math_routing_weights FROM PUBLIC; GRANT SELECT ON math_routing_weights TO polis_routing_reader"),
        ("REVOKE SELECT ON math_main FROM polis_math_worker", "GRANT SELECT ON math_main TO polis_math_worker"),
        ("REVOKE EXECUTE ON FUNCTION pq_claim(text,smallint,uuid,uuid,integer,text,text[]) FROM polis_queue_executor",
         "GRANT EXECUTE ON FUNCTION pq_claim(text,smallint,uuid,uuid,integer,text,text[]) TO polis_queue_executor"),
        ("ALTER DEFAULT PRIVILEGES FOR ROLE polis_queue_owner REVOKE EXECUTE ON FUNCTIONS FROM polis_queue_owner",
         "ALTER DEFAULT PRIVILEGES FOR ROLE polis_queue_owner GRANT EXECUTE ON FUNCTIONS TO polis_queue_owner"),
        ("CREATE FUNCTION routing_write_fence() RETURNS int LANGUAGE sql AS 'SELECT 1'", "DROP FUNCTION routing_write_fence()"),
        ("ALTER VIEW math_routing_weights RENAME COLUMN facts TO changed", "ALTER VIEW math_routing_weights RENAME COLUMN changed TO facts"),
        ("REVOKE SELECT ON votes FROM polis_math_worker", "GRANT SELECT ON votes TO polis_math_worker"),
        ("REVOKE SELECT(stage) ON polis_queue_jobs FROM polis_math_worker",
         "GRANT SELECT(stage) ON polis_queue_jobs TO polis_math_worker"),
        ("REVOKE CREATE ON SCHEMA public FROM polis_queue_owner", "GRANT CREATE ON SCHEMA public TO polis_queue_owner"),
        ("REVOKE TEMP ON DATABASE @db FROM PUBLIC", "GRANT TEMP ON DATABASE @db TO PUBLIC"),
        ("CREATE TABLE math_routing_source(i int)", "DROP TABLE math_routing_source"),
        ("ALTER FUNCTION pq_claim(text,smallint,uuid,uuid,integer,text,text[]) RENAME TO saved_claim",
         "ALTER FUNCTION saved_claim(text,smallint,uuid,uuid,integer,text,text[]) RENAME TO pq_claim"),
    ].map(|(setup,undo)| (sql(setup),sql(undo)));
    for (setup, undo) in cases {
        db.su.batch_execute(&setup).unwrap();
        let verdict = report(&db, "postgres");
        let install = db.apply_000061();
        db.su.batch_execute(&undo).unwrap();
        assert_eq!(verdict.status, "BLOCKED", "{setup}: {verdict:?}");
        assert!(install.is_err(), "installed with {setup}");
        no_install(&mut db);
    }
    assert_eq!(report(&db, "postgres").blockers, Vec::<String>::new());
    db.apply_000061().unwrap();
}

#[test]
fn routing_report_checks_installed_objects_and_restricted_owners() {
    let mut db = Db::new_exclusive();
    let clean = report(&db, "postgres");
    assert!(
        clean.objects_present && clean.blockers.is_empty(),
        "{clean:?}"
    );
    for (change, undo) in [
        (
            "GRANT SELECT(zid) ON math_routing_heads TO polis_queue_executor",
            "REVOKE SELECT(zid) ON math_routing_heads FROM polis_queue_executor",
        ),
        (
            "REVOKE SELECT ON math_routing_heads FROM polis_math_worker",
            "GRANT SELECT ON math_routing_heads TO polis_math_worker",
        ),
        (
            "GRANT EXECUTE ON FUNCTION routing_write_fence() TO PUBLIC",
            "REVOKE EXECUTE ON FUNCTION routing_write_fence() FROM PUBLIC",
        ),
    ] {
        db.su.batch_execute(change).unwrap();
        let drift = report(&db, "postgres");
        assert_eq!(
            drift.blockers,
            ["routing object ownership or grants changed"],
            "{change}"
        );
        db.su.batch_execute(undo).unwrap();
        assert_eq!(report(&db, "postgres"), clean);
    }
    db.su
        .batch_execute(
            "ALTER TABLE math_job_results DISABLE TRIGGER math_job_results_routing_write_fence",
        )
        .unwrap();
    let partial = report(&db, "postgres");
    assert!(!partial.objects_present && partial.status == "BLOCKED");
    db.su
        .batch_execute(
            "ALTER TABLE math_job_results ENABLE TRIGGER math_job_results_routing_write_fence",
        )
        .unwrap();

    for relation in [
        "math_main",
        "votes",
        "polis_queue_jobs",
        "polis_queue_runs",
        "polis_queue_heads",
        "polis_queue_attempts",
        "polis_queue_requests",
        "math_routing_weights",
    ] {
        let kind = if relation == "math_routing_weights" {
            "VIEW"
        } else {
            "TABLE"
        };
        let owner: String = db
            .su
            .query_one(
                "SELECT relowner::regrole::text FROM pg_class WHERE oid=$1::text::regclass",
                &[&relation],
            )
            .unwrap()
            .get(0);
        db.su
            .batch_execute(&format!(
                "ALTER {kind} {relation} OWNER TO {LOGIN}; REVOKE ALL ON {relation} FROM {LOGIN}"
            ))
            .unwrap();
        let findings = report(&db, "postgres").blockers;
        assert!(
            findings
                .iter()
                .any(|r| r == "restricted relation ownership"),
            "{relation}: {findings:?}"
        );
        db.su
            .batch_execute(&format!("ALTER {kind} {relation} OWNER TO {owner}"))
            .unwrap();
    }
}

#[test]
fn routing_report_does_not_follow_set_after_inherit() {
    let mut db = Db::new_exclusive();
    let tag = Uuid::new_v4().simple();
    for target in ["polis_queue_owner", "polis_math_worker"] {
        db.su
            .batch_execute(&format!(
                "CREATE ROLE hop_{tag}; CREATE ROLE start_{tag};
             GRANT {target} TO hop_{tag} WITH INHERIT FALSE, SET TRUE;
             GRANT hop_{tag} TO {READER_LOGIN}, start_{tag} WITH INHERIT TRUE, SET FALSE;
             GRANT start_{tag} TO {READER_LOGIN} WITH INHERIT FALSE, SET TRUE"
            ))
            .unwrap();
        let verdict = report(&db, "postgres");
        let denied = db
            .reader_client()
            .batch_execute(&format!("SET ROLE {target}"));
        db.su
            .batch_execute(&format!("DROP ROLE start_{tag}, hop_{tag}"))
            .unwrap();
        assert_eq!(verdict.status, "CLEAR FOR CHECKS SHOWN", "{verdict:?}");
        assert_eq!(
            denied.unwrap_err().code(),
            Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
        );
    }
}

#[test]
fn routing_final_grants_are_exact_even_if_ddl_changes_them() {
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();
    // Inject each change after the last callable grant. The transaction
    // marker prevents a GRANT in the event trigger from invoking it again.
    for change in [
        "ALTER VIEW math_routing_source OWNER TO polis_queue_executor",
        "ALTER TABLE math_routing_heads OWNER TO polis_queue_executor",
        "ALTER FUNCTION routing_write_fence() OWNER TO polis_queue_executor",
        "GRANT UPDATE(revision) ON math_routing_heads TO polis_queue_executor",
        "GRANT SELECT(zid) ON math_routing_source TO polis_math_worker",
        "GRANT INSERT ON math_routing_heads TO polis_queue_executor",
        "GRANT SELECT ON math_routing_heads TO PUBLIC",
        "GRANT SELECT ON math_routing_heads TO polis_math_worker WITH GRANT OPTION",
        "GRANT EXECUTE ON FUNCTION routing_write_fence() TO polis_queue_executor",
        "GRANT EXECUTE ON FUNCTION routing_claim(text,smallint,uuid,uuid,integer,integer[],text[],bigint,text) TO polis_math_worker WITH GRANT OPTION",
        "REVOKE SELECT ON math_routing_heads FROM polis_math_worker",
        "REVOKE SELECT ON math_routing_source FROM polis_queue_owner",
        "REVOKE EXECUTE ON FUNCTION routing_claim(text,smallint,uuid,uuid,integer,integer[],text[],bigint,text) FROM polis_math_worker",
    ] {
        db.su.batch_execute(&format!(
            "CREATE FUNCTION change_acl() RETURNS event_trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
             BEGIN
               IF current_setting('test.acl_changed', true) IS DISTINCT FROM 'yes' AND EXISTS (
                 SELECT FROM pg_proc p, aclexplode(p.proacl) a
                 WHERE p.proname='routing_publish' AND a.grantee='polis_math_worker'::regrole
               ) THEN
                 PERFORM set_config('test.acl_changed','yes',true);
                 {change};
               END IF;
             END $$;
             CREATE EVENT TRIGGER change_acl ON ddl_command_end WHEN TAG IN ('GRANT') EXECUTE FUNCTION change_acl()"
        )).unwrap();
        assert_eq!(report(&db, "postgres").status, "REVIEW DDL TRIGGERS");
        let err = db.apply_000061().unwrap_err();
        db.su
            .batch_execute("DROP EVENT TRIGGER change_acl; DROP FUNCTION change_acl()")
            .unwrap();
        assert!(
            err.downcast_ref::<postgres::Error>()
                .and_then(|e| e.as_db_error())
                .is_some_and(|e| e.message().contains("unexpected ownership or grants")),
            "{change}: {err:?}"
        );
        no_install(&mut db);
    }
    db.apply_000061().unwrap();
}

#[test]
fn routing_report_uses_the_installer_even_for_a_read_only_observer() {
    let mut db = Db::new_exclusive();
    db.su.batch_execute(&down_sql()).unwrap();
    let installer = format!("Installer_{}", Uuid::new_v4().simple());
    db.su
        .batch_execute(&format!(
            "CREATE ROLE \"{installer}\" LOGIN;
         GRANT USAGE, CREATE ON SCHEMA public TO \"{installer}\";
         GRANT INSERT ON migrations TO \"{installer}\";
         GRANT polis_queue_owner TO \"{installer}\" WITH INHERIT FALSE, SET TRUE"
        ))
        .unwrap();
    let apply = || {
        let url = format!("{}?sslmode=disable", url_for(&db.name, &installer));
        let release =
            polis_migrate::load(&repository().join("server/postgres/migrations")).unwrap();
        polis_migrate::apply(&mut polis_migrate::connect(&url).unwrap(), &release)
    };
    let blocked = report(&db, &installer);
    assert_eq!(blocked.blockers, ["installer needs source columns"]);
    assert!(apply().is_err());
    db.su.batch_execute(&format!(
        "GRANT SELECT(zid,math_env,math_tick,modified,last_vote_timestamp) ON math_main TO \"{installer}\""
    )).unwrap();
    let clear = report(&db, &installer);
    assert!(clear.blockers.is_empty(), "{clear:?}");
    apply().unwrap();
    let installed = report(&db, &installer);
    assert!(
        installed.objects_present && installed.blockers.is_empty(),
        "{installed:?}"
    );
    db.su.batch_execute(&down_sql()).unwrap();
    db.su
        .batch_execute(&format!(
            "DROP OWNED BY \"{installer}\"; DROP ROLE \"{installer}\""
        ))
        .unwrap();
}

#[test]
fn routing_report_cannot_predict_the_writer_lock() {
    let mut db = Db::new();
    db.su.batch_execute(&down_sql()).unwrap();
    let before = report(&db, "postgres");
    assert!(before.blockers.is_empty());
    db.su
        .batch_execute("BEGIN; LOCK math_job_chains IN ROW EXCLUSIVE MODE")
        .unwrap();
    assert_eq!(report(&db, "postgres"), before);
    let err = db.apply_000061().unwrap_err();
    db.su.batch_execute("ROLLBACK").unwrap();
    assert_eq!(
        err.downcast_ref::<postgres::Error>()
            .and_then(postgres::Error::code),
        Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE)
    );
    no_install(&mut db);
    assert_eq!(report(&db, "postgres"), before);
    db.apply_000061().unwrap();
}
