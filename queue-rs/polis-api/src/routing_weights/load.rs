//! The loader: stored routing weights read through migration 000061's view
//! (`math_routing_weights_latest`) on the loader's own single connection, and held
//! in the cache.
//!
//! - **Its own thread and its own connection.** `spawn` runs the loader on
//!   one OS thread of its own (never a tokio worker). It holds at most one
//!   connection, opened from its own setting
//!   (`POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`, a login granted only
//!   `polis_routing_latest_reader`; absent, the loader does not start), shared with
//!   no pool a vote, a comment or a next-comment request uses.
//! - **Connect, notices and reconciliation.** On every
//!   connect the loader first `LISTEN`s on the routing-weights channel, then
//!   reads every configured chain once, in one statement; so a result that
//!   lands between the two is either read or notified. Afterwards a
//!   notification for a configured chain is a hint to read that chain once,
//!   with the same statement; at most one read per chain is pending at a
//!   time, so a flood costs one read per chain. Periodic metadata checks
//!   recover missed notices. No request triggers a read.
//! - **Autocommit, bounded, no retry loop.** The connection never opens a
//!   transaction (a listener inside one would keep the notification queue
//!   from being cleaned up), sets TCP keepalives (so a connection that died
//!   without a reset is noticed and reopened; the keepalive decides only
//!   when a dead connection is noticed), and bounds every statement
//!   (`STATEMENT_TIMEOUT`, and a deadline above it). A failed statement or a
//!   lost connection drops the connection; the next connect waits the named
//!   backoff after a failed read (`retry_delay_ns`, 30 s doubling to 30
//!   minutes). A missed verification deadline makes lookups miss.
//! - **Read, check, hold.** The statement returns, per chain, the newest
//!   result among the chains of that key (the active chain's first, else the
//!   newest stopped or superseded chain's), and its output only when it is
//!   no longer than the configured reader accepts. The output's
//!   SHA-256 is checked, the stored plan read with the draw crate's reader
//!   (`StoredPlan::read` or `HeldPlan::read_pair`), and its rule checked against the chain's
//!   configured rule. A stored-weights/1 vote reply also needs the result's
//!   math tick and last vote timestamp to match the post-commit read.
//! - **Its own login, and nothing wider.** The connection logs in with the
//!   loader's own password file (`POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE`;
//!   absent, the DSN's own password), never the API's. On every connect,
//!   before it listens, it asks the server whether its session can select
//!   from anything in schema `public` but the one view, the list of
//!   migrations applied (which every login can read) and the relations that
//!   belong to an installed extension; if it can, the login is wider than the
//!   reader role, and the loader logs it (naming one such relation), counts it
//!   and ends the session without reading anything. The session's search path
//!   is `pg_catalog` alone, so no role's own setting puts another function in
//!   the question's place.
//! - **Reserve before work.** Each read reserves, before it runs, its rows
//!   at their largest and one plan's read at its peak
//!   (`MAX_READ_PEAK_BYTES`), and keeps both until every row is gone; each
//!   plan read is then held on a reservation of its own charge. A plan that
//!   found no room beside the others' rows is read again alone once they are
//!   gone.
//! - **One log line per connect, per failed session, per read, and per
//!   configured chain with no stored weights**, as JSON on standard error:
//!   internal ids and counts, never a participant, a comment or a weight.
//!
//! What it never does: read `math_main` or any math result, parse a
//! projection, compute or build a plan, read a vote or note anything for a
//! request.

use super::cache::{HeldMeta, PlanRef, Poisoned, RoutingWeightsCache};
#[cfg(all(test, feature = "db-tests"))]
#[path = "pair_load_tests.rs"]
mod pair_load_tests;
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{HeldPlan, Refused, StatedUpdate, WeightsKey, retry_delay_ns};
use polis_routing_draw::chain::{ChainKey, ChainState, NOTIFY_CHANNEL, Notice, routing_chain_key};
use polis_routing_draw::{
    DivisiveGicParams, MAX_PREFETCH_BYTES, MAX_READ_PEAK_BYTES, MAX_STORED_BYTES, ParamSet,
    SourceId, StoredPlan, rule_text_digest,
};
use postgres::Client;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// The loader's own database setting; absent or empty, it does not start.
pub(crate) const ENV_DATABASE_URL: &str = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL";
/// The loader's own password file; absent, the DSN's own password. Never
/// the API's password file.
pub(crate) const ENV_PASSWORD_FILE: &str = "POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE";
/// The cache's byte budget (default `DEFAULT_CACHE_BYTES`, 256 MiB).
pub(crate) const ENV_CACHE_BYTES: &str = "POLIS_API_ROUTING_PLAN_CACHE_BYTES";
/// Maximum seconds cached plans may remain valid after the start of a complete
/// read or reconciliation pass (default 60, range 1..=3600).
pub(crate) const ENV_MAX_STALE_SECS: &str = "POLIS_API_ROUTING_MAX_STALE_SECS";
/// Default verification bound (60 seconds).
pub(crate) const DEFAULT_MAX_STALE: Duration = Duration::from_secs(60);
/// Default interval between periodic metadata-only reconciliation passes so a
/// missed notice never strands a box.
pub(crate) const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
/// Upper bound on refused-refresh retries dispatched per `WAIT_SLICE`.
const MAX_DIRTY_RETRIES_PER_SLICE: usize = 4;
/// Maximum retry delay for a transiently refused cache refresh.
const MAX_DIRTY_BACKOFF: Duration = Duration::from_secs(30);
/// The name the loader's connection gives the database.
pub(crate) const APPLICATION_NAME: &str = "polis-api-routing-weights/1";
/// `statement_timeout` on the loader's connection.
pub(crate) const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);
/// A connection's setup (TCP, TLS, authentication, session settings).
pub(crate) const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Any one exchange with the server: the statement timeout and a second.
pub(crate) const IO_TIMEOUT: Duration = Duration::from_secs(6);
/// How long one wait for a notification lasts before the loader looks at
/// its stop flag and its connection again. It decides nothing about which
/// weights serve.
pub(crate) const WAIT_SLICE: Duration = Duration::from_millis(500);
/// Reserved per row beside the output: the row's other columns and the
/// driver's framing.
pub(crate) const ROW_OVERHEAD: u64 = 4096;
/// Reserved for the connection's own buffers while it is open.
pub(crate) const CONNECTION_FIXED: u64 = 64 * 1024;

/// The session's settings before anything is asked. The search path is the
/// system catalog alone: a role default cannot put a function, an operator or
/// a relation of its own before the system's in any statement here, and the
/// one relation read is named with its schema.
fn session_settings() -> String {
    format!(
        "SET search_path = pg_catalog; SET jit = off; \
         SET default_transaction_read_only = on; \
         SET statement_timeout = {ms}; SET lock_timeout = 1000; \
         SET idle_in_transaction_session_timeout = {ms}; \
         SET application_name = '{APPLICATION_NAME}'",
        ms = STATEMENT_TIMEOUT.as_millis(),
    )
}

/// The first relation in schema `public` that this session can select from
/// (the whole relation or any column) and the reader role should not: a
/// table, view, materialized view, partitioned or foreign table. Two are left
/// out by name: the view the loader reads, and `migrations`, the list of
/// migrations applied, which the migration runner grants to every login
/// (`polis-migrate`). The relations that belong to an installed extension
/// (`pg_stat_statements` and postgis grant theirs to every login) are left out
/// by that membership, never by name, so a relation a person made is asked
/// about whatever it is called. No row means the login is the reader role's
/// and no wider. Reads only the catalog, by privilege; the relation itself is
/// never read.
pub(crate) const WIDE_LOGIN_STATEMENT: &str = "\
SELECT c.relname::pg_catalog.text FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = 'public' AND c.relkind IN ('r','v','m','p','f') \
AND c.relname NOT IN ('math_routing_weights','math_routing_weights_latest','migrations') \
AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid \
AND d.deptype = 'e') \
AND pg_catalog.has_any_column_privilege(c.oid, 'SELECT') ORDER BY c.relname LIMIT 1";

/// Bounded metadata-only reconciliation statement by primary key through
/// `public.math_routing_weights_latest` (migration 000061).
pub(crate) const CHECK_STATEMENT: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, uuid_send(r.job_id) AS job_id, r.order_key::int8 AS order_key, \
 r.output_sha256, r.chain_state, \
 CASE WHEN jsonb_typeof(r.facts->'math_tick') = 'number' \
 THEN left(r.facts->>'math_tick', 20) END AS math_tick, \
 CASE WHEN jsonb_typeof(r.facts->'plan_source') = 'string' \
 THEN left(r.facts->>'plan_source', 65) END AS plan_source \
FROM want w CROSS JOIN LATERAL ( \
 SELECT v.job_id, v.order_key, v.output_sha256, v.chain_state, v.facts \
 FROM public.math_routing_weights_latest v \
 WHERE v.env = $1::text AND v.zid = w.zid AND v.chain_key = w.chain_key \
 LIMIT 1) r";

/// Direct primary-key read through `public.math_routing_weights_latest`
/// (migration 000061), enforcing exact alignment across all key columns so any
/// mismatch returns a clean miss. The vote time gets one character beyond
/// the longest signed i64 so truncation cannot turn overflow into a match.
pub(crate) const READ_STATEMENT: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, uuid_send(r.job_id) AS job_id, uuid_send(r.root_job_id) AS root_job_id, \
 r.order_key::int8 AS order_key, r.output_sha256, r.chain_state, \
 CASE WHEN jsonb_typeof(r.facts->'math_tick') = 'number' \
 THEN left(r.facts->>'math_tick', 20) END AS math_tick, \
 CASE WHEN jsonb_typeof(r.facts->'last_vote_timestamp') = 'number' \
 THEN left(r.facts->>'last_vote_timestamp', 21) END AS last_vote_timestamp, \
 CASE WHEN jsonb_typeof(r.facts->'skipped_updates') = 'number' \
 THEN left(r.facts->>'skipped_updates', 20) END AS skipped_updates, \
 CASE WHEN jsonb_typeof(r.facts->'plan_source') = 'string' \
 THEN left(r.facts->>'plan_source', 65) END AS plan_source, \
 octet_length(r.output)::int8 AS output_len, \
 CASE WHEN octet_length(r.output) <= $4::int4 THEN r.output END AS output \
FROM want w CROSS JOIN LATERAL ( \
 SELECT v.job_id, v.root_job_id, v.order_key, v.output_sha256, v.chain_state, v.facts, v.output \
 FROM public.math_routing_weights_latest v \
 WHERE v.env = $1::text AND v.zid = w.zid AND v.chain_key = w.chain_key \
 LIMIT 1) r";

pub(super) fn stored_weights_digest() -> [u8; 32] {
    static DIGEST: OnceLock<[u8; 32]> = OnceLock::new();
    *DIGEST.get_or_init(|| rule_text_digest(&ParamSet::StoredWeights1.to_plain()))
}

/// One configured chain: a conversation, the served math label and the
/// rule's digest (the SHA-256 of its canonical text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chain {
    pub(crate) zid: i32,
    pub(crate) math_env: String,
    pub(crate) rule_digest: [u8; 32],
}

impl Chain {
    pub(crate) fn key(&self) -> WeightsKey {
        WeightsKey {
            zid: self.zid,
            chain_key: routing_chain_key(self.zid, &self.math_env, &self.rule_digest),
        }
    }
}

/// What the loader's two settings say: its database URL (absent, it does
/// not start) and the cache's byte budget.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) database_url: String,
    pub(crate) password_file: Option<PathBuf>,
    pub(crate) cache_bytes: u64,
}

impl Settings {
    /// Reads the two settings through `get`. `Ok(None)` when the database
    /// URL is absent or empty: the loader does not start. It never falls
    /// back to any other database setting.
    pub(crate) fn from(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Self>> {
        let Some(database_url) = get(ENV_DATABASE_URL).filter(|v| !v.trim().is_empty()) else {
            return Ok(None);
        };
        let cache_bytes = match get(ENV_CACHE_BYTES).filter(|v| !v.trim().is_empty()) {
            None => polis_routing_draw::cache::DEFAULT_CACHE_BYTES,
            Some(v) => v
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("{ENV_CACHE_BYTES} is not a byte count"))?,
        };
        let password_file = get(ENV_PASSWORD_FILE)
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from);
        Ok(Some(Self {
            database_url,
            password_file,
            cache_bytes,
        }))
    }

    /// The loader's own connector, under polis-api's transport settings and
    /// with its own password file, never the API's.
    pub(crate) fn connector(&self) -> anyhow::Result<Connector> {
        crate::config::connector_for_dsn_with_password(
            &self.database_url,
            APPLICATION_NAME,
            self.password_file.clone(),
        )
    }
}

/// What the loader did, counted; evidence only, never a decision.
#[derive(Debug, Default)]
pub(crate) struct Stats {
    // The last reason a plan could not be installed. Only the loader
    // writes it. A live reply reads it only after an unsuccessful lookup.
    pub(super) pair: OnceLock<BTreeMap<i32, AtomicU8>>,
    pub(super) stored: OnceLock<BTreeMap<i32, AtomicU8>>,
    pub(crate) different_rule_or_label: AtomicU64,
    pub(crate) diagnostic_failures: AtomicU64,
    pub(crate) connects: AtomicU64,
    pub(crate) failures: AtomicU64,
    pub(crate) listens: AtomicU64,
    pub(crate) reads: AtomicU64,
    pub(crate) notices: AtomicU64,
    pub(crate) installs: AtomicU64,
    pub(crate) refused: AtomicU64,
    pub(crate) backend: AtomicU64,
    /// Configured chains a read found no stored weights for.
    pub(crate) without_weights: AtomicU64,
    /// Sessions ended because the login could read a participation table.
    pub(crate) wide_login: AtomicU64,
}

/// Where the loader's log lines go: standard error in production.
pub(crate) type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

pub(crate) fn to_stderr(line: &str) {
    eprintln!("{line}");
}

/// Where the loader is, for a test to act between two steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Listening,
    ReadAll,
    Waiting,
}

/// Called at each stage on the loader's thread; production passes none.
pub(crate) trait Hooks: Send {
    fn at(&mut self, _stage: Stage, _backend: i32) {}
    fn diagnostic_statement(&self) -> &'static str {
        "SELECT w.zid, EXISTS (SELECT 1 FROM public.math_routing_weights_latest v
             WHERE v.env=$1 AND v.zid=w.zid AND v.chain_key<>w.chain_key) AS other
             FROM unnest($2::int4[], $3::text[]) AS w(zid,chain_key)"
    }
}

pub(crate) struct NoHooks;
impl Hooks for NoHooks {}

/// Why one session ended.
#[derive(Debug)]
pub(crate) enum Ended {
    Stopped,
    /// With a word for what failed, for the log line: never the server's or
    /// the driver's text, which can quote the connection's settings.
    Database(String),
    Poisoned,
}

impl From<postgres::Error> for Ended {
    fn from(e: postgres::Error) -> Self {
        // A refused login and a refused statement carry the server's code;
        // anything else is the connection itself.
        Ended::Database(match e.code() {
            Some(code) => format!("sqlstate_{}", code.code()),
            None => "connection".into(),
        })
    }
}

impl From<Poisoned> for Ended {
    fn from(_: Poisoned) -> Self {
        Ended::Poisoned
    }
}

struct DirtyRetry {
    failures: u32,
    next_at: Instant,
}

/// The loader.
pub(crate) struct Loader {
    pair: Option<DivisiveGicParams>,
    connector: Connector,
    env: String,
    chains: BTreeMap<WeightsKey, Chain>,
    cache: Arc<RoutingWeightsCache>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    hooks: Box<dyn Hooks>,
    backoff: fn(u32) -> Duration,
    reconcile_interval: Duration,
    max_stale: Duration,
    last_verified: Option<Instant>,
    log: LogSink,
    dirty: BTreeMap<WeightsKey, DirtyRetry>,
    refused_meta: BTreeMap<WeightsKey, HeldMeta>,
}

/// The named backoff after a failed read, with this process's jitter.
pub(crate) fn backoff(failures: u32) -> Duration {
    let jitter = u16::try_from(std::process::id() % 1000).unwrap_or(0);
    Duration::from_nanos(retry_delay_ns(failures, jitter))
}

impl Loader {
    /// A loader for `chains` of the queue environment `env`, holding into
    /// `cache` (made for the same chains). Opens nothing until it runs.
    pub(crate) fn new(
        connector: Connector,
        env: String,
        chains: impl IntoIterator<Item = Chain>,
        cache: Arc<RoutingWeightsCache>,
    ) -> Self {
        let chains: BTreeMap<_, _> = chains.into_iter().map(|c| (c.key(), c)).collect();
        let stats = Arc::new(Stats::default());
        let stored: BTreeMap<_, _> = chains
            .values()
            .filter(|c| c.rule_digest == stored_weights_digest())
            .map(|c| (c.zid, AtomicU8::default()))
            .collect();
        if !stored.is_empty() {
            let _ = stats.stored.set(stored);
        }
        Self {
            pair: None,
            connector,
            env,
            chains,
            cache,
            stats,
            stop: Arc::new(AtomicBool::new(false)),
            hooks: Box::new(NoHooks),
            backoff,
            reconcile_interval: DEFAULT_RECONCILE_INTERVAL,
            max_stale: DEFAULT_MAX_STALE,
            last_verified: None,
            log: Arc::new(to_stderr),
            dirty: BTreeMap::new(),
            refused_meta: BTreeMap::new(),
        }
    }

    pub(crate) fn with_pair(mut self, pair: Option<DivisiveGicParams>) -> Self {
        if pair.is_some() {
            self.stats.pair.get_or_init(|| {
                self.chains
                    .keys()
                    .map(|key| (key.zid, AtomicU8::default()))
                    .collect()
            });
        }
        self.pair = pair;
        self
    }

    pub(crate) fn stats(&self) -> Arc<Stats> {
        Arc::clone(&self.stats)
    }
    pub(crate) fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn with_hooks(mut self, hooks: Box<dyn Hooks>) -> Self {
        self.hooks = hooks;
        self
    }
    pub(crate) fn with_log(mut self, log: LogSink) -> Self {
        self.log = log;
        self
    }
    pub(crate) fn with_backoff(mut self, backoff: fn(u32) -> Duration) -> Self {
        self.backoff = backoff;
        self
    }
    pub(crate) fn with_max_stale(mut self, max_stale: Duration) -> Self {
        self.max_stale = max_stale;
        self
    }
    pub(crate) fn with_reconcile_interval(mut self, interval: Duration) -> Self {
        self.reconcile_interval = interval;
        self
    }

    /// Runs sessions until stopped: each failure waits the backoff (in
    /// slices, so a stop is seen), and a session that read successfully
    /// resets the count. Each failure is one line.
    pub(crate) fn run(mut self) {
        let mut failures = 0u32;
        while !self.stop.load(Ordering::Relaxed) {
            match self.session(&mut failures) {
                Ended::Stopped | Ended::Poisoned => return,
                Ended::Database(reason) => {
                    self.stats.failures.fetch_add(1, Ordering::Relaxed);
                    failures = failures.saturating_add(1);
                    let wait = (self.backoff)(failures);
                    self.log(serde_json::json!({
                        "event": "routing_weights_session_ended",
                        "application_name": APPLICATION_NAME,
                        "env": self.env,
                        "reason": reason,
                        "failures": failures,
                        "retry_seconds": wait.as_secs(),
                    }));
                    let until = Instant::now() + wait;
                    while Instant::now() < until && !self.stop.load(Ordering::Relaxed) {
                        if self.enforce_staleness().is_err() {
                            return;
                        }
                        std::thread::sleep(
                            WAIT_SLICE.min(until.saturating_duration_since(Instant::now())),
                        );
                    }
                }
            }
        }
    }

    fn enforce_staleness(&mut self) -> Result<(), Poisoned> {
        if self
            .last_verified
            .is_none_or(|last| last.elapsed() >= self.max_stale)
        {
            self.cache.set_stale(true);
            let _ = self.cache.evict_all()?;
        }
        Ok(())
    }

    fn session(&mut self, failures: &mut u32) -> Ended {
        let cache = Arc::clone(&self.cache);
        let Ok(Some(_charge)) = cache.reserve(CONNECTION_FIXED) else {
            return Ended::Database("cache_budget".into());
        };
        let deadline = Instant::now() + SETUP_TIMEOUT;
        let mut client = match self.connector.connect_bounded(deadline, IO_TIMEOUT) {
            Ok(client) => client,
            Err(e) => {
                return match e.downcast::<postgres::Error>() {
                    Ok(e) => e.into(),
                    Err(_) => Ended::Database("connection".into()),
                };
            }
        };
        match self.serve(&mut client, failures) {
            Ok(()) => Ended::Stopped,
            Err(e) => e,
        }
    }

    fn serve(&mut self, client: &mut Client, failures: &mut u32) -> Result<(), Ended> {
        client.batch_execute(&session_settings())?;
        let backend: i32 = client
            .query_one("SELECT pg_backend_pid()", &[])?
            .try_get(0)?;
        let wide: Option<String> = match client.query_opt(WIDE_LOGIN_STATEMENT, &[])? {
            Some(row) => Some(row.try_get(0)?),
            None => None,
        };
        client.set_deadline(None);
        self.stats.connects.fetch_add(1, Ordering::Relaxed);
        self.stats
            .backend
            .store(u64::try_from(backend).unwrap_or(0), Ordering::Relaxed);
        if let Some(relation) = wide {
            // A login that can read anything but the view is not the reader
            // role: refuse to go on with it.
            self.stats.wide_login.fetch_add(1, Ordering::Relaxed);
            self.log(serde_json::json!({
                "event": "routing_weights_login_too_wide",
                "application_name": APPLICATION_NAME,
                "backend_pid": backend,
                "can_select": relation,
            }));
            return Err(Ended::Database("login_too_wide".into()));
        }
        // LISTEN first, then read: nothing that lands between is missed.
        client.batch_execute(&format!("LISTEN {NOTIFY_CHANNEL}"))?;
        self.stats.listens.fetch_add(1, Ordering::Relaxed);
        self.log(serde_json::json!({
            "event": "routing_weights_listening",
            "application_name": APPLICATION_NAME,
            "backend_pid": backend,
            "channel": NOTIFY_CHANNEL,
            "env": self.env,
            "chains_configured": self.chains.len(),
        }));
        self.hooks.at(Stage::Listening, backend);
        let all: Vec<WeightsKey> = self.chains.keys().copied().collect();
        let pass_started = Instant::now();
        let pass_deadline = pass_started + self.max_stale;
        let absent = self
            .read_bounded(client, &all, "connect", false, Some(pass_deadline))
            .inspect_err(|_| {
                if self.last_verified.is_none() {
                    self.cache.set_stale(true);
                    let _ = self.cache.evict_all();
                }
            })?;
        if Instant::now() >= pass_deadline {
            self.cache.set_stale(true);
            let _ = self.cache.evict_all()?;
            return Err(Ended::Database("pass_budget".into()));
        }
        self.last_verified = Some(pass_started);
        self.cache.set_verified_deadline(pass_deadline);
        *failures = 0;
        self.diagnose_absent(client, &absent, pass_deadline);
        self.hooks.at(Stage::ReadAll, backend);
        let mut last_reconcile = Instant::now();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.hooks.at(Stage::Waiting, backend);
            let mut pending = BTreeSet::new();
            {
                // One slice, bounded by the clock: a stream of notices ends
                // the wait when the slice is over, however close together
                // they come, so the pending reads and the stop flag are
                // always reached.
                let until = Instant::now() + WAIT_SLICE;
                let mut notes = client.notifications();
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    let now = Instant::now();
                    if now >= until {
                        break;
                    }
                    let mut it = notes.timeout_iter(until - now);
                    let Some(n) = postgres::fallible_iterator::FallibleIterator::next(&mut it)?
                    else {
                        break;
                    };
                    self.stats.notices.fetch_add(1, Ordering::Relaxed);
                    if n.channel() != NOTIFY_CHANNEL {
                        continue;
                    }
                    let Some(notice) = Notice::parse(n.payload()) else {
                        continue;
                    };
                    let key = WeightsKey {
                        zid: notice.zid,
                        chain_key: notice.chain_key,
                    };
                    if notice.env == self.env && self.chains.contains_key(&key) {
                        pending.insert(key);
                    }
                }
            }
            if client.is_closed() {
                return Err(Ended::Database("connection".into()));
            }
            for key in pending {
                if self.chains.contains_key(&key) {
                    self.read_bounded(client, &[key], "notice", false, None)?;
                }
            }
            self.cache.reclaim()?;
            self.retry_dirty(client)?;
            if last_reconcile.elapsed() >= self.reconcile_interval && !self.chains.is_empty() {
                last_reconcile = Instant::now();
                self.reconcile_metadata(client)?;
            }
            self.enforce_staleness()?;
        }
    }

    fn check_pass_budget(&mut self, pass_deadline: Option<Instant>) -> Result<(), Ended> {
        if let Some(dl) = pass_deadline
            && Instant::now() >= dl
        {
            self.cache.set_stale(true);
            let _ = self.cache.evict_all()?;
            return Err(Ended::Database("pass_budget".into()));
        }
        Ok(())
    }

    fn missing(&self, key: &WeightsKey, reason: super::replies::Draw) {
        if let Some(value) = self
            .stats
            .pair
            .get()
            .or_else(|| self.stats.stored.get())
            .and_then(|listed| listed.get(&key.zid))
        {
            value.store(reason as u8, Ordering::Relaxed);
        }
    }

    // Diagnostics run only after installing changes and renewing verification.
    // Stop on the first error and leave the rest for the next full pass.
    fn diagnose_absent(&self, client: &mut Client, absent: &[WeightsKey], deadline: Instant) {
        for batch in absent.chunks(64) {
            if Instant::now() >= deadline {
                break;
            }
            if self.other_publications(client, batch, deadline).is_err() {
                self.stats
                    .diagnostic_failures
                    .fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
    }

    // A distinct chain key for this conversation in the same queue means
    // another rule or math label. Ask only for existence, never its output.
    fn other_publications(
        &self,
        client: &mut Client,
        missing: &[WeightsKey],
        deadline: Instant,
    ) -> Result<(), Ended> {
        let zids: Vec<_> = missing.iter().map(|k| k.zid).collect();
        let names: Vec<_> = missing.iter().map(|k| k.chain_key.to_hex()).collect();
        let until = Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT;
        client.set_deadline(Some(deadline.min(until)));
        let rows = client.query(
            self.hooks.diagnostic_statement(),
            &[&self.env, &zids, &names],
        );
        client.set_deadline(None);
        for row in rows? {
            let zid: i32 = row.try_get("zid")?;
            let other: bool = row.try_get("other")?;
            if let Some(state) = self.stats.pair.get().and_then(|m| m.get(&zid)) {
                let reason = if other {
                    self.stats
                        .different_rule_or_label
                        .fetch_add(1, Ordering::Relaxed);
                    super::replies::Draw::DifferentRuleOrLabel
                } else {
                    super::replies::Draw::NoPair
                };
                state.store(reason as u8, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// Periodic metadata-only reconciliation by primary key through
    /// `public.math_routing_weights_latest` without requiring notices.
    /// Bounds all batches and any fetched changes within `pass_started + max_stale`.
    fn reconcile_metadata(&mut self, client: &mut Client) -> Result<(), Ended> {
        let pass_started = Instant::now();
        let pass_deadline = pass_started + self.max_stale;
        let all: Vec<WeightsKey> = self.chains.keys().copied().collect();
        let mut changed = Vec::new();
        let mut absent = Vec::new();
        for batch in all.chunks(64) {
            self.check_pass_budget(Some(pass_deadline))?;
            let zids: Vec<i32> = batch.iter().map(|k| k.zid).collect();
            let chain_keys: Vec<String> = batch.iter().map(|k| k.chain_key.to_hex()).collect();
            let io_dl = (Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT).min(pass_deadline);
            client.set_deadline(Some(io_dl));
            let rows = client.query(CHECK_STATEMENT, &[&self.env, &zids, &chain_keys]);
            client.set_deadline(None);
            let rows = rows?;
            let mut seen = BTreeSet::new();
            for row in &rows {
                let Some(key) = row_key(row) else { continue };
                seen.insert(key);
                let Some(meta) = self.metadata(row) else {
                    self.missing(&key, super::replies::Draw::Invalid);
                    let _ = self.cache.evict(&key)?;
                    self.refused_meta.remove(&key);
                    continue;
                };
                if meta.chain_state != ChainState::Active || math_tick(row).is_none() {
                    self.missing(&key, super::replies::Draw::Inactive);
                    // Inactive or missing-tick record: withdraw immediately
                    // (including same-job active -> stopped/superseded changes).
                    let _ = self.cache.evict(&key)?;
                    self.dirty.remove(&key);
                    self.refused_meta.insert(key, meta);
                    continue;
                }
                if self.cache.held_meta(&key)? != Some(meta)
                    && self.refused_meta.get(&key) != Some(&meta)
                {
                    changed.push(key);
                }
            }
            for key in batch {
                if !seen.contains(key) {
                    self.missing(key, super::replies::Draw::NoPair);
                    if self.pair.is_some() {
                        absent.push(*key);
                    }
                    self.refused_meta.remove(key);
                    let _ = self.cache.evict(key)?;
                }
            }
        }
        if !changed.is_empty() {
            absent.extend(self.read_bounded(
                client,
                &changed,
                "reconcile",
                false,
                Some(pass_deadline),
            )?);
        }
        self.check_pass_budget(Some(pass_deadline))?;
        self.last_verified = Some(pass_started);
        self.cache.set_verified_deadline(pass_deadline);
        self.diagnose_absent(client, &absent, pass_deadline);
        Ok(())
    }

    /// Reads `keys` in bounded batches, then each chain that found no room
    /// beside the others once more, alone. Aggregate work across all batches
    /// and serial retries is bounded by `pass_deadline` when set.
    fn read_bounded(
        &mut self,
        client: &mut Client,
        keys: &[WeightsKey],
        trigger: &str,
        allow_evict_on_pressure: bool,
        pass_deadline: Option<Instant>,
    ) -> Result<Vec<WeightsKey>, Ended> {
        let mut absent = Vec::new();
        let aside = self.read_once(
            client,
            keys,
            trigger,
            allow_evict_on_pressure,
            pass_deadline,
            &mut absent,
        )?;
        for key in aside {
            self.check_pass_budget(pass_deadline)?;
            self.read_once(
                client,
                &[key],
                trigger,
                allow_evict_on_pressure,
                pass_deadline,
                &mut absent,
            )?;
        }
        Ok(absent)
    }

    fn read_once(
        &mut self,
        client: &mut Client,
        keys: &[WeightsKey],
        trigger: &str,
        allow_evict_on_pressure: bool,
        pass_deadline: Option<Instant>,
        absent: &mut Vec<WeightsKey>,
    ) -> Result<Vec<WeightsKey>, Ended> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        self.check_pass_budget(pass_deadline)?;
        // Keep the original reservation for loaders serving only /1.
        let limit = if self.pair.is_some() {
            MAX_PREFETCH_BYTES
        } else {
            MAX_STORED_BYTES
        };
        let per_row = u64::try_from(limit)
            .unwrap_or(u64::MAX)
            .saturating_add(ROW_OVERHEAD);
        let all = per_row
            .saturating_mul(u64::try_from(keys.len()).unwrap_or(u64::MAX))
            .saturating_add(MAX_READ_PEAK_BYTES);
        let cache = Arc::clone(&self.cache);
        let mut rows_and_read = cache.reserve(all)?;
        if rows_and_read.is_none() {
            if keys.len() > 1 {
                return Ok(keys.to_vec());
            }
            let key = keys[0];
            let needed = all.saturating_add(CONNECTION_FIXED);
            if allow_evict_on_pressure
                && cache.can_fit_with_fixed(needed)?
                && let Some(bystander) = cache.evict_oldest_except(&key)?
            {
                self.mark_dirty(bystander);
                rows_and_read = cache.reserve(all)?;
            }
            if rows_and_read.is_none() {
                let _ = cache.evict(&key)?;
                self.stats.refused.fetch_add(1, Ordering::Relaxed);
                if cache.can_fit_with_fixed(needed)? {
                    self.mark_dirty(key);
                } else {
                    self.dirty.remove(&key);
                }
                return Ok(Vec::new());
            }
        }
        let Some(rows_and_read) = rows_and_read else {
            return Ok(Vec::new());
        };
        let zids: Vec<i32> = keys.iter().map(|k| k.zid).collect();
        let chain_keys: Vec<String> = keys.iter().map(|k| k.chain_key.to_hex()).collect();
        let max = i32::try_from(limit).unwrap_or(i32::MAX);
        let io_dl = match pass_deadline {
            Some(dl) => (Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT).min(dl),
            None => Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT,
        };
        client.set_deadline(Some(io_dl));
        let rows = client.query(READ_STATEMENT, &[&self.env, &zids, &chain_keys, &max]);
        client.set_deadline(None);
        let rows = rows?;
        self.stats.reads.fetch_add(1, Ordering::Relaxed);
        let (mut found, mut installed, mut unchanged, mut refused) = (BTreeSet::new(), 0, 0, 0);
        let mut aside = Vec::new();
        for row in &rows {
            let rk = row_key(row);
            if let Some(key) = rk {
                found.insert(key);
            }
            let Some(held) = self.held(row) else {
                if let Some(key) = rk {
                    let reason = match self.metadata(row) {
                        Some(meta) if meta.chain_state != ChainState::Active => {
                            super::replies::Draw::Inactive
                        }
                        _ => super::replies::Draw::Invalid,
                    };
                    self.missing(&key, reason);
                    // Withdraw active eligibility BEFORE memoizing refusal
                    // (inactive chain, missing math_tick, oversize, bad SHA,
                    // corrupt plan bytes, or rule mismatch).
                    let _ = cache.evict(&key)?;
                    self.dirty.remove(&key);
                    if let Some(meta) = self.metadata(row) {
                        self.refused_meta.insert(key, meta);
                    } else {
                        self.refused_meta.remove(&key);
                    }
                }
                refused += 1;
                continue;
            };
            let key = *held.key();
            self.missing(&key, super::replies::Draw::NoPair);
            let charge = held.charge();
            let meta = HeldMeta::of(&held);
            let mut part = cache.reserve(charge)?;
            if part.is_none() && keys.len() == 1 && allow_evict_on_pressure {
                let needed = all.saturating_add(CONNECTION_FIXED).saturating_add(charge);
                if cache.can_fit_with_fixed(needed)?
                    && let Some(bystander) = cache.evict_oldest_except(&key)?
                {
                    self.mark_dirty(bystander);
                    part = cache.reserve(charge)?;
                }
            }
            let Some(part) = part else {
                if keys.len() > 1 {
                    aside.push(key);
                } else {
                    let _ = cache.evict(&key)?;
                    refused += 1;
                    let needed = all.saturating_add(CONNECTION_FIXED).saturating_add(charge);
                    if cache.can_fit_with_fixed(needed)? {
                        self.mark_dirty(key);
                    } else {
                        self.dirty.remove(&key);
                        self.refused_meta.insert(key, meta);
                    }
                }
                continue;
            };
            match cache.install(held, part)? {
                Ok(_) => {
                    installed += 1;
                    self.dirty.remove(&key);
                    self.refused_meta.remove(&key);
                }
                Err(Refused::Unchanged) => {
                    unchanged += 1;
                    self.dirty.remove(&key);
                    self.refused_meta.remove(&key);
                }
                Err(Refused::OverShare) => {
                    let _ = cache.evict(&key)?;
                    refused += 1;
                    self.dirty.remove(&key);
                    self.refused_meta.insert(key, meta);
                }
                Err(Refused::RetiredFull | Refused::ReservationShort) => {
                    let _ = cache.evict(&key)?;
                    refused += 1;
                    self.mark_dirty(key);
                }
                Err(Refused::Older) => {
                    refused += 1;
                    self.dirty.remove(&key);
                }
                Err(_) => {
                    let _ = cache.evict(&key)?;
                    refused += 1;
                    self.dirty.remove(&key);
                }
            }
        }
        drop(rows);
        drop(rows_and_read);
        self.stats.installs.fetch_add(installed, Ordering::Relaxed);
        self.stats.refused.fetch_add(refused, Ordering::Relaxed);
        let mut without = 0u64;
        for key in keys.iter().filter(|k| !found.contains(*k)) {
            without += 1;
            self.missing(key, super::replies::Draw::NoPair);
            if self.pair.is_some() && pass_deadline.is_some() {
                absent.push(*key);
            }
            self.dirty.remove(key);
            self.refused_meta.remove(key);
            let _ = cache.evict(key)?;
            let Some(chain) = self.chains.get(key) else {
                continue;
            };
            self.log(serde_json::json!({
                "event": "routing_weights_no_stored_weights",
                "trigger": trigger,
                "env": self.env,
                "zid": key.zid,
                "math_env": chain.math_env,
                "rule_sha256": polis_routing_draw::chain::hex(&chain.rule_digest),
                "chain_key": key.chain_key.to_hex(),
            }));
        }
        self.stats
            .without_weights
            .fetch_add(without, Ordering::Relaxed);
        self.log(serde_json::json!({
            "event": "routing_weights_load",
            "trigger": trigger,
            "env": self.env,
            "chains_asked": keys.len(),
            "chains_with_weights": found.len(),
            "chains_without_weights": without,
            "installed": installed,
            "unchanged": unchanged,
            "refused": refused,
            "read_again_alone": aside.len(),
        }));
        Ok(aside)
    }

    fn mark_dirty(&mut self, key: WeightsKey) {
        if !self.chains.contains_key(&key) {
            return;
        }
        let failures = self
            .dirty
            .get(&key)
            .map_or(1, |entry| entry.failures.saturating_add(1));
        let shift = failures.saturating_sub(1).min(6);
        let delay = WAIT_SLICE
            .saturating_mul(1u32 << shift)
            .min(MAX_DIRTY_BACKOFF);
        self.dirty.insert(
            key,
            DirtyRetry {
                failures,
                next_at: Instant::now() + delay,
            },
        );
    }

    fn retry_dirty(&mut self, client: &mut Client) -> Result<(), Ended> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        let _ = self.cache.reclaim()?;
        let now = Instant::now();
        let due: Vec<WeightsKey> = self
            .dirty
            .iter()
            .filter(|(k, entry)| self.chains.contains_key(k) && now >= entry.next_at)
            .map(|(k, _)| *k)
            .take(MAX_DIRTY_RETRIES_PER_SLICE)
            .collect();
        for key in due {
            self.read_bounded(client, &[key], "retry", true, None)?;
        }
        Ok(())
    }

    fn log(&self, line: serde_json::Value) {
        (self.log)(&line.to_string());
    }

    // The worker publishes the full capture SHA-256 separately in facts.
    // Both queries take one extra character so an overlong value cannot pass
    // as its own 64-character prefix.
    fn metadata(&self, row: &postgres::Row) -> Option<HeldMeta> {
        let digest = |field: &str| {
            ChainKey::parse_hex(row.try_get::<_, &str>(field).ok()?).map(|key| *key.as_bytes())
        };
        Some(HeldMeta {
            job_id: row.try_get::<_, &[u8]>("job_id").ok()?.try_into().ok()?,
            output_sha256: digest("output_sha256")?,
            chain_state: ChainState::parse(row.try_get("chain_state").ok()?)?,
            source: if self.pair.is_some() {
                Some(digest("plan_source")?)
            } else {
                None
            },
        })
    }

    /// Decode before reserving the plan's charge or locking for installation.
    fn held(&self, row: &postgres::Row) -> Option<PlanRef> {
        let chain = self.chains.get(&row_key(row)?)?;
        let meta = self.metadata(row)?;
        if meta.chain_state != ChainState::Active {
            return None;
        }
        let update = StatedUpdate {
            job_id: meta.job_id,
            root_job_id: row
                .try_get::<_, &[u8]>("root_job_id")
                .ok()?
                .try_into()
                .ok()?,
            order_key: row.try_get("order_key").ok()?,
            math_tick: Some(math_tick(row)?),
            output_sha256: meta.output_sha256,
            skipped_updates: skipped_updates(row),
            chain_state: meta.chain_state,
        };
        let held = decode_plan(
            chain,
            update,
            row.try_get("output").ok()?,
            meta.source,
            self.pair.as_ref(),
        )?;
        // Older results can still be observed. Without a valid vote
        // time they cannot supply a stored-weights/1 vote reply.
        let plan = PlanRef::new(held);
        if chain.rule_digest != stored_weights_digest() {
            return Some(plan);
        }
        let time = row
            .try_get::<_, &str>("last_vote_timestamp")
            .ok()
            .and_then(|s| s.parse().ok());
        Some(plan.with_last_vote_timestamp(time))
    }
}

pub(super) fn decode_plan(
    chain: &Chain,
    update: StatedUpdate,
    output: &[u8],
    source: Option<[u8; 32]>,
    pair: Option<&DivisiveGicParams>,
) -> Option<HeldPlan> {
    if let Some(params) = pair {
        let source = SourceId::new(polis_routing_draw::chain::hex(&source?)).ok()?;
        return HeldPlan::read_pair(
            chain.key(),
            update,
            &chain.math_env,
            output,
            &source,
            params,
        );
    }
    if Sha256::digest(output).as_slice() != update.output_sha256 {
        return None;
    }
    let plan = StoredPlan::read(output).ok()?;
    (plan.rule_digest() == &chain.rule_digest).then(|| HeldPlan::new(chain.key(), update, plan))
}

/// Python's `math_tick` recorded in `facts.math_tick`, kept separate from
/// the reset-safe `order_key`.
fn math_tick(row: &postgres::Row) -> Option<i64> {
    row.try_get::<_, Option<&str>>("math_tick")
        .ok()??
        .parse()
        .ok()
        .filter(|n| *n >= 0)
}

/// How many math updates the job skipped, as its stored facts state it;
/// `None` when they do not, or not as a whole number of updates. It is a fact
/// to report beside a draw, so a result without it is still served.
fn skipped_updates(row: &postgres::Row) -> Option<i64> {
    row.try_get::<_, Option<&str>>("skipped_updates")
        .ok()??
        .parse()
        .ok()
        .filter(|n| *n >= 0)
}

/// The chain a row names, if its two key columns read.
fn row_key(row: &postgres::Row) -> Option<WeightsKey> {
    Some(WeightsKey {
        zid: row.try_get("zid").ok()?,
        chain_key: ChainKey::parse_hex(row.try_get::<_, &str>("chain_key").ok()?)?,
    })
}

/// Starts the loader on its own named OS thread (`super::start`).
pub(crate) fn spawn(loader: Loader) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("polis-api-routing-weights-loader".into())
        .spawn(move || loader.run())
}
