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
//! - **Reserve before work.** Each read reserves its rows' largest size
//!   before it runs; each plan is held on a part of that reservation.
//!
//! What it never does: read `math_main` or any math result, parse a
//! projection, compute or build a plan, read a vote, keep a clock that
//! decides freshness, or note anything for a request.

use super::cache::{PlanRef, Poisoned, RoutingWeightsCache};
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{HeldPlan, Refused, StatedUpdate, WeightsKey, retry_delay_ns};
use polis_routing_draw::chain::{ChainKey, ChainState, NOTIFY_CHANNEL, Notice, routing_chain_key};
use polis_routing_draw::{MAX_STORED_BYTES, StoredPlan};
use postgres::Client;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The loader's own database setting; absent or empty, it does not start.
pub(crate) const ENV_DATABASE_URL: &str = "POLIS_API_ROUTING_WEIGHTS_DATABASE_URL";
/// The cache's byte budget (default `DEFAULT_CACHE_BYTES`, 256 MiB).
pub(crate) const ENV_CACHE_BYTES: &str = "POLIS_API_ROUTING_PLAN_CACHE_BYTES";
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

/// The one statement: for each wanted chain, the newest result among the
/// chains of its key, the active chain's first, through the view; the
/// output only when the reader would accept its length.
pub(crate) const READ_STATEMENT: &str = "\
WITH want AS (SELECT * FROM unnest($2::int4[], $3::text[]) AS w(zid, chain_key)) \
SELECT w.zid, w.chain_key, uuid_send(r.job_id) AS job_id, uuid_send(r.root_job_id) AS root_job_id, \
 r.order_key::int8 AS order_key, r.output_sha256, r.chain_state, \
 octet_length(r.output)::int8 AS output_len, \
 CASE WHEN octet_length(r.output) <= $4::int4 THEN r.output END AS output \
FROM want w CROSS JOIN LATERAL ( \
 SELECT v.job_id, v.root_job_id, v.order_key, v.output_sha256, v.chain_state, v.output \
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
        Ok(Some(Self {
            database_url,
            cache_bytes,
        }))
    }

    /// The loader's own connector, under polis-api's transport settings.
    pub(crate) fn connector(&self) -> anyhow::Result<Connector> {
        crate::config::connector_for_dsn(&self.database_url, APPLICATION_NAME)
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
    Database,
    Poisoned,
}

impl From<postgres::Error> for Ended {
    fn from(_: postgres::Error) -> Self {
        Ended::Database
    }
}

impl From<Poisoned> for Ended {
    fn from(_: Poisoned) -> Self {
        Ended::Poisoned
    }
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
}

/// The named backoff after a failed read, with this process's jitter.
fn backoff(failures: u32) -> Duration {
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
        }
    }

    pub(crate) fn stats(&self) -> Arc<Stats> {
        Arc::clone(&self.stats)
    }
    pub(crate) fn stop_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }
    #[cfg(test)]
    pub(crate) fn with_hooks(mut self, hooks: Box<dyn Hooks>) -> Self {
        self.hooks = hooks;
        self
    }
    #[cfg(test)]
    pub(crate) fn with_backoff(mut self, backoff: fn(u32) -> Duration) -> Self {
        self.backoff = backoff;
        self
    }

    /// Runs sessions until stopped: each failure waits the backoff (in
    /// slices, so a stop is seen), and a session that read successfully
    /// resets the count.
    pub(crate) fn run(mut self) {
        let mut failures = 0u32;
        while !self.stop.load(Ordering::Relaxed) {
            match self.session(&mut failures) {
                Ended::Stopped | Ended::Poisoned => return,
                Ended::Database => {
                    self.stats.failures.fetch_add(1, Ordering::Relaxed);
                    failures = failures.saturating_add(1);
                    let until = Instant::now() + (self.backoff)(failures);
                    while Instant::now() < until && !self.stop.load(Ordering::Relaxed) {
                        std::thread::sleep(WAIT_SLICE.min(until - Instant::now()));
                    }
                }
            }
        }
    }

    fn session(&mut self, failures: &mut u32) -> Ended {
        let cache = Arc::clone(&self.cache);
        let Ok(Some(_charge)) = cache.reserve(CONNECTION_FIXED) else {
            return Ended::Database;
        };
        let deadline = Instant::now() + SETUP_TIMEOUT;
        let Ok(mut client) = self.connector.connect_bounded(deadline, IO_TIMEOUT) else {
            return Ended::Database;
        };
        match self.serve(&mut client, failures) {
            Ok(()) => Ended::Stopped,
            Err(e) => e,
        }
    }

    fn serve(&mut self, client: &mut Client, failures: &mut u32) -> Result<(), Ended> {
        client.batch_execute(&format!(
            "SET default_transaction_read_only = on; \
             SET statement_timeout = {}; SET lock_timeout = 1000; \
             SET idle_in_transaction_session_timeout = {}; \
             SET application_name = '{APPLICATION_NAME}'",
            STATEMENT_TIMEOUT.as_millis(),
            STATEMENT_TIMEOUT.as_millis()
        ))?;
        let backend: i32 = client
            .query_one("SELECT pg_backend_pid()", &[])?
            .try_get(0)?;
        client.set_deadline(None);
        self.stats.connects.fetch_add(1, Ordering::Relaxed);
        self.stats
            .backend
            .store(u64::try_from(backend).unwrap_or(0), Ordering::Relaxed);
        // LISTEN first, then read: nothing that lands between is missed.
        client.batch_execute(&format!("LISTEN {NOTIFY_CHANNEL}"))?;
        self.stats.listens.fetch_add(1, Ordering::Relaxed);
        self.hooks.at(Stage::Listening, backend);
        let all: Vec<WeightsKey> = self.chains.keys().copied().collect();
        self.read(client, &all)?;
        *failures = 0;
        self.hooks.at(Stage::ReadAll, backend);
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.hooks.at(Stage::Waiting, backend);
            let mut pending = BTreeSet::new();
            {
                let mut notes = client.notifications();
                let mut it = notes.timeout_iter(WAIT_SLICE);
                while let Some(n) = postgres::fallible_iterator::FallibleIterator::next(&mut it)? {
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
                return Err(Ended::Database);
            }
            for key in pending {
                self.read(client, &[key])?;
            }
            self.cache.reclaim()?;
        }
    }

    /// One statement for `keys`, then each row checked and held. A budget
    /// that cannot take every row at once reads them one chain at a time.
    fn read(&mut self, client: &mut Client, keys: &[WeightsKey]) -> Result<(), Ended> {
        if keys.is_empty() {
            return Ok(());
        }
        let per_row = u64::try_from(MAX_STORED_BYTES)
            .unwrap_or(u64::MAX)
            .saturating_add(ROW_OVERHEAD);
        let all = per_row.saturating_mul(u64::try_from(keys.len()).unwrap_or(u64::MAX));
        let cache = Arc::clone(&self.cache);
        let Some(mut reserved) = cache.reserve(all)? else {
            if keys.len() > 1 {
                for key in keys {
                    self.read(client, std::slice::from_ref(key))?;
                }
            } else {
                self.stats.refused.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(());
        };
        let zids: Vec<i32> = keys.iter().map(|k| k.zid).collect();
        let chain_keys: Vec<String> = keys.iter().map(|k| k.chain_key.to_hex()).collect();
        let max = i32::try_from(MAX_STORED_BYTES).unwrap_or(i32::MAX);
        client.set_deadline(Some(Instant::now() + STATEMENT_TIMEOUT + IO_TIMEOUT));
        let rows = client.query(READ_STATEMENT, &[&self.env, &zids, &chain_keys, &max]);
        client.set_deadline(None);
        let rows = rows?;
        self.stats.reads.fetch_add(1, Ordering::Relaxed);
        for row in rows {
            let Some(held) = self.held(&row) else {
                self.stats.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            let charge = held.charge();
            let Some(part) = cache.split(&mut reserved, charge)? else {
                self.stats.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            match cache.install(PlanRef::new(held), part)? {
                Ok(_) => {
                    self.stats.installs.fetch_add(1, Ordering::Relaxed);
                }
                Err(Refused::Unchanged) => {}
                Err(_) => {
                    self.stats.refused.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        Ok(())
    }

    /// One row as a held plan, or `None` when anything in it is not what
    /// was asked for: an unknown chain, a malformed column, an output over
    /// the reader's limit, a digest that is not the output's, bytes the
    /// reader refuses, or a plan of another rule than the chain's.
    fn held(&self, row: &postgres::Row) -> Option<HeldPlan> {
        let zid: i32 = row.try_get("zid").ok()?;
        let chain_key = ChainKey::parse_hex(row.try_get::<_, &str>("chain_key").ok()?)?;
        let key = WeightsKey { zid, chain_key };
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
            chain_state: ChainState::parse(row.try_get::<_, &str>("chain_state").ok()?)?,
        };
        Some(HeldPlan::new(key, update, plan))
    }
}

/// Starts the loader on its own named OS thread. Nothing calls this yet.
pub(crate) fn spawn(loader: Loader) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("polis-api-routing-weights-loader".into())
        .spawn(move || loader.run())
}
