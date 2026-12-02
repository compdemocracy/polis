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
use super::load::{APPLICATION_NAME, Chain, Hooks, Loader, LogSink, Stage, Stats, spawn};
use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{Lookup, WeightsKey};
use polis_routing_draw::chain::{ChainState, NOTIFY_CHANNEL, Notice};
use postgres::{Client, NoTls};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ENV: &str = "test";
const MATH_ENV: &str = "prod";
const ZID: i32 = 4242;

static MIGRATED: Mutex<()> = Mutex::new(());

struct Db {
    _exclusive: std::sync::MutexGuard<'static, ()>,
    admin: postgres::Config,
    name: String,
    app: String,
    reader: String,
    wide: String,
}

impl Db {
    fn new() -> Self {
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
    fn su(&self) -> Client {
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

    /// The loader's connector: the reader login, over loopback.
    fn connector(&self) -> Connector {
        self.connector_as(&self.reader)
    }

    /// A loader connector for `user`, over loopback.
    fn connector_as(&self, user: &str) -> Connector {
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
        let key = chain().key().chain_key.to_hex();
        let mut su = self.su();
        su.batch_execute("SET session_replication_role = replica")
            .unwrap();
        su.execute(
            "INSERT INTO public.math_job_chains(env,root_job_id,zid,kind,chain_key,state) \
             VALUES($1,$2::text::uuid,$3,'routing_weights',$4,$5)",
            &[&ENV, &uuid(root), &ZID, &key, &state],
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
    let key = chain().key().chain_key.to_hex();
    let output = stored_weights_bytes(&format!("plan-source/1:{order_key}"), 25);
    su.batch_execute("SET session_replication_role = replica")
        .unwrap();
    su.execute(
        "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,output,output_sha256) \
         VALUES($1,$2::text::uuid,$3,$4::text::uuid,$5,$6,repeat('c',64),$7,encode(sha256($7),'hex'))",
        &[&ENV, &uuid(job), &ZID, &uuid(root), &key, &order_key, &output],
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
        let key = chain().key();
        let cache = Arc::new(RoutingWeightsCache::new(64 * 1024 * 1024, [key]).unwrap());
        let mut loader =
            Loader::new(connector, ENV.into(), [chain()], Arc::clone(&cache)).with_backoff(quick);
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

/// A login that can read the votes table is not the reader role: the loader
/// logs it, ends the session before it listens, and never holds a plan.
#[test]
fn a_login_that_can_read_votes_never_installs_a_plan() {
    let db = Db::new();
    db.chain(1, "active");
    db.result(1, 10, 1);
    db.su()
        .batch_execute(&format!(
            "CREATE ROLE {w} LOGIN; GRANT polis_routing_reader TO {w}; \
             GRANT SELECT ON public.votes TO {w};",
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
    let lines = lines.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("\"event\":\"routing_weights_login_too_wide\"")),
        "{lines:?}"
    );
    // The reader login, on the same database, loads the same result.
    let reader = Running::start(&db, None);
    reader.wait("the plan", |r| r.held().is_some());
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
