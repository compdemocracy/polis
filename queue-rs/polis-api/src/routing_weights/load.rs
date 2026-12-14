//! The loader: stored routing weights read through migration 000051's view
//! (`math_routing_weights`) on the loader's own single connection, and held
//! in the cache.
//!
//! - **Its own thread and its own connection.** `spawn` runs the loader on
//!   one OS thread of its own (never a tokio worker). It holds at most one
//!   connection, opened from its own setting
//!   (`POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`, a login granted only
//!   `polis_routing_reader`; absent, the loader does not start), shared with
//!   no pool a vote, a comment or a next-comment request uses.
//! - **An event, or the start of a connection; nothing else.** On every
//!   connect the loader first `LISTEN`s on the routing-weights channel, then
//!   reads every configured chain once, in one statement; so a result that
//!   lands between the two is either read or notified. Afterwards a
//!   notification for a configured chain is a hint to read that chain once,
//!   with the same statement; at most one read per chain is pending at a
//!   time, so a flood costs one read per chain. No request triggers a read,
//!   and no timer decides which weights serve.
//! - **Autocommit, bounded, no retry loop.** The connection never opens a
//!   transaction (a listener inside one would keep the notification queue
//!   from being cleaned up), sets TCP keepalives (so a connection that died
//!   without a reset is noticed and reopened; the keepalive decides only
//!   when a dead connection is noticed), and bounds every statement
//!   (`STATEMENT_TIMEOUT`, and a deadline above it). A failed statement or a
//!   lost connection drops the connection; the next connect waits the named
//!   backoff after a failed read (`retry_delay_ns`, 30 s doubling to 30
//!   minutes). While it is down, the plans already held keep serving with
//!   the update they state; where none is held, a request draws today's way.
//! - **Read, check, hold.** The statement returns, per chain, the newest
//!   result among the chains of that key (the active chain's first, else the
//!   newest stopped or superseded chain's), and its output only when it is
//!   no longer than the reader accepts (`MAX_STORED_BYTES`). The output's
//!   SHA-256 is checked, the stored plan read with the draw crate's reader
//!   (`StoredPlan::read`), and its rule checked against the chain's
//!   configured rule; then it is held with its stated update and chain state.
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
//! projection, compute or build a plan, read a vote, keep a clock that
//! decides freshness, or note anything for a request.

use super::cache::{PlanRef, Poisoned, RoutingWeightsCache};
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{HeldPlan, Refused, StatedUpdate, WeightsKey, retry_delay_ns};
use polis_routing_draw::chain::{ChainKey, ChainState, NOTIFY_CHANNEL, Notice, routing_chain_key};
use polis_routing_draw::{MAX_READ_PEAK_BYTES, MAX_STORED_BYTES, StoredPlan};
use postgres::Client;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The loader's own database setting; absent or empty, it does not start.
pub(crate) const ENV_DATABASE_URL: &str = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL";
/// The loader's own password file; absent, the DSN's own password. Never
/// the API's password file.
pub(crate) const ENV_PASSWORD_FILE: &str = "POLIS_API_ROUTING_WEIGHTS_DB_PASSWORD_FILE";
/// The cache's byte budget (default `DEFAULT_CACHE_BYTES`, 256 MiB).
pub(crate) const ENV_CACHE_BYTES: &str = "POLIS_API_ROUTING_PLAN_CACHE_BYTES";
/// Optional file holding newline- or comma-separated conversation codes for
/// off-request allowlist reload and immediate warm cache eviction (works even
/// while the database is unreachable).
pub(crate) const ENV_CONVERSATIONS_FILE: &str = "POLIS_API_ROUTING_CONVERSATIONS_FILE";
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
        "SET search_path = pg_catalog; \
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
AND c.relname NOT IN ('math_routing_weights','migrations') \
AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d \
WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid \
AND d.deptype = 'e') \
AND pg_catalog.has_any_column_privilege(c.oid, 'SELECT') ORDER BY c.relname LIMIT 1";

/// The one statement: for each wanted chain, the newest result among the
/// chains of its key, the active chain's first, through the view; the
/// output only when the reader would accept its length.
/// Lightweight metadata-only reconcile check on the restricted view: fetches
/// ONLY job_id, output_sha256, and chain_state (zero output bytes) so a loader
/// repairs lost NOTIFYs after a worker crash without reading plan bytes on
/// unchanged chains, and evicts chains absent from the authoritative view.
pub(crate) const CHECK_STATEMENT: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, uuid_send(r.job_id) AS job_id, r.output_sha256, r.chain_state \
FROM want w CROSS JOIN LATERAL ( \
 SELECT v.job_id, v.output_sha256, v.chain_state \
 FROM public.math_routing_weights v \
 WHERE v.env = $1::text AND v.chain_key = w.chain_key AND v.zid = w.zid \
 ORDER BY (v.chain_state = 'active') DESC, v.order_key DESC, v.job_id \
 LIMIT 1) r";

pub(crate) const READ_STATEMENT: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, uuid_send(r.job_id) AS job_id, uuid_send(r.root_job_id) AS root_job_id, \
 r.order_key::int8 AS order_key, r.output_sha256, r.chain_state, \
 CASE WHEN jsonb_typeof(r.facts->'skipped_updates') = 'number' \
 THEN left(r.facts->>'skipped_updates', 20) END AS skipped_updates, \
 octet_length(r.output)::int8 AS output_len, \
 CASE WHEN octet_length(r.output) <= $4::int4 THEN r.output END AS output \
FROM want w CROSS JOIN LATERAL ( \
 SELECT v.job_id, v.root_job_id, v.order_key, v.output_sha256, v.chain_state, v.facts, v.output \
 FROM public.math_routing_weights v \
 WHERE v.env = $1::text AND v.chain_key = w.chain_key AND v.zid = w.zid \
 ORDER BY (v.chain_state = 'active') DESC, v.order_key DESC, v.job_id \
 LIMIT 1) r";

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

/// Off-request allowlist reloader invoked on the loader thread once per
/// `WAIT_SLICE` (both while connected and while disconnected): `connected`
/// indicates whether a database session is live. Returns `Some(chains)` only
/// when the active configured set changed.
pub(crate) type AllowlistReloader = Box<dyn FnMut(bool) -> Option<Vec<Chain>> + Send>;

struct DirtyRetry {
    failures: u32,
    next_at: Instant,
}

/// The loader.
pub(crate) struct Loader {
    connector: Connector,
    env: String,
    chains: BTreeMap<WeightsKey, Chain>,
    cache: Arc<RoutingWeightsCache>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
    hooks: Box<dyn Hooks>,
    backoff: fn(u32) -> Duration,
    log: LogSink,
    reloader: Option<AllowlistReloader>,
    dirty: BTreeMap<WeightsKey, DirtyRetry>,
    /// `(job_id, chain_state)` of plans refused as unfittable so periodic
    /// reconciliation does not re-read the same oversized result forever.
    refused_meta: BTreeMap<WeightsKey, ([u8; 16], [u8; 32], polis_routing_draw::chain::ChainState)>,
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
        Self {
            connector,
            env,
            chains: chains.into_iter().map(|c| (c.key(), c)).collect(),
            cache,
            stats: Arc::new(Stats::default()),
            stop: Arc::new(AtomicBool::new(false)),
            hooks: Box::new(NoHooks),
            backoff,
            log: Arc::new(to_stderr),
            reloader: None,
            dirty: BTreeMap::new(),
            refused_meta: BTreeMap::new(),
        }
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
    pub(crate) fn with_reloader(mut self, reloader: AllowlistReloader) -> Self {
        self.reloader = Some(reloader);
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
                        if self.poll_allowlist_offline().is_err() {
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
        self.poll_allowlist_connected(client, false)?;
        let all: Vec<WeightsKey> = self.chains.keys().copied().collect();
        self.read(client, &all, "connect", false)?;
        *failures = 0;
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
            self.poll_allowlist_connected(client, true)?;
            for key in pending {
                if self.chains.contains_key(&key) {
                    self.read(client, &[key], "notice", false)?;
                }
            }
            self.cache.reclaim()?;
            self.retry_dirty(client)?;
            if last_reconcile.elapsed() >= Duration::from_millis(500) && !self.chains.is_empty() {
                last_reconcile = Instant::now();
                self.reconcile_metadata(client)?;
            }
        }
    }

    /// Compares small batches of configured keys' `(job_id, chain_state)`
    /// against `public.math_routing_weights` without fetching plan bytes;
    /// fetches only changed keys and evicts keys missing from the view.
    fn reconcile_metadata(&mut self, client: &mut Client) -> Result<(), Ended> {
        let all: Vec<WeightsKey> = self.chains.keys().copied().collect();
        let mut changed = Vec::new();
        for batch in all.chunks(64) {
            let zids: Vec<i32> = batch.iter().map(|k| k.zid).collect();
            let chain_keys: Vec<String> = batch.iter().map(|k| k.chain_key.to_hex()).collect();
            client.set_deadline(Some(Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT));
            let rows = client.query(CHECK_STATEMENT, &[&self.env, &zids, &chain_keys]);
            client.set_deadline(None);
            let rows = rows?;
            let mut seen = BTreeSet::new();
            for row in &rows {
                let Some(key) = row_key(row) else { continue };
                seen.insert(key);
                let Ok(job_bytes) = row.try_get::<_, Vec<u8>>("job_id") else {
                    continue;
                };
                let Ok(job_id): Result<[u8; 16], _> = job_bytes.try_into() else {
                    continue;
                };
                let Ok(sha_str) = row.try_get::<_, String>("output_sha256") else {
                    continue;
                };
                let Some(output_sha) = decode_sha256_hex(&sha_str) else {
                    changed.push(key);
                    continue;
                };
                let Ok(state_str) = row.try_get::<_, String>("chain_state") else {
                    continue;
                };
                let Some(chain_state) = polis_routing_draw::chain::ChainState::parse(&state_str)
                else {
                    continue;
                };
                let meta = (job_id, output_sha, chain_state);
                if self.cache.held_meta(&key)? != Some(meta)
                    && self.refused_meta.get(&key) != Some(&meta)
                {
                    changed.push(key);
                }
            }
            for key in batch {
                if !seen.contains(key) {
                    self.refused_meta.remove(key);
                    let _ = self.cache.evict(key)?;
                }
            }
        }
        if !changed.is_empty() {
            self.read(client, &changed, "reconcile", false)?;
        }
        Ok(())
    }

    /// Reads `keys` in one statement, then each chain that found no room
    /// beside the others once more, alone. Nothing a chain read alone answers
    /// is read again, so no chain is read more than twice.
    fn read(
        &mut self,
        client: &mut Client,
        keys: &[WeightsKey],
        trigger: &str,
        allow_evict_on_pressure: bool,
    ) -> Result<(), Ended> {
        for key in self.read_once(client, keys, trigger, allow_evict_on_pressure)? {
            self.read_once(client, &[key], trigger, allow_evict_on_pressure)?;
        }
        Ok(())
    }

    /// One statement for `keys`, then each row checked and held; returns the
    /// chains to read again alone. Before the statement runs it reserves every
    /// row at its largest and one plan's read at its peak, and keeps both until
    /// every row is gone, so the rows fetched and the plan being read are
    /// charged; each plan read is held on a reservation of its own charge. A
    /// budget that cannot take every row at once returns every chain, unread; a
    /// plan that finds no room beside the others' rows is put aside and its
    /// chain returned, once those rows are gone. A chain read alone is never
    /// returned: what does not fit then is refused.
    fn read_once(
        &mut self,
        client: &mut Client,
        keys: &[WeightsKey],
        trigger: &str,
        allow_evict_on_pressure: bool,
    ) -> Result<Vec<WeightsKey>, Ended> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let per_row = u64::try_from(MAX_STORED_BYTES)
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
            // Evict a bystander ONLY on demonstrated pressure when the single
            // read can actually fit inside the cache's standing budget.
            if allow_evict_on_pressure
                && cache.can_fit_with_fixed(needed)?
                && let Some(bystander) = cache.evict_oldest_except(&key)?
            {
                self.mark_dirty(bystander);
                rows_and_read = cache.reserve(all)?;
            }
            if rows_and_read.is_none() {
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
        let max = i32::try_from(MAX_STORED_BYTES).unwrap_or(i32::MAX);
        client.set_deadline(Some(Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT));
        let rows = client.query(READ_STATEMENT, &[&self.env, &zids, &chain_keys, &max]);
        client.set_deadline(None);
        let rows = rows?;
        self.stats.reads.fetch_add(1, Ordering::Relaxed);
        let (mut found, mut installed, mut unchanged, mut refused) = (BTreeSet::new(), 0, 0, 0);
        let mut aside = Vec::new();
        let mut latest_order_key: Option<i64> = None;
        for row in &rows {
            let rk = row_key(row);
            if let Some(key) = rk {
                found.insert(key);
            }
            let Some(held) = self.held(row) else {
                // Malformed or invalid row: clear any dirty retry so it never
                // spins or evicts healthy bystanders until a new NOTIFY lands.
                if let Some(key) = rk {
                    self.dirty.remove(&key);
                    if let Ok(jb) = row.try_get::<_, Vec<u8>>("job_id")
                        && let Ok(jid) = <[u8; 16]>::try_from(jb)
                        && let Ok(sha_s) = row.try_get::<_, String>("output_sha256")
                        && let Some(sha) = decode_sha256_hex(&sha_s)
                        && let Ok(st) = row.try_get::<_, String>("chain_state")
                        && let Some(cs) = polis_routing_draw::chain::ChainState::parse(&st)
                    {
                        self.refused_meta.insert(key, (jid, sha, cs));
                    }
                }
                refused += 1;
                continue;
            };
            let key = *held.key();
            let charge = held.charge();
            let order_key = held.update().order_key;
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
                    refused += 1;
                    let needed = all.saturating_add(CONNECTION_FIXED).saturating_add(charge);
                    if cache.can_fit_with_fixed(needed)? {
                        self.mark_dirty(key);
                    } else {
                        // A plan that cannot fit beside one read reservation
                        // even in an empty cache must not be retried forever.
                        self.dirty.remove(&key);
                        self.refused_meta.insert(
                            key,
                            (
                                held.update().job_id,
                                held.update().output_sha256,
                                held.update().chain_state,
                            ),
                        );
                    }
                }
                continue;
            };
            let meta = (
                held.update().job_id,
                held.update().output_sha256,
                held.update().chain_state,
            );
            match cache.install(PlanRef::new(held), part)? {
                Ok(_) => {
                    installed += 1;
                    latest_order_key =
                        Some(latest_order_key.map_or(order_key, |m| m.max(order_key)));
                    self.dirty.remove(&key);
                    self.refused_meta.remove(&key);
                }
                Err(Refused::Unchanged) => {
                    unchanged += 1;
                    self.dirty.remove(&key);
                    self.refused_meta.remove(&key);
                }
                Err(Refused::OverShare) => {
                    refused += 1;
                    self.dirty.remove(&key);
                    self.refused_meta.insert(key, meta);
                }
                Err(Refused::RetiredFull | Refused::ReservationShort) => {
                    refused += 1;
                    self.mark_dirty(key);
                }
                Err(_) => {
                    // Permanent refusal (OverShare, NotConfigured, Older):
                    // explicit terminal state clears dirty retry.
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
            // Authoritative empty read: evict any previously held plan immediately
            // rather than waiting for the periodic reconcile check.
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
            "latest_order_key": latest_order_key,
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

    fn apply_allowlist_update(&mut self, next_list: Vec<Chain>) -> Result<Vec<WeightsKey>, Ended> {
        let next_map: BTreeMap<WeightsKey, Chain> =
            next_list.into_iter().map(|c| (c.key(), c)).collect();
        let evicted = match self.cache.reconfigure(next_map.keys().copied())? {
            Ok(n) => n,
            Err(err) => {
                self.log(serde_json::json!({
                    "event": "routing_weights_reconfigure_refused",
                    "env": self.env,
                    "reason": format!("{err:?}"),
                    "chains_requested": next_map.len(),
                    "chains_kept": self.chains.len(),
                }));
                return Ok(Vec::new());
            }
        };
        let added: Vec<WeightsKey> = next_map
            .keys()
            .filter(|k| !self.chains.contains_key(k))
            .copied()
            .collect();
        self.chains = next_map;
        self.dirty.retain(|k, _| self.chains.contains_key(k));
        self.log(serde_json::json!({
            "event": "routing_weights_reconfigured",
            "env": self.env,
            "chains_configured": self.chains.len(),
            "evicted": evicted,
            "added": added.len(),
        }));
        Ok(added)
    }

    fn poll_allowlist_offline(&mut self) -> Result<(), Ended> {
        let Some(reloader) = self.reloader.as_mut() else {
            return Ok(());
        };
        if let Some(next_list) = reloader(false) {
            let _ = self.apply_allowlist_update(next_list)?;
        }
        Ok(())
    }

    fn poll_allowlist_connected(
        &mut self,
        client: &mut Client,
        read_added: bool,
    ) -> Result<(), Ended> {
        let Some(reloader) = self.reloader.as_mut() else {
            return Ok(());
        };
        let Some(next_list) = reloader(true) else {
            return Ok(());
        };
        let added = self.apply_allowlist_update(next_list)?;
        if read_added && !added.is_empty() {
            self.read(client, &added, "reconfigure", false)?;
        }
        Ok(())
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
            // Try without evicting first; read_once evicts at most one
            // bystander ONLY on demonstrated budget pressure!
            self.read(client, &[key], "retry", true)?;
        }
        Ok(())
    }

    fn log(&self, line: serde_json::Value) {
        (self.log)(&line.to_string());
    }

    /// One row as a held plan, or `None` when anything in it is not what
    /// was asked for: an unknown chain, a malformed column, an output over
    /// the reader's limit, a digest that is not the output's, bytes the
    /// reader refuses, or a plan of another rule than the chain's.
    fn held(&self, row: &postgres::Row) -> Option<HeldPlan> {
        let key = row_key(row)?;
        let chain = self.chains.get(&key)?;
        let output: &[u8] = row.try_get::<_, Option<&[u8]>>("output").ok()??;
        let digest: [u8; 32] = Sha256::digest(output).into();
        let stated = ChainKey::parse_hex(row.try_get::<_, &str>("output_sha256").ok()?)?;
        if stated.as_bytes() != &digest {
            return None;
        }
        let plan = StoredPlan::read(output).ok()?;
        if plan.rule_digest() != &chain.rule_digest {
            return None;
        }
        let update = StatedUpdate {
            job_id: row.try_get::<_, &[u8]>("job_id").ok()?.try_into().ok()?,
            root_job_id: row
                .try_get::<_, &[u8]>("root_job_id")
                .ok()?
                .try_into()
                .ok()?,
            order_key: row.try_get("order_key").ok()?,
            output_sha256: digest,
            skipped_updates: skipped_updates(row),
            chain_state: ChainState::parse(row.try_get::<_, &str>("chain_state").ok()?)?,
        };
        Some(HeldPlan::new(key, update, plan))
    }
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

fn decode_sha256_hex(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
