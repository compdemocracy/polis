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

pub(crate) const ENV: &str = "test";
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
        db.su()
            .batch_execute(&format!(
                "CREATE ROLE {r} LOGIN; GRANT polis_routing_latest_reader TO {r};",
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

    fn url(&self, user: &str) -> String {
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
    insert_output(
        su,
        at,
        &output,
        &serde_json::json!({"math_tick": order_key, "skipped_updates": 2}),
    );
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
    su.execute(
        "INSERT INTO public.math_routing_latest(env,zid,chain_key,job_id,root_job_id,order_key) \
         VALUES($1,$2,$3,$4::text::uuid,$5::text::uuid,$6) \
         ON CONFLICT (env,zid,chain_key) DO UPDATE \
           SET job_id=EXCLUDED.job_id, root_job_id=EXCLUDED.root_job_id, \
               order_key=EXCLUDED.order_key, updated_at=clock_timestamp() \
           WHERE public.math_routing_latest.order_key < EXCLUDED.order_key",
        &[&ENV, &chain.zid, &key, &uuid(job), &uuid(root), &order_key],
    )
    .unwrap();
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
    db.result(2, 20, 11);
    db.result(2, 21, 12);
    let run = Running::start(&db, None);
    run.wait("the first read", |r| r.n(|s| &s.reads) >= 1);
    run.wait("a plan", |r| r.held().is_some());
    assert_eq!(run.held(), Some((12, job_bytes(21), ChainState::Active)));
    assert_eq!(run.n(|s| &s.reads), 1);
    assert_eq!(run.n(|s| &s.refused), 0);
    let _ = key();
}

#[test]
fn stored_weights_hold_only_integer_vote_times_with_their_tick() {
    use serde_json::json;
    let db = Db::new();
    let cases = [
        (json!({"last_vote_timestamp": 0}), Some(0)),
        (json!({"last_vote_timestamp": i64::MIN}), Some(i64::MIN)),
        (json!({"last_vote_timestamp": i64::MAX}), Some(i64::MAX)),
        (json!({}), None),
        (json!({"last_vote_timestamp": null}), None),
        (json!({"last_vote_timestamp": "7"}), None),
        (json!({"last_vote_timestamp": 7.5}), None),
        (json!({"last_vote_timestamp": u64::MAX}), None),
    ];
    let mut chains = Vec::new();
    let mut su = db.su();
    let output = stored_weights_bytes("plan-source/1:time", 2);
    for (n, (mut facts, _)) in (1u8..).zip(cases.iter().cloned()) {
        let chain = Chain {
            zid: ZID + i32::from(n),
            ..chain()
        };
        db.chain_of(&chain, n, "active");
        facts["math_tick"] = json!(0);
        insert_output(
            &mut su,
            At {
                chain: &chain,
                root: n,
                job: 100 + n,
                order_key: i64::from(n),
            },
            &output,
            &facts,
        );
        chains.push(chain);
    }
    let run = Running::start_chains(db.connector(), chains.clone(), 64 * 1024 * 1024, None, None);
    run.wait("all results", |r| !r.cache.is_stale());
    for (chain, (facts, expected)) in chains.iter().zip(cases) {
        let Lookup::Hit(plan) = run.cache.locked().unwrap().lookup(&chain.key()) else {
            panic!("missing result for {facts}");
        };
        assert_eq!(plan.update().math_tick, Some(0));
        assert_eq!(
            plan.math_update(),
            expected.map(|time| (0, time)),
            "{facts}"
        );
    }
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
    let reset_output = stored_weights_bytes("plan-source/1:reset-2", 25);
    insert_output(
        &mut db.su(),
        At {
            chain: &chain(),
            root: 2,
            job: 20,
            order_key: 51,
        },
        &reset_output,
        &serde_json::json!({"math_tick": 2, "skipped_updates": 0}),
    );
    db.notify();
    run.wait("the new chain's plan", |r| {
        r.held().map(|h| h.0) == Some(51)
    });
    assert_eq!(run.held(), Some((51, job_bytes(20), ChainState::Active)));
    assert_eq!(run.drew_from(), (51, Some(0), ChainState::Active));
}

/// Inactive chains (cold stopped OR same-job active -> stopped transition) are
/// withdrawn immediately so web boxes fall back to today's draw.
#[test]
fn stopped_chain_is_withdrawn() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 7);
    let run = Running::start(&db, None);
    run.wait("active plan loaded", |r| r.held().map(|h| h.0) == Some(7));
    // Same-job state change: active -> stopped must evict immediately.
    db.set_state(1, "stopped");
    db.notify();
    run.wait("same-job stopped chain withdrawn", |r| r.held().is_none());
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
        c.query(
            "SELECT count(*) FROM public.math_routing_weights_latest",
            &[]
        )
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
            "CREATE ROLE {w} LOGIN; GRANT polis_routing_latest_reader TO {w}; {}",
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
            1 => serde_json::json!({"math_tick": n, "skipped_updates": 4}),
            2 => serde_json::json!({"math_tick": n}),
            3 => serde_json::json!({"math_tick": n, "skipped_updates": "4"}),
            4 => serde_json::json!({"math_tick": n, "skipped_updates": -1}),
            _ => serde_json::json!({"math_tick": n, "skipped_updates": 1.5}),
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
        insert_output(
            &mut db.su(),
            at,
            &output,
            &serde_json::json!({"math_tick": 1}),
        );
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
        insert_output(
            &mut db.su(),
            at,
            &output,
            &serde_json::json!({"math_tick": 1}),
        );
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

/// Cache starts unavailable (`deadline_ns == 0`) until a complete pass finishes; pausing the
/// first real read AFTER batch install (via the log callback, before the pass
/// finishes) must expose NOTHING until the full pass completes within budget.
#[test]
fn first_pass_starts_unavailable_and_stalled_first_pass_exposes_nothing() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 5);
    let c = chain();
    let cache = Arc::new(RoutingWeightsCache::new(16 * 1024 * 1024, [c.key()]).unwrap());
    assert!(cache.is_stale(), "fresh cache must start unavailable");
    assert!(matches!(cache.lookup(&c.key()), Lookup::Miss(_)));

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let sink: LogSink = Arc::new(move |line: &str| {
        if line.contains("\"event\":\"routing_weights_load\"")
            && line.contains("\"trigger\":\"connect\"")
            && let Some(rx) = release_rx.lock().unwrap().take()
        {
            let _ = entered_tx.send(());
            let _ = rx.recv_timeout(Duration::from_secs(10));
        }
    });
    let loader = Loader::new(db.connector(), ENV.into(), [c.clone()], Arc::clone(&cache))
        .with_backoff(|_| Duration::from_millis(50))
        .with_max_stale(Duration::from_secs(5))
        .with_reconcile_interval(Duration::from_secs(10))
        .with_log(sink);
    let stop = loader.stop_flag();
    let handle = spawn(loader).unwrap();

    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("first pass reached load log callback after installing rows");
    // Stalled before pass completion: MUST stay UNAVAILABLE!
    assert!(
        cache.is_stale(),
        "stalled first pass must remain unavailable"
    );
    assert!(
        matches!(cache.lookup(&c.key()), Lookup::Miss(_)),
        "partial cold install must never be exposed before first pass finishes"
    );
    let _ = release_tx.send(());
    let until = Instant::now() + Duration::from_secs(5);
    while matches!(cache.lookup(&c.key()), Lookup::Miss(_)) {
        assert!(
            Instant::now() < until,
            "timed out waiting for completed first pass"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}

/// Failed first pass (revoked SELECT on the view) stays strictly UNAVAILABLE.
#[test]
fn failed_first_pass_stays_unavailable() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 5);
    let broken_role = format!("routing_broken_{}", std::process::id());
    db.su()
        .batch_execute(&format!(
            "DROP ROLE IF EXISTS {broken_role}; CREATE ROLE {broken_role} LOGIN;"
        ))
        .unwrap();
    let c = chain();
    let cache = Arc::new(RoutingWeightsCache::new(16 * 1024 * 1024, [c.key()]).unwrap());
    let loader = Loader::new(
        db.connector_as(&broken_role),
        ENV.into(),
        [c.clone()],
        Arc::clone(&cache),
    )
    .with_backoff(|_| Duration::from_millis(50))
    .with_max_stale(Duration::from_secs(5));
    let stats = loader.stats();
    let stop = loader.stop_flag();
    let handle = spawn(loader).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while stats.failures.load(Ordering::Relaxed) < 1 {
        assert!(
            Instant::now() < until,
            "timed out waiting for first-pass failure"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(cache.is_stale());
    assert!(matches!(cache.lookup(&c.key()), Lookup::Miss(_)));
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
    let _ = db
        .su()
        .batch_execute(&format!("DROP ROLE IF EXISTS {broken_role}"));
}

/// Over-budget first pass (elapsed >= max_stale before completing) refuses to
/// arm the deadline, evicts partially installed plans, and stays UNAVAILABLE.
#[test]
fn over_budget_first_pass_exposes_nothing() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 5);
    let c = chain();
    let cache = Arc::new(RoutingWeightsCache::new(16 * 1024 * 1024, [c.key()]).unwrap());
    let delayed = Arc::new(AtomicBool::new(false));
    let delayed_cb = Arc::clone(&delayed);
    let sink: LogSink = Arc::new(move |line: &str| {
        if line.contains("\"event\":\"routing_weights_load\"")
            && line.contains("\"trigger\":\"connect\"")
            && !delayed_cb.swap(true, Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(350));
        }
    });
    let loader = Loader::new(db.connector(), ENV.into(), [c.clone()], Arc::clone(&cache))
        .with_backoff(|_| Duration::from_secs(60))
        .with_max_stale(Duration::from_millis(200))
        .with_reconcile_interval(Duration::from_secs(10))
        .with_log(sink);
    let stats = loader.stats();
    let stop = loader.stop_flag();
    let handle = spawn(loader).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while stats.failures.load(Ordering::Relaxed) < 1 {
        assert!(
            Instant::now() < until,
            "timed out waiting for over-budget pass rejection"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        cache.is_stale(),
        "over-budget first pass must stay unavailable"
    );
    assert!(matches!(cache.lookup(&c.key()), Lookup::Miss(_)));
    assert!(
        cache.held_meta(&c.key()).unwrap().is_none(),
        "partially installed rows from an over-budget first pass must be evicted"
    );
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}

/// Monotonic verification deadline expires cached plans even while connected,
/// lets any already-held `PlanRef` finish cleanly, and recovers on periodic
/// reconciliation without requiring a notice.
#[test]
fn connected_monotonic_deadline_expires_warm_plan_and_reconcile_recovers() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 5);
    let c = chain();
    let cache = Arc::new(RoutingWeightsCache::new(16 * 1024 * 1024, [c.key()]).unwrap());
    let loader = Loader::new(db.connector(), ENV.into(), [c.clone()], Arc::clone(&cache))
        .with_backoff(|_| Duration::from_millis(50))
        .with_max_stale(Duration::from_secs(1))
        .with_reconcile_interval(Duration::from_secs(3));
    let stats = loader.stats();
    let stop = loader.stop_flag();
    let handle = spawn(loader).unwrap();

    let until = Instant::now() + Duration::from_secs(5);
    let held_before = loop {
        if let Lookup::Hit(p) = cache.lookup(&c.key()) {
            break p;
        }
        assert!(Instant::now() < until, "timed out waiting for initial plan");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(held_before.update().order_key, 5);

    // Silent update (no NOTIFY) while connected.
    db.result(1, 11, 6);
    std::thread::sleep(Duration::from_millis(1300));

    // Past max_stale while connected: new lookup misses, held PlanRef still draws!
    assert!(cache.is_stale());
    assert!(matches!(cache.lookup(&c.key()), Lookup::Miss(_)));
    assert!(held_before.plan().draw(&[1, 2, 3], 0.5).is_ok());
    assert_eq!(stats.connects.load(Ordering::Relaxed), 1);

    // Periodic reconciliation refreshes without any notice and restores tick 6.
    let rec_until = Instant::now() + Duration::from_secs(6);
    loop {
        if let Lookup::Hit(p) = cache.lookup(&c.key())
            && p.update().order_key == 6
        {
            break;
        }
        assert!(
            Instant::now() < rec_until,
            "timed out waiting for reconcile recovery"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}
