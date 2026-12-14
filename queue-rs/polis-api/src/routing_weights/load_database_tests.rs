//! The loader against a database built by the release migrations, reading
//! as a login granted only `polis_routing_reader` (migration 000051's role,
//! which may read the view `math_routing_weights` and nothing else).
//!
//! The fixture rows (chain records and results) are written by the
//! superuser with foreign keys switched off for its own session
//! (`session_replication_role = replica`): the view reads only those two
//! tables, and the queue records the keys point at are the job worker's,
//! not this module's. Every check constraint still applies.
//!
//! Needs `--features db-tests` and POLIS_API_TEST_DATABASE_URL (a superuser
//! URL to a throwaway server that trusts local logins); it creates and drops
//! its own database and login.

use super::cache::RoutingWeightsCache;
use super::cache_tests::{stored_weights_bytes, stored_weights_digest};
use super::draw::draw;
use super::draw_tests::StoredDraws;
use super::load::{
    APPLICATION_NAME, CONNECTION_FIXED, Chain, Hooks, Loader, LogSink, ROW_OVERHEAD, Stage, Stats,
    spawn,
};
use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{CACHE_FIXED, ENTRY_OVERHEAD, Lookup, SLOT_OVERHEAD, WeightsKey};
use polis_routing_draw::chain::{ChainState, NOTIFY_CHANNEL, Notice};
use polis_routing_draw::{MAX_READ_PEAK_BYTES, MAX_STORED_BYTES, StoredPlan};
use postgres::{Client, NoTls};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const ENV: &str = "routing-test";
const MATH_ENV: &str = "prod";
const ZID: i32 = 4242;

static MIGRATED: Mutex<()> = Mutex::new(());

pub(crate) struct Db {
    _exclusive: std::sync::MutexGuard<'static, ()>,
    admin: postgres::Config,
    name: String,
    app: String,
    reader: String,
    wide: String,
}

/// What a result states: its chain, its root job and job, and its order key.
#[derive(Clone, Copy)]
pub(crate) struct At<'a> {
    pub(crate) chain: &'a Chain,
    pub(crate) root: u8,
    pub(crate) job: u8,
    pub(crate) order_key: i64,
}

impl Db {
    pub(crate) fn new() -> Self {
        let exclusive = MIGRATED.lock().unwrap_or_else(|e| e.into_inner());
        let admin: postgres::Config = std::env::var("POLIS_API_TEST_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap();
        let pid = std::process::id();
        let (name, app, reader, wide) = (
            format!("routing_weights_{pid}"),
            format!("routing_weights_app_{pid}"),
            format!("routing_weights_reader_{pid}"),
            format!("routing_weights_wide_{pid}"),
        );
        let mut su = admin.connect(NoTls).unwrap();
        for sql in [
            format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
            format!("DROP ROLE IF EXISTS {reader}"),
            format!("DROP ROLE IF EXISTS {wide}"),
            format!("DROP ROLE IF EXISTS {app}"),
            format!("CREATE ROLE {app} LOGIN CREATEROLE"),
            format!("CREATE DATABASE {name} OWNER {app}"),
        ] {
            su.batch_execute(&sql).unwrap();
        }
        let existing: Vec<String> = su
            .query(
                "SELECT rolname FROM pg_roles WHERE NOT rolcanlogin AND rolname NOT LIKE 'pg\\_%'",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        for role in existing {
            su.batch_execute(&format!(
                "GRANT {role} TO {app} WITH ADMIN TRUE, INHERIT FALSE, SET FALSE"
            ))
            .unwrap();
        }
        let db = Self {
            _exclusive: exclusive,
            admin,
            name,
            app,
            reader,
            wide,
        };
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../server/postgres/migrations");
        let release = polis_migrate::load(&root).unwrap();
        let mut runner = polis_migrate::connect(&db.url(&db.app)).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        let shape = std::env::var("POLIS_API_TEST_MATH_MAIN_SHAPE")
            .or_else(|_| std::env::var("POLIS_TEST_MATH_MAIN_SHAPE"))
            .unwrap_or_else(|_| "jsonb".into());
        assert!(
            matches!(shape.as_str(), "json" | "jsonb"),
            "bad shape {shape}"
        );
        if shape == "json" {
            db.su()
                .batch_execute(
                    "ALTER TABLE public.math_main ALTER COLUMN data TYPE json USING data::json;",
                )
                .unwrap();
        }
        db.su()
            .batch_execute(&format!(
                "CREATE ROLE {r} LOGIN; GRANT polis_routing_reader TO {r};",
                r = db.reader
            ))
            .unwrap();
        db
    }

    fn config(&self, user: &str) -> postgres::Config {
        let mut c = self.admin.clone();
        c.dbname(&self.name).user(user).password("");
        c
    }

    /// The superuser's configuration, on the test database.
    fn su_config(&self) -> postgres::Config {
        let mut c = self.admin.clone();
        c.dbname(&self.name);
        c
    }

    /// The superuser, on the test database.
    pub(crate) fn su(&self) -> Client {
        self.su_config().connect(NoTls).unwrap()
    }

    pub(crate) fn url(&self, user: &str) -> String {
        let host = match &self.admin.get_hosts()[0] {
            postgres::config::Host::Tcp(h) => h.clone(),
            #[allow(unreachable_patterns)]
            _ => "127.0.0.1".into(),
        };
        let port = self.admin.get_ports().first().copied().unwrap_or(5432);
        format!(
            "postgresql://{user}@{host}:{port}/{}?sslmode=disable",
            self.name
        )
    }

    /// The reader login's URL, as a deployment's setting has it.
    pub(crate) fn reader_url(&self) -> String {
        self.url(&self.reader)
    }

    /// The loader's connector: the reader login, over loopback.
    pub(crate) fn connector(&self) -> Connector {
        self.connector_as(&self.reader)
    }

    /// A loader connector for `user`, over loopback.
    pub(crate) fn connector_as(&self, user: &str) -> Connector {
        Connector::from_parts(
            &self.url(user),
            &TransportKind::Loopback,
            None,
            APPLICATION_NAME,
        )
        .unwrap()
    }

    /// A chain record.
    fn chain(&self, root: u8, state: &str) {
        self.chain_of(&chain(), root, state);
    }

    pub(crate) fn chain_of(&self, chain: &Chain, root: u8, state: &str) {
        let key = chain.key().chain_key.to_hex();
        let mut su = self.su();
        su.batch_execute("SET session_replication_role = replica")
            .unwrap();
        su.execute(
            "INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) \
             VALUES($1,$2::text::uuid,$3,'routing_weights',$4,$5)",
            &[&ENV, &uuid(root), &chain.zid, &key, &state],
        )
        .unwrap();
    }

    fn set_state(&self, root: u8, state: &str) {
        self.su()
            .execute(
                "UPDATE public.math_job_chains SET state=$2 WHERE env=$3 AND root_job_id=$1::text::uuid",
                &[&uuid(root), &state, &ENV],
            )
            .unwrap();
    }

    /// A result of chain `root`, job `job`, at `order_key`.
    fn result(&self, root: u8, job: u8, order_key: i64) {
        insert_result(&mut self.su(), root, job, order_key);
    }

    fn notify(&self) {
        send_notice(&mut self.su());
    }

    /// The loader's backend's state, from `pg_stat_activity`.
    fn activity(&self) -> Vec<(i32, Option<String>, bool)> {
        self.su()
            .query(
                "SELECT pid, state, backend_xid IS NOT NULL OR backend_xmin IS NOT NULL \
                 FROM pg_stat_activity WHERE application_name=$1 AND datname=$2",
                &[&APPLICATION_NAME, &self.name],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Ok(mut su) = self.admin.connect(NoTls) {
            let _ = su.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
            let _ = su.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.reader));
            let _ = su.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.wide));
            let _ = su.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.app));
        }
    }
}

/// Writes a result of chain `root`, job `job`, at `order_key`, as the
/// superuser with foreign keys off for this session.
fn insert_result(su: &mut Client, root: u8, job: u8, order_key: i64) {
    let output = stored_weights_bytes(&format!("plan-source/1:{order_key}"), 25);
    let chain = &chain();
    let at = At {
        chain,
        root,
        job,
        order_key,
    };
    insert_output(su, at, &output, &serde_json::json!({"skipped_updates": 2}));
}

/// Writes one result with this output and these facts.
pub(crate) fn insert_output(su: &mut Client, at: At<'_>, output: &[u8], facts: &serde_json::Value) {
    let At {
        chain,
        root,
        job,
        order_key,
    } = at;
    let key = chain.key().chain_key.to_hex();
    let facts = facts.to_string();
    su.batch_execute("SET session_replication_role = replica")
        .unwrap();
    su.execute(
        "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,output,output_sha256,facts) \
         VALUES($1,$2::text::uuid,$3,$4::text::uuid,$5,$6,repeat('c',64),$7,encode(sha256($7),'hex'),$8::text::jsonb)",
        &[
            &ENV,
            &uuid(job),
            &chain.zid,
            &uuid(root),
            &key,
            &order_key,
            &output,
            &facts,
        ],
    )
    .unwrap();
    let has_heads: bool = su
        .query_one(
            "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NOT NULL",
            &[],
        )
        .unwrap()
        .get(0);
    if has_heads {
        su.execute(
            "INSERT INTO public.math_routing_heads(               env, zid, chain_key, published_job_id, revision, build_rank, build_digest)             VALUES($1, $2, $3, $4::text::uuid, 1, 0, NULL)             ON CONFLICT (env, zid, chain_key) DO UPDATE             SET published_job_id = CASE               WHEN EXISTS (SELECT 1 FROM public.math_job_chains c                 WHERE c.env = $1 AND c.root_job_id = $5::text::uuid AND c.state = 'active')                 OR NOT EXISTS (SELECT 1 FROM public.math_job_results r                   JOIN public.math_job_chains c ON c.env = r.env AND c.root_job_id = r.root_job_id                   WHERE r.env = $1 AND r.job_id = public.math_routing_heads.published_job_id                     AND c.state = 'active')               THEN EXCLUDED.published_job_id               ELSE public.math_routing_heads.published_job_id             END,             revision = public.math_routing_heads.revision + 1",
            &[
                &ENV,
                &chain.zid,
                &key,
                &uuid(job),
                &uuid(root),
            ],
        )
        .unwrap();
    }
}

/// Sends the routing-weights notice for the test chain.
fn send_notice(su: &mut Client) {
    let payload = Notice {
        env: ENV.into(),
        zid: ZID,
        chain_key: chain().key().chain_key,
    }
    .payload()
    .unwrap();
    su.execute("SELECT pg_notify($1, $2)", &[&NOTIFY_CHANNEL, &payload])
        .unwrap();
}

fn uuid(n: u8) -> String {
    format!("00000000-0000-4000-8000-0000000000{n:02x}")
}

fn job_bytes(n: u8) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[6] = 0x40;
    b[8] = 0x80;
    b[15] = n;
    b
}

fn chain() -> Chain {
    Chain {
        zid: ZID,
        math_env: MATH_ENV.into(),
        rule_digest: stored_weights_digest(),
    }
}

fn quick(_: u32) -> Duration {
    Duration::from_millis(200)
}

struct Running {
    cache: Arc<RoutingWeightsCache>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    fn start(db: &Db, hooks: Option<Box<dyn Hooks>>) -> Self {
        Self::start_with(db.connector(), hooks, None)
    }

    fn start_with(
        connector: Connector,
        hooks: Option<Box<dyn Hooks>>,
        log: Option<LogSink>,
    ) -> Self {
        Self::start_chains(connector, vec![chain()], 64 * 1024 * 1024, hooks, log)
    }

    fn start_chains(
        connector: Connector,
        chains: Vec<Chain>,
        budget: u64,
        hooks: Option<Box<dyn Hooks>>,
        log: Option<LogSink>,
    ) -> Self {
        let keys: Vec<WeightsKey> = chains.iter().map(Chain::key).collect();
        let cache = Arc::new(RoutingWeightsCache::new(budget, keys).unwrap());
        let mut loader =
            Loader::new(connector, ENV.into(), chains, Arc::clone(&cache)).with_backoff(quick);
        if let Some(h) = hooks {
            loader = loader.with_hooks(h);
        }
        if let Some(l) = log {
            loader = loader.with_log(l);
        }
        let stats = loader.stats();
        let stop = loader.stop_flag();
        let thread = Some(spawn(loader).unwrap());
        Self {
            cache,
            stats,
            stop,
            thread,
        }
    }

    fn held(&self) -> Option<(i64, [u8; 16], ChainState)> {
        match self.cache.lookup(&chain().key()) {
            Lookup::Hit(p) => Some((
                p.update().order_key,
                p.update().job_id,
                p.update().chain_state,
            )),
            Lookup::Miss(_) => None,
        }
    }

    /// What a draw over the test chain's plan says it drew from: the math
    /// update, the updates skipped and the chain's state.
    fn drew_from(&self) -> (i64, Option<i64>, ChainState) {
        let d = draw(&self.cache, &chain(), &[1, 2, 3], 0.5).unwrap();
        let u = d.update();
        (u.order_key, u.skipped_updates, u.chain_state)
    }

    fn wait(&self, what: &str, ok: impl Fn(&Self) -> bool) {
        let until = Instant::now() + Duration::from_secs(15);
        while !ok(self) {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn n(&self, f: impl Fn(&Stats) -> &std::sync::atomic::AtomicU64) -> u64 {
        f(&self.stats).load(Ordering::SeqCst)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn key() -> WeightsKey {
    chain().key()
}

/// Among the key's chains, the active chain's newest result is read, in
/// one statement; a stopped chain with a larger order key does not win.
#[test]
fn loader_reads_the_newest_result_among_the_keys_chains_in_one_statement() {
    let db = Db::new();
    db.chain(1, "stopped");
    db.result(1, 10, 10);
    db.chain(2, "active");
    db.result(2, 20, 3);
    db.result(2, 21, 4);
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) >= 1);
    run.wait("a plan", |r| r.held().is_some());
    assert_eq!(run.held(), Some((4, job_bytes(21), ChainState::Active)));
    assert_eq!(run.n(|s| &s.reads), 1);
    assert_eq!(run.n(|s| &s.refused), 0);
    let _ = key();
}

/// After a tick reset the active chain is served, even with a smaller
/// order key than the superseded chain's.
#[test]
fn after_a_tick_reset_the_active_chain_is_served() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 50);
    let run = Running::start(&db, None);
    run.wait("the first plan", |r| r.held().map(|h| h.0) == Some(50));
    db.set_state(1, "superseded");
    db.chain(2, "active");
    db.result(2, 20, 2);
    db.notify();
    run.wait("the new chain's plan", |r| r.held().map(|h| h.0) == Some(2));
    assert_eq!(run.held(), Some((2, job_bytes(20), ChainState::Active)));
    assert_eq!(run.drew_from(), (2, Some(2), ChainState::Active));
}

/// A stopped chain alone keeps serving its newest result, with its state.
#[test]
fn stopped_chain_keeps_serving_its_newest_result() {
    let db = Db::new();
    db.chain(1, "stopped");
    db.result(1, 10, 7);
    db.result(1, 11, 8);
    let run = Running::start(&db, None);
    run.wait("a plan", |r| r.held().is_some());
    assert_eq!(run.held(), Some((8, job_bytes(11), ChainState::Stopped)));
    assert_eq!(run.drew_from(), (8, Some(2), ChainState::Stopped));
}

/// Each notified result is read once and held once; a second notice of the
/// same result reads again but holds nothing new.
#[test]
fn notify_loads_once_per_result() {
    let db = Db::new();
    db.chain(1, "active");
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    assert_eq!(run.held(), None);
    db.result(1, 10, 1);
    db.notify();
    run.wait("the plan", |r| r.held().is_some());
    assert_eq!(run.n(|s| &s.installs), 1);
    assert_eq!(run.n(|s| &s.reads), 2);
    db.notify();
    run.wait("the second read", |r| r.n(|s| &s.reads) == 3);
    assert_eq!(run.n(|s| &s.installs), 1);
    // A notice for another chain or env is no read.
    let other = Notice {
        env: "other".into(),
        zid: ZID,
        chain_key: key().chain_key,
    }
    .payload()
    .unwrap();
    db.su()
        .execute("SELECT pg_notify($1, $2)", &[&NOTIFY_CHANNEL, &other])
        .unwrap();
    run.wait("the notice", |r| r.n(|s| &s.notices) >= 3);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(run.n(|s| &s.reads), 3);
}

/// Results keep arriving and then stop: the last one is held, with no read
/// on any timer.
#[test]
fn final_weights_load_after_voting_stops() {
    let db = Db::new();
    db.chain(1, "active");
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    for (job, tick) in [(10u8, 1i64), (11, 2), (12, 3)] {
        db.result(1, job, tick);
        db.notify();
    }
    run.wait("the last plan", |r| r.held().map(|h| h.0) == Some(3));
    let reads = run.n(|s| &s.reads);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(run.n(|s| &s.reads), reads, "a read with no notice");
    assert_eq!(run.held(), Some((3, job_bytes(12), ChainState::Active)));
}

/// LISTEN comes before the connect read: a result committed and notified
/// between the two is held.
#[test]
fn reconnect_listens_before_it_reads() {
    struct Between(postgres::Config, bool);
    impl Hooks for Between {
        fn at(&mut self, stage: Stage, _backend: i32) {
            if stage == Stage::Listening && !self.1 {
                self.1 = true;
                let mut su = self.0.connect(NoTls).unwrap();
                insert_result(&mut su, 1, 10, 5);
                send_notice(&mut su);
            }
        }
    }
    let db = Db::new();
    db.chain(1, "active");
    let run = Running::start(&db, Some(Box::new(Between(db.su_config(), false))));
    run.wait("the plan", |r| r.held().is_some());
    assert_eq!(run.held().map(|h| h.0), Some(5));
    assert!(run.n(|s| &s.listens) >= 1);
}

/// A connection ended under the loader is reopened, and the current state
/// read once on the new connection; the plan held meanwhile keeps serving.
#[test]
fn reconnect_reads_the_current_state_once() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    let run = Running::start(&db, None);
    run.wait("the plan", |r| r.held().is_some());
    db.result(1, 11, 2);
    let pid = i32::try_from(run.n(|s| &s.backend)).unwrap();
    db.su()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .unwrap();
    run.wait("a reconnect", |r| r.n(|s| &s.connects) == 2);
    run.wait("the newer plan", |r| r.held().map(|h| h.0) == Some(2));
    assert_eq!(run.n(|s| &s.reads), 2);
}

/// A connection that died under the loader is noticed and reopened. Here
/// the server ends it (a reset); a connection that dies with no reset at
/// all is noticed by the TCP keepalives the connector sets, which this
/// test cannot produce on one machine.
#[test]
fn half_open_connection_is_reopened() {
    let db = Db::new();
    db.chain(1, "active");
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    let first = run.n(|s| &s.backend);
    db.su()
        .execute(
            "SELECT pg_terminate_backend($1)",
            &[&i32::try_from(first).unwrap()],
        )
        .unwrap();
    run.wait("a new backend", |r| {
        r.n(|s| &s.connects) == 2 && r.n(|s| &s.backend) != first
    });
    assert!(run.n(|s| &s.failures) >= 1);
}

/// While the loader cannot connect, the plan it holds keeps serving with
/// the update it states.
#[test]
fn listener_down_serves_the_last_loaded_weights_with_their_update() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 9);
    let run = Running::start(&db, None);
    run.wait("the plan", |r| r.held().is_some());
    db.su()
        .batch_execute(&format!("ALTER ROLE {} NOLOGIN", db.reader))
        .unwrap();
    let pid = i32::try_from(run.n(|s| &s.backend)).unwrap();
    db.su()
        .execute("SELECT pg_terminate_backend($1)", &[&pid])
        .unwrap();
    run.wait("two failed connects", |r| r.n(|s| &s.failures) >= 2);
    for _ in 0..100 {
        assert_eq!(run.held(), Some((9, job_bytes(10), ChainState::Active)));
    }
    db.su()
        .batch_execute(&format!("ALTER ROLE {} LOGIN", db.reader))
        .unwrap();
    run.wait("a reconnect", |r| r.n(|s| &s.connects) == 2);
}

/// The loader's connection is its own (its own login and application
/// name, one backend), and it never holds a transaction open: idle, with
/// no transaction id and no snapshot, after the connect read and after a
/// notified read.
#[test]
fn loader_never_holds_a_transaction_open() {
    let db = Db::new();
    db.chain(1, "active");
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    db.result(1, 10, 1);
    db.notify();
    run.wait("the plan", |r| r.held().is_some());
    std::thread::sleep(Duration::from_millis(100));
    let rows = db.activity();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let (pid, state, in_xact) = rows[0].clone();
    assert_eq!(u64::try_from(pid).unwrap(), run.n(|s| &s.backend));
    assert_eq!(state.as_deref(), Some("idle"));
    assert!(!in_xact);
    let user: String = db
        .su()
        .query_one(
            "SELECT usename::text FROM pg_stat_activity WHERE pid=$1",
            &[&pid],
        )
        .unwrap()
        .get(0);
    assert_eq!(user, db.reader);
}

/// The reader login can read the view and nothing the vote path writes.
#[test]
fn the_reader_login_reads_only_the_view() {
    let db = Db::new();
    let mut c = db.config(&db.reader).connect(NoTls).unwrap();
    assert!(
        c.query("SELECT count(*) FROM public.math_routing_weights", &[])
            .is_ok()
    );
    for table in ["math_main", "votes", "comments", "math_job_results"] {
        assert!(
            c.query(&format!("SELECT 1 FROM public.{table} LIMIT 1"), &[])
                .is_err(),
            "{table} was readable"
        );
    }
}

/// A stream of notices for a chain this box does not hold, closer together
/// than the wait slice, never starves the reads: a result notified once
/// during the stream is held well within it, and a stop set during the
/// stream ends the loader's thread.
#[test]
fn a_notice_flood_never_starves_the_reads() {
    let db = Db::new();
    db.chain(1, "active");
    let mut run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    let flooding = Arc::new(AtomicBool::new(true));
    let flood = {
        let flooding = Arc::clone(&flooding);
        let config = db.su_config();
        std::thread::spawn(move || {
            let mut su = config.connect(NoTls).unwrap();
            let other = Notice {
                env: ENV.into(),
                zid: ZID + 1,
                chain_key: polis_routing_draw::chain::routing_chain_key(
                    ZID + 1,
                    MATH_ENV,
                    &stored_weights_digest(),
                ),
            }
            .payload()
            .unwrap();
            let until = Instant::now() + Duration::from_secs(3);
            while flooding.load(Ordering::SeqCst) && Instant::now() < until {
                su.execute("SELECT pg_notify($1, $2)", &[&NOTIFY_CHANNEL, &other])
                    .unwrap();
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    run.wait("the flood", |r| r.n(|s| &s.notices) >= 3);
    let sent = Instant::now();
    db.result(1, 10, 1);
    db.notify();
    run.wait("the plan", |r| r.held().is_some());
    let took = sent.elapsed();
    assert!(took < Duration::from_millis(1500), "held after {took:?}");
    assert_eq!(run.n(|s| &s.reads), 2);
    // A stop during the flood ends the thread.
    run.stop.store(true, Ordering::SeqCst);
    let stopping = Instant::now();
    run.thread.take().unwrap().join().unwrap();
    let took = stopping.elapsed();
    assert!(took < Duration::from_millis(1500), "stopped after {took:?}");
    flooding.store(false, Ordering::SeqCst);
    flood.join().unwrap();
}

/// Starts the loader as the wide login, given the reader role and `grants`,
/// and checks that it refuses every session: nothing listened for, read or
/// held, and a line naming `relation`. The login is gone afterwards.
fn a_wide_login_is_refused(db: &Db, grants: &str, relation: &str) {
    db.su()
        .batch_execute(&format!(
            "CREATE ROLE {w} LOGIN; GRANT polis_routing_reader TO {w}; {}",
            grants.replace("$login", &db.wide),
            w = db.wide
        ))
        .unwrap();
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink: LogSink = {
        let lines = Arc::clone(&lines);
        Arc::new(move |l: &str| lines.lock().unwrap().push(l.to_owned()))
    };
    let run = Running::start_with(db.connector_as(&db.wide), None, Some(sink));
    run.wait("two refused sessions", |r| r.n(|s| &s.wide_login) >= 2);
    assert_eq!(run.held(), None);
    assert_eq!(run.n(|s| &s.installs), 0);
    assert_eq!(run.n(|s| &s.listens), 0);
    assert_eq!(run.n(|s| &s.reads), 0);
    assert!(run.n(|s| &s.failures) >= 1);
    let line: serde_json::Value = serde_json::from_str(&lines.lock().unwrap()[0]).unwrap();
    assert_eq!(line["event"], "routing_weights_login_too_wide");
    assert_eq!(line["can_select"], relation);
    drop(run);
    db.su()
        .batch_execute(&format!("DROP OWNED BY {w}; DROP ROLE {w}", w = db.wide))
        .unwrap();
}

/// A login that can read the votes (the API's own can) never listens, reads
/// or holds anything; the reader login on the same database loads.
#[test]
fn a_login_that_can_read_votes_never_installs_a_plan() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    a_wide_login_is_refused(&db, "GRANT SELECT ON public.votes TO $login;", "votes");
    let reader = Running::start(&db, None);
    reader.wait("the plan", |r| r.held().is_some());
}

/// Nor does a login that can read only the users table, which no list of the
/// participation path's tables names; one column is enough.
#[test]
fn a_login_that_can_read_only_users_never_installs_a_plan() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    a_wide_login_is_refused(
        &db,
        "GRANT SELECT(email) ON public.users TO $login;",
        "users",
    );
}

/// A role whose own search path puts another function of the same name before
/// the system's is refused all the same.
#[test]
fn a_search_path_cannot_hide_a_wide_login() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    a_wide_login_is_refused(
        &db,
        "GRANT SELECT ON public.votes TO $login; \
         CREATE SCHEMA before_system; GRANT USAGE ON SCHEMA before_system TO $login; \
         CREATE FUNCTION before_system.has_any_column_privilege(oid, text) RETURNS boolean \
         LANGUAGE sql AS 'SELECT false'; \
         ALTER ROLE $login SET search_path = before_system, pg_catalog;",
        "votes",
    );
}

/// Nor does a login that can read only a view a person made over what
/// participants did.
#[test]
fn a_login_that_can_read_only_an_ordinary_view_never_installs_a_plan() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    a_wide_login_is_refused(
        &db,
        "CREATE VIEW public.who_voted AS SELECT zid, pid FROM public.votes; \
         GRANT SELECT ON public.who_voted TO $login;",
        "who_voted",
    );
}

/// An extension in `public` that grants its own views to every login, as
/// `pg_stat_statements` does, does not make the reader login wide; and it
/// hides no login that is: one that can read the users, the votes or an
/// ordinary view is refused, by that relation's name.
#[test]
fn an_extensions_views_neither_refuse_the_reader_nor_hide_a_wide_login() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    db.su()
        .batch_execute(
            "CREATE EXTENSION pg_stat_statements SCHEMA public; \
             CREATE VIEW public.who_voted AS SELECT zid, pid FROM public.votes;",
        )
        .unwrap();
    let granted: bool = db
        .su()
        .query_one(
            "SELECT has_table_privilege($1::text::name, 'public.pg_stat_statements', 'SELECT')",
            &[&db.reader],
        )
        .unwrap()
        .get(0);
    assert!(granted, "the extension grants its view to every login");
    let reader = Running::start(&db, None);
    reader.wait("the plan", |r| r.held().is_some());
    assert_eq!(reader.n(|s| &s.wide_login), 0);
    drop(reader);
    for (grant, relation) in [
        ("GRANT SELECT(email) ON public.users TO $login;", "users"),
        ("GRANT SELECT ON public.votes TO $login;", "votes"),
        ("GRANT SELECT ON public.who_voted TO $login;", "who_voted"),
    ] {
        a_wide_login_is_refused(&db, grant, relation);
    }
}

/// A relation a person made is asked about even when it has the name of an
/// installed extension's own: here the extension is in another schema, and
/// the view of its name in `public` shows who voted.
#[test]
fn a_persons_view_with_an_extensions_name_is_refused() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    a_wide_login_is_refused(
        &db,
        "CREATE SCHEMA elsewhere; CREATE EXTENSION pg_stat_statements SCHEMA elsewhere; \
         CREATE VIEW public.pg_stat_statements AS SELECT zid, pid FROM public.votes; \
         GRANT SELECT ON public.pg_stat_statements TO $login;",
        "pg_stat_statements",
    );
}

/// The plan the rule side built and stored, read back through the loader,
/// draws what the plan as built drew: the same comment, the same refusal and
/// the same receipt, for every rule the stored form carries, over every
/// committed candidate list and unit.
#[test]
fn stored_plan_loaded_draws_as_built() {
    let db = Db::new();
    let fixture = StoredDraws::read();
    let chains: Vec<Chain> = (100..)
        .zip(&fixture.plans)
        .map(|(zid, p)| p.chain(zid))
        .collect();
    for ((n, chain), plan) in (1u8..).zip(&chains).zip(&fixture.plans) {
        db.chain_of(chain, n, "active");
        let at = At {
            chain,
            root: n,
            job: 100 + n,
            order_key: i64::from(n),
        };
        // Facts of another shape state no number of skipped updates, and the
        // plan is served all the same.
        let facts = match n {
            1 => serde_json::json!({"skipped_updates": 4}),
            2 => serde_json::json!({}),
            3 => serde_json::json!({"skipped_updates": "4"}),
            4 => serde_json::json!({"skipped_updates": -1}),
            _ => serde_json::json!({"skipped_updates": 1.5}),
        };
        insert_output(&mut db.su(), at, &plan.stored, &facts);
    }
    let run = Running::start_chains(db.connector(), chains.clone(), 64 * 1024 * 1024, None, None);
    run.wait("every plan", |r| {
        r.n(|s| &s.installs) == chains.len() as u64
    });
    let mut drew = 0;
    for ((n, chain), plan) in (1i64..).zip(&chains).zip(&fixture.plans) {
        drew += plan.check(&fixture.units, |candidates, unit| {
            let d = draw(&run.cache, chain, candidates, unit)?;
            assert_eq!(d.update().order_key, n);
            assert_eq!(d.update().skipped_updates, (n == 1).then_some(4));
            assert_eq!(d.update().chain_state, ChainState::Active);
            Ok(d)
        });
    }
    assert!(drew > 1_000, "{drew}");
    assert_eq!(run.n(|s| &s.reads), 1, "no draw started a read");
}

/// The bytes a read of `n` chains takes before its statement.
fn read_reservation(n: u64) -> u64 {
    n * (MAX_STORED_BYTES as u64 + ROW_OVERHEAD) + MAX_READ_PEAK_BYTES
}

/// The budget's own charges with `n` chains and the connection open.
fn standing(n: u64) -> u64 {
    CACHE_FIXED + n * SLOT_OVERHEAD + CONNECTION_FIXED
}

/// A budget that takes two chains' rows and a read's peak, but not both plans
/// beside them, still holds both after one connect: the one that found no
/// room is read again alone.
#[test]
fn a_plan_without_room_beside_the_others_rows_is_read_again_alone() {
    let db = Db::new();
    let chains: Vec<Chain> = [ZID, ZID + 1]
        .into_iter()
        .map(|zid| Chain { zid, ..chain() })
        .collect();
    let output = stored_weights_bytes("plan-source/1:1", 25);
    let charge = StoredPlan::read(&output).unwrap().charged_bytes() + ENTRY_OVERHEAD;
    for (n, chain) in (1u8..).zip(&chains) {
        db.chain_of(chain, n, "active");
        let at = At {
            chain,
            root: n,
            job: 10 + n,
            order_key: 1,
        };
        insert_output(&mut db.su(), at, &output, &serde_json::json!({}));
    }
    let budget = standing(2) + read_reservation(2) + 2 * charge - 1;
    let run = Running::start_chains(db.connector(), chains, budget, None, None);
    run.wait("both plans", |r| r.n(|s| &s.installs) == 2);
    assert_eq!(run.n(|s| &s.reads), 2);
    assert_eq!(run.n(|s| &s.refused), 0);
}

/// A plan that never fits is read once and refused, not read for ever: with
/// room for one chain's read and for no plan beside it, one connect reads each
/// of two chains once, alone, and holds neither. Should the bound go, the log
/// sink ends the loader's thread after a few reads, so this test fails by its
/// counts and the process lives.
#[test]
fn a_plan_that_never_fits_is_not_read_for_ever() {
    let db = Db::new();
    let chains: Vec<Chain> = [ZID, ZID + 1]
        .into_iter()
        .map(|zid| Chain { zid, ..chain() })
        .collect();
    let output = stored_weights_bytes("plan-source/1:1", 25);
    for (n, chain) in (1u8..).zip(&chains) {
        db.chain_of(chain, n, "active");
        let at = At {
            chain,
            root: n,
            job: 10 + n,
            order_key: 1,
        };
        insert_output(&mut db.su(), at, &output, &serde_json::json!({}));
    }
    let lines = AtomicU64::new(0);
    let sink: LogSink = Arc::new(move |l: &str| {
        let n = lines.fetch_add(1, Ordering::SeqCst);
        assert!(n < 10, "a plan that never fits is read for ever: {l}");
    });
    let budget = standing(2) + read_reservation(1);
    let run = Running::start_chains(db.connector(), chains, budget, None, Some(sink));
    run.wait("both chains read", |r| r.n(|s| &s.reads) >= 2);
    // Long enough for the loader to be waiting for notices again.
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(run.n(|s| &s.reads), 2);
    assert_eq!(run.n(|s| &s.refused), 2);
    assert_eq!(run.n(|s| &s.installs), 0);
    assert_eq!(run.n(|s| &s.connects), 1);
}

/// A read takes its row at its largest and a read's peak before it runs: one
/// byte short of both, nothing is read; with room for the plan too, it is.
#[test]
fn a_read_reserves_its_row_and_its_peak() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    let budget = standing(1) + read_reservation(1);
    let short = Running::start_chains(db.connector(), vec![chain()], budget - 1, None, None);
    short.wait("a refused read", |r| r.n(|s| &s.refused) == 1);
    assert_eq!(short.n(|s| &s.reads), 0);
    drop(short);
    let enough = budget + 64 * 1024;
    let run = Running::start_chains(db.connector(), vec![chain()], enough, None, None);
    run.wait("the plan", |r| r.held().is_some());
}

/// The loader's lines: one when it listens (its backend and the chains
/// configured), one per read, and one for each configured chain a read
/// found no stored weights for; ids and counts only.
#[test]
fn the_loader_logs_its_listen_each_read_and_each_chain_without_weights() {
    let db = Db::new();
    db.chain(1, "active");
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink: LogSink = {
        let lines = Arc::clone(&lines);
        Arc::new(move |l: &str| lines.lock().unwrap().push(l.to_owned()))
    };
    let run = Running::start_with(db.connector(), None, Some(sink));
    run.wait("the first read", |r| r.n(|s| &s.reads) == 1);
    db.result(1, 10, 1);
    db.notify();
    run.wait("the plan", |r| r.held().is_some());
    let until = Instant::now() + Duration::from_secs(15);
    while lines.lock().unwrap().len() < 4 {
        assert!(
            Instant::now() < until,
            "timed out waiting for the read's line"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(run.n(|s| &s.without_weights), 1);
    let lines: Vec<serde_json::Value> = lines
        .lock()
        .unwrap()
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let events: Vec<&str> = lines.iter().map(|l| l["event"].as_str().unwrap()).collect();
    assert_eq!(
        events,
        [
            "routing_weights_listening",
            "routing_weights_no_stored_weights",
            "routing_weights_load",
            "routing_weights_load",
        ],
        "{lines:?}"
    );
    let backend = i64::try_from(run.n(|s| &s.backend)).unwrap();
    assert_eq!(lines[0]["backend_pid"], backend);
    assert_eq!(lines[0]["application_name"], APPLICATION_NAME);
    assert_eq!(lines[0]["channel"], NOTIFY_CHANNEL);
    assert_eq!(lines[0]["chains_configured"], 1);
    assert_eq!(lines[1]["zid"], ZID);
    assert_eq!(lines[1]["math_env"], MATH_ENV);
    assert_eq!(lines[1]["chain_key"], key().chain_key.to_hex());
    assert_eq!(lines[2]["trigger"], "connect");
    assert_eq!(lines[2]["chains_without_weights"], 1);
    assert_eq!(lines[3]["trigger"], "notice");
    assert_eq!(lines[3]["chains_with_weights"], 1);
    assert_eq!(lines[3]["installed"], 1);
}

/// Publishes one real, FK-enforced routing-weights result without disabling
/// triggers (`session_replication_role = replica` is NOT used).
///
/// On `dc1a79c72`/`7feb416d7`, executes `pd_enqueue` -> `pq_claim` ->
/// `math_job_chains` -> `math_job_admissions` -> canonical `RunRecord` in
/// `math_job_inputs` -> `polis_queue_logs` -> `pd_finalize` ->
/// `math_job_results` -> `pd_release_scope`. Once the proposed schema
/// migration lands (`public.math_routing_heads`), updates the pointer
/// row via `insert_output`.
fn publish_real_weights_row(
    su: &mut Client,
    chain: &Chain,
    code: &str,
    job_id: &str,
    order_key: i64,
    output: &[u8],
) {
    su.execute(
        "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation) \
         VALUES($1, $2, true, false) ON CONFLICT (zid) DO NOTHING",
        &[&chain.zid, &format!("offlist-{code}")],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.zinvites(zid, zinvite) VALUES($1, $2) ON CONFLICT DO NOTHING",
        &[&chain.zid, &code],
    )
    .unwrap();

    let key_hex = chain.key().chain_key.to_hex();
    let rule_hex = polis_routing_draw::chain::hex(&chain.rule_digest);
    let code_digest = "c".repeat(64);
    let input_sha = "a".repeat(64);
    let config_sha = "b".repeat(64);
    let request_sha = "d".repeat(64);
    let owner = "00000000-0000-4000-8000-000000000099";
    let run_id = format!("10000000-0000-4000-8000-{}", &job_id[24..]);
    let attempt_id = format!("20000000-0000-4000-8000-{}", &job_id[24..]);
    let scope = format!("math:{job_id}");
    let run_record = serde_json::json!({
        "schema": "polis-math.routing-run/1",
        "kind": "routing_weights",
        "zid": chain.zid,
        "math_env": chain.math_env,
        "chain_key": key_hex,
        "rule": { "sha256": rule_hex },
        "capture": { "math_tick": order_key, "t": 1000_i64 }
    })
    .to_string();
    let run_bytes = run_record.as_bytes();
    let facts = serde_json::json!({
        "math_tick": order_key,
        "skipped_updates": 0
    })
    .to_string();
    let manifest_line = serde_json::json!({
        "schema": "polis-jobs.output-manifest/1",
        "job_id": job_id,
        "attempt_id": attempt_id,
        "stage": "math_compute",
        "outcome": "succeeded",
        "phase": "run",
        "outputs": [{
            "store": "dynamodb",
            "table": "math_job_results",
            "keys": [job_id],
            "rows": "1"
        }],
        "inputs": {},
        "models": {},
        "cost": {}
    })
    .to_string();

    let has_heads: bool = su
        .query_one(
            "SELECT pg_catalog.to_regclass('public.math_routing_heads') IS NOT NULL",
            &[],
        )
        .unwrap()
        .get(0);
    if has_heads {
        let tag = ((chain.zid as u8)
            .wrapping_mul(31)
            .wrapping_add(order_key as u8))
        .max(1);
        su.batch_execute("SET session_replication_role = replica")
            .unwrap();
        su.execute(
            "INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state)              VALUES($1,$2::text::uuid,$3,'routing_weights',$4,'active')              ON CONFLICT (env,root_job_id) DO NOTHING",
            &[&ENV, &uuid(tag), &chain.zid, &key_hex],
        )
        .unwrap();
        su.batch_execute("SET session_replication_role = origin")
            .unwrap();
        insert_output(
            su,
            At {
                chain,
                root: tag,
                job: tag,
                order_key,
            },
            output,
            &serde_json::json!({"skipped_updates": 0}),
        );
        return;
    }

    // Release path (dc1a79c72 / 7feb416d7): real FK-checked SQL without replica mode.
    let enq: serde_json::Value = su
        .query_one(
            "SELECT public.pd_enqueue(\
             $1,$2,$3,'test',$4,$5,$6::text::uuid,$7::text::uuid,\
             'file://in',$8,$9,$10,1::smallint,1,'math_compute',NULL,$3,'{}'::jsonb)",
            &[
                &ENV,
                &chain.zid,
                &scope,
                &format!("req-{job_id}"),
                &request_sha,
                &run_id,
                &job_id,
                &input_sha,
                &config_sha,
                &code_digest,
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(enq["outcome"], "enqueued", "{enq}");
    su.execute(
        "INSERT INTO public.math_job_chains(env, root_job_id, zid, kind, chain_key, state) \
         VALUES($1, $2::text::uuid, $3, 'routing_weights', $4, 'active')",
        &[&ENV, &job_id, &chain.zid, &key_hex],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.math_job_admissions(env, job_id, zid, root_job_id, source_id, previous_job_id) \
         VALUES($1, $2::text::uuid, $3, $2::text::uuid, $4, NULL)",
        &[&ENV, &job_id, &chain.zid, &format!("src:{order_key}")],
    )
    .unwrap();
    su.execute(
        "UPDATE public.polis_queue_jobs SET eligible_at = statement_timestamp() - interval '5 seconds' \
         WHERE env = $1 AND job_id = $2::text::uuid",
        &[&ENV, &job_id],
    )
    .unwrap();
    let claim: serde_json::Value = su
        .query_one(
            "SELECT public.pq_claim($1, 1::smallint, $2::text::uuid, $3::text::uuid, 60, \
             'math_compute', ARRAY['routing_weights'])",
            &[&ENV, &owner, &attempt_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(claim["outcome"], "owned", "{claim}");
    let epoch: i64 = claim["lease_epoch"].as_str().unwrap().parse().unwrap();
    let run_digest: String = su
        .query_one(
            "INSERT INTO public.math_job_inputs(env, zid, digest, body) \
             VALUES($1, $2, encode(sha256($3), 'hex'), $3) \
             ON CONFLICT (env, zid, digest) DO UPDATE SET body = EXCLUDED.body \
             RETURNING digest",
            &[&ENV, &chain.zid, &run_bytes],
        )
        .unwrap()
        .get(0);
    su.execute(
        "INSERT INTO public.polis_queue_logs(env, attempt_id, seq, stream, line) \
         VALUES($1, $2::text::uuid, 0, 'manifest', $3)",
        &[&ENV, &attempt_id, &manifest_line],
    )
    .unwrap();
    let fin: serde_json::Value = su
        .query_one(
            "SELECT public.pd_finalize(\
             $1, $2::text::uuid, $3::text::uuid, $4::text::uuid, $5, \
             $6, encode(sha256(convert_to($7, 'UTF8')), 'hex'))",
            &[
                &ENV,
                &job_id,
                &owner,
                &attempt_id,
                &epoch,
                &format!("file://math_job_results/{ENV}/{job_id}"),
                &manifest_line,
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(fin["outcome"], "succeeded", "{fin}");
    su.execute(
        "INSERT INTO public.math_job_results(\
         env, job_id, zid, root_job_id, chain_key, order_key, code_digest, \
         input_digest, output, output_sha256, facts) \
         VALUES($1, $2::text::uuid, $3, $2::text::uuid, $4, $5, $6, $7, $8, \
                encode(sha256($8), 'hex'), $9::text::jsonb)",
        &[
            &ENV,
            &job_id,
            &chain.zid,
            &key_hex,
            &order_key,
            &code_digest,
            &run_digest,
            &output,
            &facts,
        ],
    )
    .unwrap();
    su.execute("SELECT public.pd_release_scope($1, $2)", &[&ENV, &scope])
        .unwrap();
}

/// Reproduces Checkpoint 3 correction 7 (warm API process keeps drawing from
/// an installed plan after a conversation is removed from the API's configured
/// allowlist, with Postgres chains/results left intact and zero notices sent).
///
/// Unlike a DB-mutation fixture, this test keeps both conversations' active
/// `routing_weights` chains and `math_job_results` rows 100% intact in Postgres,
/// sends zero `NOTIFY`, removes conversation A (`2conva`, zid 4242) from the
/// warm API's configured allowlist file (`POLIS_API_ROUTING_CONVERSATIONS_FILE`)
/// while keeping conversation B (`2convb`, zid 4243) listed, and checks the
/// exact `Err("not_configured")` outcome for A while B keeps drawing.
///
/// Fails on `dc1a79c72` and `7feb416d7` because `Start::from_settings` ignores
/// `POLIS_API_ROUTING_CONVERSATIONS_FILE` and `StoredScores` holds an
/// immutable `OnceLock<Started>`, so A keeps drawing `Ok(HeldDraw { order_key: 5 })`.
/// Passes unchanged once `POLIS_API_ROUTING_CONVERSATIONS_FILE`,
/// `StoredScores::reconfigure`, and `PlanCache::set_configured` are implemented.
#[test]
fn repro_off_list_conversation_plan_kept_by_warm_api_loader() {
    const CHILD_FLAG: &str = "POLIS_WEIGHTS_OFFLIST_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "routing_weights::load_database_tests::repro_off_list_conversation_plan_kept_by_warm_api_loader",
                "--nocapture",
            ])
            .env(CHILD_FLAG, "1")
            .env("POLIS_API_DB_TRANSPORT", "loopback")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "off-list child failed ({}):\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}",
            out.status
        );
        return;
    }

    let db = Db::new();
    let chain_a = Chain {
        zid: ZID,
        math_env: MATH_ENV.into(),
        rule_digest: stored_weights_digest(),
    };
    let chain_b = Chain {
        zid: ZID + 1,
        math_env: MATH_ENV.into(),
        rule_digest: stored_weights_digest(),
    };
    let output_5 = stored_weights_bytes("plan-source/1:5", 25);
    {
        let mut su = db.su();
        publish_real_weights_row(&mut su, &chain_a, "2conva", &uuid(10), 5, &output_5);
        publish_real_weights_row(&mut su, &chain_b, "2convb", &uuid(11), 5, &output_5);
    }

    // Write initial API allowlist containing BOTH conversations to a temp file.
    let pid = std::process::id();
    let list_path = std::env::temp_dir().join(format!("weights_allowlist_{pid}.txt"));
    let list_tmp = std::env::temp_dir().join(format!("weights_allowlist_{pid}.tmp"));
    std::fs::write(&list_path, "2conva\n2convb\n").unwrap();

    let (ev_tx, ev_rx) = std::sync::mpsc::channel::<serde_json::Value>();
    let sink: LogSink = Arc::new(move |line: &str| {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            let _ = ev_tx.send(v);
        }
    });

    let reader_url = db.reader_url();
    let list_path_str = list_path.to_str().unwrap().to_owned();
    let start = crate::routing_weights::start::Start::from_settings(
        |key| match key {
            "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL" => Some(reader_url.clone()),
            "POLIS_API_ROUTING_WEIGHTS_ENV" => Some(ENV.to_owned()),
            "POLIS_API_ROUTING_CONVERSATIONS_FILE" => Some(list_path_str.clone()),
            _ => None,
        },
        MATH_ENV,
        sink,
    )
    .expect("Start::from_settings accepted valid loopback settings")
    .with_backoff(quick);
    let scores = start.scores();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let app_conn = db.connector_as(&db.app);
    let app_pool = crate::db::Pool::new(
        app_conn,
        crate::db::Limits {
            size: 2,
            acquire_timeout: Duration::from_secs(2),
            statement_timeout: Duration::from_secs(5),
            max_lifetime: Duration::from_secs(60),
        },
    );
    rt.spawn(start.run(app_pool, vec!["2conva".into(), "2convb".into()]));

    // Deterministically wait for the loader's initial install log event (installed == 2).
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut installed_both = false;
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match ev_rx.recv_timeout(left) {
            Ok(v) if v["event"] == "routing_weights_load" && v["installed"] == 2 => {
                installed_both = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(installed_both, "warm loader never installed both plans");

    // Both conversations draw cleanly before config change.
    let pre_a = scores
        .draw(chain_a.zid, &[1, 2, 3], 0.5)
        .expect("conv A draws before removal");
    let pre_b = scores
        .draw(chain_b.zid, &[1, 2, 3], 0.5)
        .expect("conv B draws before removal");
    assert_eq!(pre_a.update().order_key, 5);
    assert_eq!(pre_b.update().order_key, 5);

    // ACTUALLY remove conversation A (`2conva`) from the API configuration file
    // while leaving Postgres 100% intact and sending ZERO NOTIFY.
    std::fs::write(&list_tmp, "2convb\n").unwrap();
    std::fs::rename(&list_tmp, &list_path).unwrap();

    // Wait up to 2 WAIT_SLICE periods (1.2s) for an off-request reconfiguration event.
    let reconfig_deadline = Instant::now() + Duration::from_millis(1_200);
    while Instant::now() < reconfig_deadline {
        let left = reconfig_deadline.saturating_duration_since(Instant::now());
        match ev_rx.recv_timeout(left) {
            Ok(v) if v["event"] == "routing_weights_reconfigured" => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    // Verify Postgres still holds conv A's active routing_weights chain & result row intact.
    {
        let mut su = db.su();
        let intact: i64 = su
            .query_one(
                "SELECT count(*) FROM public.math_job_results r \
                 JOIN public.math_job_chains c ON c.env = r.env AND c.root_job_id = r.root_job_id \
                 WHERE r.env = $1 AND r.zid = $2 AND c.kind = 'routing_weights' AND c.state = 'active'",
                &[&ENV, &chain_a.zid],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            intact, 1,
            "stored active routing_weights chain & result for conv A must remain intact in Postgres"
        );
    }

    // Conv B (still listed) must keep drawing cleanly.
    let post_b = scores
        .draw(chain_b.zid, &[1, 2, 3], 0.5)
        .expect("conv B must continue drawing after conv A leaves allowlist");
    assert_eq!(post_b.update().order_key, 5);

    // Conv A (removed from API configuration with 0 notices) MUST return exact `Err("not_configured")`.
    let post_a = scores.draw(chain_a.zid, &[1, 2, 3], 0.5);
    scores.stop();
    let _ = std::fs::remove_file(&list_path);
    assert_eq!(
        post_a,
        Err("not_configured"),
        "warm API process kept drawing from installed plan after conv A was removed from API config with 0 notices and DB intact: {post_a:?}"
    );
}

/// Fix-After #3 test: verifies `PlanCache::set_configured` reserves slot bytes
/// BEFORE swapping (leaving cache/budget intact on failure), enforces
/// `MAX_CONFIGURED_CHAINS` and `RETIRED_ENTRIES`, and verifies a missing or
/// permanently oversized dirty key NEVER evicts a healthy bystander plan.
#[test]
fn cache_reconfigure_reserves_before_swap_and_dirty_retry_never_evicts_bystanders() {
    use crate::routing_weights::cache::PlanRef;
    use polis_routing_draw::cache::{
        CACHE_FIXED, HeldPlan, MAX_CONFIGURED_CHAINS, MissReason, PlanCache, RETIRED_ENTRIES,
        ReconfigureError, SLOT_OVERHEAD, StatedUpdate,
    };

    // 1. Reserve-before-swap & MAX_CONFIGURED_CHAINS enforcement.
    let key = |zid: i32| WeightsKey {
        zid,
        chain_key: Chain { zid, ..chain() }.key().chain_key,
    };
    let tight_budget = CACHE_FIXED + 2 * SLOT_OVERHEAD;
    let mut pc: PlanCache<PlanRef> =
        PlanCache::new(tight_budget, [key(1), key(2)]).expect("fits 2 slots");
    let before_digest = *pc.config_digest();
    let before_used = pc.budget().used();
    assert_eq!(
        pc.set_configured([key(1), key(2), key(3)]),
        Err(ReconfigureError::OverBudget)
    );
    assert_eq!(*pc.config_digest(), before_digest);
    assert_eq!(pc.budget().used(), before_used);
    assert!(pc.is_configured(&key(1)) && pc.is_configured(&key(2)) && !pc.is_configured(&key(3)));

    let big_budget = CACHE_FIXED + (MAX_CONFIGURED_CHAINS as u64 + 10) * SLOT_OVERHEAD;
    let mut pc_cap: PlanCache<PlanRef> = PlanCache::new(big_budget, [key(1)]).unwrap();
    let too_many: Vec<WeightsKey> = (1..=(MAX_CONFIGURED_CHAINS as i32 + 1)).map(key).collect();
    assert_eq!(
        pc_cap.set_configured(too_many),
        Err(ReconfigureError::TooManyChains)
    );

    // 2. RETIRED_ENTRIES strictly respected even when removing > 64 held plans
    //    while callers still hold references to every plan!
    let many_keys: Vec<WeightsKey> = (1..=80).map(key).collect();
    let output = stored_weights_bytes("plan-source/1:1", 5);
    let mut pc_ret: PlanCache<PlanRef> =
        PlanCache::new(64 * 1024 * 1024, many_keys.iter().copied()).unwrap();
    let mut pinned = Vec::new();
    for k in &many_keys {
        let plan = StoredPlan::read(&output).unwrap();
        let held = HeldPlan::new(
            *k,
            StatedUpdate {
                job_id: [1u8; 16],
                root_job_id: [1u8; 16],
                order_key: 1,
                output_sha256: [2u8; 32],
                skipped_updates: Some(0),
                chain_state: ChainState::Active,
            },
            plan,
        );
        let res = pc_ret.try_reserve(held.charge()).unwrap();
        let handle = PlanRef::new(held);
        pinned.push(handle.clone());
        let _ = pc_ret.install(handle, res);
    }
    let evicted = pc_ret.set_configured(std::iter::empty()).unwrap();
    assert_eq!(evicted, RETIRED_ENTRIES);
    assert!(pc_ret.retired_len() <= RETIRED_ENTRIES);
    // Unlisted plans are IMMEDIATELY invisible to lookup even if still pinned.
    for k in &many_keys {
        assert!(matches!(
            pc_ret.lookup(k),
            Lookup::Miss(MissReason::NotConfigured)
        ));
    }
    drop(pinned);
    while let Some(r) = pc_ret.reclaim_one() {
        pc_ret.credit(r.destroy());
        let _ = pc_ret.sweep_unconfigured();
    }
    assert_eq!(pc_ret.resident_len(), 0);
    assert_eq!(pc_ret.retired_len(), 0);

    // 3. Live DB check: a healthy bystander plan stays held when a second key's
    //    row is missing in Postgres (no blind eviction during dirty retry).
    let db = Db::new();
    let c_good = Chain {
        zid: ZID,
        ..chain()
    };
    let c_missing = Chain {
        zid: ZID + 1,
        ..chain()
    };
    db.chain_of(&c_good, 1, "active");
    insert_output(
        &mut db.su(),
        At {
            chain: &c_good,
            root: 1,
            job: 11,
            order_key: 1,
        },
        &output,
        &serde_json::json!({}),
    );
    let run = Running::start_chains(
        db.connector(),
        vec![c_good.clone(), c_missing.clone()],
        64 * 1024 * 1024,
        None,
        None,
    );
    run.wait("good plan installed", |r| r.n(|s| &s.installs) == 1);
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        matches!(run.cache.lookup(&c_good.key()), Lookup::Hit(_)),
        "healthy bystander plan must not be evicted when sibling key has no row"
    );
    assert!(matches!(
        run.cache.lookup(&c_missing.key()),
        Lookup::Miss(MissReason::NoPlan)
    ));
}

/// Fix-After #4 test: verifies empty allowlist-file startup, immediate warm
/// eviction on file removal WHILE the database is unreachable (offline poll!),
/// and automatic retry of additions that failed while disconnected once the
/// database returns.
#[test]
fn allowlist_file_evicts_while_db_down_retries_failed_adds_and_starts_empty() {
    let db = Db::new();
    let mut su = db.su();
    let zid_a = 801;
    let zid_b = 802;
    let code_a = "2offa";
    let code_b = "2offb";
    for (zid, code) in [(zid_a, code_a), (zid_b, code_b)] {
        su.execute(
            "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation) \
             VALUES($1, $2, true, false) ON CONFLICT DO NOTHING",
            &[&zid, &format!("offline-{code}")],
        )
        .unwrap();
        su.execute(
            "INSERT INTO public.zinvites(zinvite, zid) VALUES($1, $2) ON CONFLICT DO NOTHING",
            &[&code, &zid],
        )
        .unwrap();
    }
    let ca = Chain {
        zid: zid_a,
        ..chain()
    };
    let cb = Chain {
        zid: zid_b,
        ..chain()
    };
    let output = stored_weights_bytes("plan-source/1:1", 10);
    db.chain_of(&ca, 1, "active");
    insert_output(
        &mut su,
        At {
            chain: &ca,
            root: 1,
            job: 11,
            order_key: 1,
        },
        &output,
        &serde_json::json!({}),
    );
    db.chain_of(&cb, 2, "active");
    insert_output(
        &mut su,
        At {
            chain: &cb,
            root: 2,
            job: 12,
            order_key: 1,
        },
        &output,
        &serde_json::json!({}),
    );

    // Local TCP proxy so we can cleanly simulate a full DB outage and reconnect!
    let target = db.reader_url();
    let (prefix, rest) = target.split_once('@').unwrap();
    let (pg_addr, db_name) = rest.split_once('/').unwrap();
    let pg_addr = pg_addr.to_owned();
    let db_name = db_name.to_owned();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let db_up = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let proxy_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let up_flag = Arc::clone(&db_up);
    let stop_flag = Arc::clone(&proxy_stop);
    let active_streams: Arc<std::sync::Mutex<Vec<std::net::TcpStream>>> = Arc::default();
    let streams_ref = Arc::clone(&active_streams);
    listener.set_nonblocking(true).unwrap();
    let _proxy = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut client, _)) => {
                    if !up_flag.load(Ordering::SeqCst) {
                        drop(client);
                        continue;
                    }
                    // macOS/BSD accepted sockets inherit O_NONBLOCK from the listener.
                    let _ = client.set_nonblocking(false);
                    let Ok(mut server) = std::net::TcpStream::connect(&pg_addr) else {
                        drop(client);
                        continue;
                    };
                    let c2 = client.try_clone().unwrap();
                    let s2 = server.try_clone().unwrap();
                    if let Ok(mut g) = streams_ref.lock() {
                        g.push(client.try_clone().unwrap());
                        g.push(server.try_clone().unwrap());
                    }
                    let u1 = Arc::clone(&up_flag);
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut client, &mut server);
                        let _ = u1.load(Ordering::Relaxed);
                    });
                    std::thread::spawn(move || {
                        let mut c2 = c2;
                        let mut s2 = s2;
                        let _ = std::io::copy(&mut s2, &mut c2);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    let proxy_reader_dsn = format!("{prefix}@127.0.0.1:{proxy_port}/{db_name}");
    let file_path = std::env::temp_dir().join(format!(
        "routing_allow_{}.txt",
        uuid::Uuid::new_v4().simple()
    ));
    // 1. EMPTY STARTUP: file starts empty -> loader MUST still start cleanly!
    std::fs::write(&file_path, "\n").unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let lookup_pool = Arc::new(crate::db::Pool::new(
        db.connector_as("postgres"),
        crate::db::Limits {
            size: 2,
            acquire_timeout: Duration::from_secs(2),
            statement_timeout: Duration::from_secs(2),
            max_lifetime: Duration::from_secs(60),
        },
    ));

    let proxy_connector = Connector::from_parts(
        &proxy_reader_dsn,
        &TransportKind::Loopback,
        None,
        APPLICATION_NAME,
    )
    .unwrap();
    let start = crate::routing_weights::start::Start::for_test(
        proxy_connector,
        ENV,
        MATH_ENV,
        64 * 1024 * 1024,
        Some(file_path.clone()),
        |_| Duration::from_millis(300),
        Arc::new(|_| {}),
    );
    struct Cleanup {
        scores: Arc<crate::routing_weights::start::StoredScores>,
        proxy_stop: Arc<std::sync::atomic::AtomicBool>,
        file_path: std::path::PathBuf,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            self.scores.stop();
            self.proxy_stop.store(true, Ordering::SeqCst);
            let _ = std::fs::remove_file(&self.file_path);
        }
    }
    let scores = start.scores();
    let _cleanup = Cleanup {
        scores: Arc::clone(&scores),
        proxy_stop: Arc::clone(&proxy_stop),
        file_path: file_path.clone(),
    };
    rt.block_on(start.run(Arc::clone(&lookup_pool), vec![code_a.into(), code_b.into()]));

    // Wait for loader started with 0 chains (did NOT fall back to env code).
    let t0 = Instant::now();
    while scores.lookup_plan(zid_a).err() == Some("not_started")
        && t0.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(scores.lookup_plan(zid_a).err(), Some("not_configured"));

    // 2. Add code_a to file -> resolves and loads plan A!
    std::fs::write(&file_path, format!("{code_a}\n")).unwrap();
    let t1 = Instant::now();
    while scores.lookup_plan(zid_a).is_err() && t1.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        scores.lookup_plan(zid_a).is_ok(),
        "plan A must load after adding to file"
    );

    // 3. Simulate DB outage (cut proxy!) -> remove code_a and add code_b WHILE DB IS DOWN!
    db_up.store(false, Ordering::SeqCst);
    if let Ok(mut g) = active_streams.lock() {
        for s in g.drain(..) {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }
    std::thread::sleep(Duration::from_millis(150));
    std::fs::remove_file(&file_path).unwrap();

    // code_a MUST evict from RAM within 2 s EVEN WHILE DB IS COMPLETELY DOWN!
    let t2 = Instant::now();
    while scores.lookup_plan(zid_a).is_ok() && t2.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        scores.lookup_plan(zid_a).err(),
        Some("not_configured"),
        "unreadable filter must evict from warm RAM even while DB is down"
    );
    std::fs::write(&file_path, format!("{code_b}\n")).unwrap();
    assert_eq!(scores.lookup_plan(zid_b).err(), Some("not_configured"));

    // 4. Restore DB -> failed addition (code_b) was NOT forgotten; loads automatically!
    db_up.store(true, Ordering::SeqCst);
    let t3 = Instant::now();
    while scores.lookup_plan(zid_b).is_err() && t3.elapsed() < Duration::from_secs(6) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        scores.lookup_plan(zid_b).is_ok(),
        "addition made while DB was down must resolve and load automatically on reconnect"
    );

    drop(_cleanup);
    std::thread::sleep(Duration::from_millis(650));
}

/// Test 12: verifies that when a worker commits a new publication (or clears
/// a head pointer to NULL) WITHOUT sending any NOTIFY, a connected warm loader
/// converges automatically via periodic metadata-only reconciliation and
/// evicts a missing row from RAM.
#[test]
fn loader_converges_without_notify_and_evicts_missing_row() {
    let db = Db::new();
    let c = chain();
    db.chain(1, "active");
    db.result(1, 1, 1);

    let run = Running::start(&db, None);
    run.wait("initial tick 1", |r| r.held().map(|h| h.0) == Some(1));

    // Commit tick 2 WITHOUT sending any NOTIFY!
    db.result(1, 2, 2);
    run.wait("reconcile to tick 2 without NOTIFY", |r| {
        r.held().map(|h| h.0) == Some(2)
    });

    // Clear published_job_id -> NULL (row disappears from math_routing_weights)
    // WITHOUT sending any NOTIFY -> authoritative reconcile evicts held plan!
    let mut su = db.su();
    su.execute(
        "UPDATE public.math_routing_heads SET published_job_id = NULL, revision = revision + 1 \
         WHERE env = $1 AND zid = $2 AND chain_key = $3",
        &[&ENV, &c.zid, &c.key().chain_key.to_hex()],
    )
    .unwrap();
    run.wait("evict missing row from RAM", |r| r.held().is_none());
}

/// Fix-After (Freshness + Fresh-box rebuild):
///   1. A direct empty read (triggered by NOTIFY after published_job_id -> NULL)
///      evicts the previously held plan IMMEDIATELY (without waiting for the
///      500 ms periodic reconcile).
///   2. A fresh-box `Start` initialized purely from deployment configuration
///      (static code list) and PostgreSQL alone (zero local files/state) warms
///      only listed conversations and drops removed ones on replacement.
#[test]
fn direct_empty_read_evicts_immediately_and_fresh_box_rebuilds_from_postgres() {
    let db = Db::new();
    let c = chain();
    db.chain(1, "active");
    db.result(1, 1, 1);

    let run = Running::start(&db, None);
    run.wait("initial tick 1", |r| r.held().map(|h| h.0) == Some(1));

    // Clear published_job_id -> NULL and send NOTIFY so direct read_once fires immediately!
    let mut su = db.su();
    su.execute(
        "UPDATE public.math_routing_heads SET published_job_id = NULL, revision = revision + 1 \
         WHERE env = $1 AND zid = $2 AND chain_key = $3",
        &[&ENV, &c.zid, &c.key().chain_key.to_hex()],
    )
    .unwrap();
    db.notify();
    run.wait("direct empty read evicts immediately", |r| {
        r.held().is_none()
    });
    drop(run);

    let c2 = Chain {
        zid: c.zid + 1,
        math_env: c.math_env.clone(),
        rule_digest: c.rule_digest,
    };
    su.batch_execute(&format!(
        "INSERT INTO public.users DEFAULT VALUES; \
         INSERT INTO public.conversations(zid, owner, topic) SELECT {}, max(uid), 'c1' FROM public.users ON CONFLICT DO NOTHING; \
         INSERT INTO public.conversations(zid, owner, topic) SELECT {}, max(uid), 'c2' FROM public.users ON CONFLICT DO NOTHING; \
         INSERT INTO public.zinvites(zinvite, zid) VALUES('2code1', {}), ('2code2', {}) ON CONFLICT DO NOTHING;",
        c.zid, c2.zid, c.zid, c2.zid
    ))
    .unwrap();
    db.result(1, 2, 2);
    db.chain_of(&c2, 10, "active");
    insert_output(
        &mut su,
        At {
            chain: &c2,
            root: 10,
            job: 10,
            order_key: 3,
        },
        &stored_weights_bytes("plan-source/1:3", 25),
        &serde_json::json!({"skipped_updates": 0}),
    );

    let rt = tokio::runtime::Runtime::new().unwrap();
    let start_a = crate::routing_weights::start::Start::for_test(
        db.connector(),
        ENV,
        &c.math_env,
        64 * 1024 * 1024,
        None,
        |_| Duration::from_millis(25),
        Arc::new(|_| {}),
    );
    let scores_a = start_a.scores();
    let iso_pool_a = crate::db::Pool::new(
        db.connector_as("postgres"),
        crate::db::Limits {
            size: 1,
            acquire_timeout: Duration::from_secs(1),
            statement_timeout: Duration::from_secs(5),
            max_lifetime: Duration::from_secs(60),
        },
    );
    rt.block_on(start_a.run(iso_pool_a, vec!["2code1".into(), "2code2".into()]));
    let deadline = Instant::now() + Duration::from_secs(10);
    while scores_a.lookup_plan(c.zid).is_err() || scores_a.lookup_plan(c2.zid).is_err() {
        assert!(
            Instant::now() < deadline,
            "fresh box A did not warm conv 1 & 2 from Postgres"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    scores_a.stop();
    std::thread::sleep(Duration::from_millis(250));

    let start_b = crate::routing_weights::start::Start::for_test(
        db.connector(),
        ENV,
        &c.math_env,
        64 * 1024 * 1024,
        None,
        |_| Duration::from_millis(25),
        Arc::new(|_| {}),
    );
    let scores_b = start_b.scores();
    let iso_pool_b = crate::db::Pool::new(
        db.connector_as("postgres"),
        crate::db::Limits {
            size: 1,
            acquire_timeout: Duration::from_secs(1),
            statement_timeout: Duration::from_secs(5),
            max_lifetime: Duration::from_secs(60),
        },
    );
    rt.block_on(start_b.run(iso_pool_b, vec!["2code1".into()]));
    let deadline2 = Instant::now() + Duration::from_secs(10);
    while scores_b.lookup_plan(c.zid).is_err() {
        assert!(
            Instant::now() < deadline2,
            "fresh box B did not warm conv 1 from Postgres"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        scores_b.lookup_plan(c2.zid).is_err(),
        "removed conv 2 must not be served on fresh replacement box B"
    );
    scores_b.stop();
    std::thread::sleep(Duration::from_millis(250));
}
