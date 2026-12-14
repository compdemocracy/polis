//! Starting the loader: for the vote shadow's comparison, and for nothing
//! else.
//!
//! - **Who starts it.** Only a process that observes copies of votes and
//!   lists conversations to compare (`post_votes_observe`), and only when
//!   `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL` is set. A process that serves
//!   participants builds no such observer, so it never comes here.
//! - **Nothing here stops the process.** A setting that cannot be read is one
//!   log line (`routing_weights_not_started`, with a word for which) and no
//!   loader. A refused login or a lost connection is the loader's own line
//!   and backoff. Whatever happens, a copy is compared as it is today.
//! - **Conversations by number, from codes.** The list is conversation codes
//!   and a stored result is kept by conversation number. The codes are read
//!   once, at the start, in one statement on a read-only connection the
//!   shadow already has (the read-back's, which is never an admission slot);
//!   only a failed read is tried again, after the loader's named backoff. A
//!   code's number never changes, so nothing about a copy needs the read, and
//!   the loader can read every conversation before the first copy of one
//!   arrives. The alternative, each conversation learned from its first copy,
//!   would let a copy start a read and would miss that copy. The loader's own
//!   login cannot make the read: it may select from the one view alone.

use super::cache::{PlanRef, RoutingWeightsCache};
use super::draw::{HeldDraw, draw};
use super::load::{
    Chain, ENV_CONVERSATIONS_FILE, Loader, LogSink, Settings, Stats, backoff, spawn, to_stderr,
};
use crate::db;
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::{Lookup, MAX_CONFIGURED_CHAINS};
use polis_routing_draw::chain::hex;
use polis_routing_draw::{ParamSet, lookup, rule_text_digest};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock, TryLockError};
use std::time::Duration;

/// The rule whose stored scores are drawn from: its canonical text, or its
/// name for the rule with its default parameters. Absent or empty:
/// `stored-weights/1`.
pub(crate) const ENV_COMPARE_RULE: &str = "POLIS_API_ROUTING_COMPARE_RULE";
/// The queue env the scores are stored under: the scores worker's
/// `QUEUE_ENV`.
pub(crate) const ENV_QUEUE_ENV: &str = "POLIS_API_ROUTING_WEIGHTS_ENV";
/// The numbers of the listed conversations, by the unique index on the code.
const CONVERSATIONS: &str = "select zinvite, zid from zinvites where zinvite = any($1::text[])";

/// The canonical text of the rule `asked` names: `None` for anything that is
/// not one of the three rules whose scores are stored, in its one spelling.
pub(crate) fn rule_text(asked: Option<&str>) -> Option<String> {
    let set = match asked.map(str::trim).filter(|asked| !asked.is_empty()) {
        None => ParamSet::StoredWeights1,
        Some(text) if text.starts_with('{') => ParamSet::from_plain(text)
            .ok()
            .filter(|set| set.to_plain() == text)?,
        Some(name) => ParamSet::default_for(lookup(name).ok()?),
    };
    matches!(
        set,
        ParamSet::StoredWeights1 | ParamSet::Uniform1 | ParamSet::SymmetricGicFloor2(_)
    )
    .then(|| set.to_plain())
}

/// What the comparison draws from: one rule's stored scores for the listed
/// conversations, once the loader has been started for them.
pub(crate) struct StoredScores {
    rule_digest: [u8; 32],
    started: OnceLock<Started>,
}

struct Started {
    cache: Arc<RoutingWeightsCache>,
    /// The chains by conversation number, swapped atomically on allowlist reload.
    chains: Arc<RwLock<BTreeMap<i32, Chain>>>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
}

impl StoredScores {
    /// The rule, as the stored results and the loader's lines name it: the
    /// SHA-256 of its canonical text, 64 hex.
    pub(crate) fn rule_sha256(&self) -> String {
        hex(&self.rule_digest)
    }

    /// Non-blocking in-memory lookup of the held plan for `zid`. Takes only
    /// `try_read` / `try_lock`, never waits and never touches the database.
    #[allow(dead_code)]
    pub(crate) fn lookup_plan(&self, zid: i32) -> Result<PlanRef, &'static str> {
        let started = self.started.get().ok_or("not_started")?;
        let key = {
            let chains = match started.chains.try_read() {
                Ok(c) => c,
                Err(TryLockError::WouldBlock) => return Err("lock_busy"),
                Err(TryLockError::Poisoned(_)) => return Err("lock_poisoned"),
            };
            let chain = chains.get(&zid).ok_or("not_configured")?;
            chain.key()
        };
        match started.cache.lookup(&key) {
            Lookup::Hit(plan) => Ok(plan),
            Lookup::Miss(reason) => Err(reason.name()),
        }
    }

    /// One draw for conversation `zid`, or the name of why there was none.
    /// Memory only (`super::draw`).
    pub(crate) fn draw(
        &self,
        zid: i32,
        candidates: &[i32],
        unit: f64,
    ) -> Result<HeldDraw, &'static str> {
        let started = self.started.get().ok_or("not_started")?;
        let chain = {
            let chains = match started.chains.try_read() {
                Ok(c) => c,
                Err(TryLockError::WouldBlock) => return Err("lock_busy"),
                Err(TryLockError::Poisoned(_)) => return Err("lock_poisoned"),
            };
            chains.get(&zid).cloned().ok_or("not_configured")?
        };
        draw(&started.cache, &chain, candidates, unit).map_err(|miss| miss.name())
    }

    /// Tells the loader to end, at the process's own stop.
    pub(crate) fn stop(&self) {
        if let Some(started) = self.started.get() {
            started.stop.store(true, Ordering::Relaxed);
        }
    }

    /// What `/health` says of the loader: counts alone.
    pub(crate) fn counts(&self) -> [(&'static str, u64); 6] {
        let started = self.started.get();
        let n = |count: fn(&Stats) -> &std::sync::atomic::AtomicU64| {
            started.map_or(0, |s| count(&s.stats).load(Ordering::Relaxed))
        };
        let convs = started.map_or(0, |s| {
            s.chains
                .try_read()
                .map_or(0, |c| u64::try_from(c.len()).unwrap_or(u64::MAX))
        });
        [
            ("conversations", convs),
            ("connects", n(|s| &s.connects)),
            ("failures", n(|s| &s.failures)),
            ("reads", n(|s| &s.reads)),
            ("installed", n(|s| &s.installs)),
            ("refused", n(|s| &s.refused)),
        ]
    }
}

/// Parses newline- or comma-separated conversation codes from an allowlist file
/// or setting, deduplicated in order.
pub(crate) fn parse_conversation_codes(raw: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for part in raw.split([',', '\n', '\r']) {
        let code = part.trim();
        if !code.is_empty() && !code.starts_with('#') && seen.insert(code.to_owned()) {
            out.push(code.to_owned());
        }
    }
    out
}

/// Everything the loader needs but the conversations' numbers.
pub(crate) struct Start {
    scores: Arc<StoredScores>,
    connector: Connector,
    env: String,
    math_env: String,
    cache_bytes: u64,
    conversations_file: Option<PathBuf>,
    backoff: fn(u32) -> Duration,
    log: LogSink,
}

impl Start {
    /// Reads the settings through `get`. `None`, and nothing is logged, when
    /// no database is set for the loader; `None` and one line when a setting
    /// is wrong. `math_env` is the math label the observed selection reads.
    pub(crate) fn from_settings(
        get: impl Fn(&str) -> Option<String>,
        math_env: &str,
        log: LogSink,
    ) -> Option<Self> {
        Self::from_settings_for_rule(get, ENV_COMPARE_RULE, math_env, log)
    }

    /// Reads the settings through `get`, reading the rule name or JSON from
    /// `rule_env` (defaulting to `stored-weights/1` when absent or empty).
    #[allow(dead_code)]
    pub(crate) fn from_settings_for_rule(
        get: impl Fn(&str) -> Option<String>,
        rule_env: &str,
        math_env: &str,
        log: LogSink,
    ) -> Option<Self> {
        // The word names a setting, never what it holds.
        let refused = |reason: &str| {
            not_started(&log, reason);
            None
        };
        let settings = match Settings::from(&get) {
            Ok(Some(settings)) => settings,
            Ok(None) => return None,
            Err(_) => return refused("cache_bytes"),
        };
        let Some(rule) = rule_text(get(rule_env).as_deref()) else {
            return refused("compare_rule");
        };
        let Some(env) = get(ENV_QUEUE_ENV)
            .map(|env| env.trim().to_owned())
            .filter(|env| !env.is_empty())
        else {
            return refused("queue_env");
        };
        let Ok(connector) = settings.connector() else {
            return refused("database_connection");
        };
        let conversations_file = get(ENV_CONVERSATIONS_FILE)
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        Some(Self {
            scores: Arc::new(StoredScores {
                rule_digest: rule_text_digest(&rule),
                started: OnceLock::new(),
            }),
            connector,
            env,
            math_env: math_env.to_owned(),
            cache_bytes: settings.cache_bytes,
            conversations_file,
            backoff,
            log,
        })
    }

    /// What the comparison is given; empty until the loader is started.
    pub(crate) fn scores(&self) -> Arc<StoredScores> {
        Arc::clone(&self.scores)
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn with_backoff(mut self, backoff: fn(u32) -> Duration) -> Self {
        self.backoff = backoff;
        self
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn for_test(
        connector: Connector,
        env: &str,
        math_env: &str,
        cache_bytes: u64,
        conversations_file: Option<PathBuf>,
        backoff: fn(u32) -> Duration,
        log: LogSink,
    ) -> Self {
        Self {
            scores: Arc::new(StoredScores {
                rule_digest: rule_text_digest(&rule_text(None).unwrap_or_default()),
                started: OnceLock::new(),
            }),
            connector,
            env: env.to_owned(),
            math_env: math_env.to_owned(),
            cache_bytes,
            conversations_file,
            backoff,
            log,
        }
    }

    /// Reads the numbers of the conversations `codes` on `pool`, then starts
    /// the loader for them. When `POLIS_API_ROUTING_CONVERSATIONS_FILE` is set,
    /// the file is authoritative (no silent fallback to env codes on read error,
    /// empty startup is permitted, and removals evict warm plans even while the
    /// database is down).
    pub(crate) async fn run(self, pool: Arc<db::Pool>, codes: Vec<String>) {
        let initial_codes = match &self.conversations_file {
            Some(path) => match std::fs::read_to_string(path) {
                Ok(raw) => {
                    let parsed = parse_conversation_codes(&raw);
                    if parsed.len() > MAX_CONFIGURED_CHAINS {
                        (self.log)(
                            &serde_json::json!({
                                "event": "routing_weights_allowlist_over_cap",
                                "listed": parsed.len(),
                                "max": MAX_CONFIGURED_CHAINS,
                            })
                            .to_string(),
                        );
                        Vec::new()
                    } else {
                        parsed
                    }
                }
                Err(_) => {
                    (self.log)(
                        &serde_json::json!({
                            "event": "routing_weights_allowlist_unreadable",
                        })
                        .to_string(),
                    );
                    Vec::new()
                }
            },
            None => {
                if codes.len() > MAX_CONFIGURED_CHAINS {
                    return not_started(&self.log, "too_many_conversations");
                }
                codes
            }
        };
        let resolved: BTreeMap<String, i32> = if initial_codes.is_empty() {
            BTreeMap::new()
        } else if self.conversations_file.is_some() {
            let asked = initial_codes.clone();
            pool.with(move |c| {
                c.query(CONVERSATIONS, &[&asked])?
                    .iter()
                    .map(|row| Ok((row.try_get::<_, String>(0)?, row.try_get::<_, i32>(1)?)))
                    .collect::<anyhow::Result<BTreeMap<String, i32>>>()
            })
            .await
            .unwrap_or_default()
        } else {
            let mut failures = 0u32;
            loop {
                let asked = initial_codes.clone();
                let read = pool
                    .with(move |c| {
                        c.query(CONVERSATIONS, &[&asked])?
                            .iter()
                            .map(|row| {
                                Ok((row.try_get::<_, String>(0)?, row.try_get::<_, i32>(1)?))
                            })
                            .collect::<anyhow::Result<BTreeMap<String, i32>>>()
                    })
                    .await;
                if let Ok(found) = read {
                    break found;
                }
                failures = failures.saturating_add(1);
                let wait = (self.backoff)(failures);
                (self.log)(
                    &serde_json::json!({
                        "event": "routing_weights_conversations_not_read",
                        "failures": failures,
                        "retry_seconds": wait.as_secs(),
                    })
                    .to_string(),
                );
                tokio::time::sleep(wait).await;
            }
        };
        self.begin(resolved, initial_codes.len(), pool);
    }

    /// Starts the loader for the resolved conversations.
    fn begin(self, resolved: BTreeMap<String, i32>, listed: usize, pool: Arc<db::Pool>) {
        let found: BTreeSet<i32> = resolved.values().copied().collect();
        if found.is_empty() && self.conversations_file.is_none() {
            return not_started(&self.log, "no_listed_conversation_exists");
        }
        let chains_map: BTreeMap<i32, Chain> = found
            .into_iter()
            .map(|zid| {
                let chain = Chain {
                    zid,
                    math_env: self.math_env.clone(),
                    rule_digest: self.scores.rule_digest,
                };
                (zid, chain)
            })
            .collect();
        let Some(cache) =
            RoutingWeightsCache::new(self.cache_bytes, chains_map.values().map(Chain::key))
        else {
            return not_started(&self.log, "cache_bytes_too_small");
        };
        let cache = Arc::new(cache);
        let shared_chains = Arc::new(RwLock::new(chains_map.clone()));
        let mut loader = Loader::new(
            self.connector,
            self.env.clone(),
            chains_map.values().cloned(),
            Arc::clone(&cache),
        )
        .with_backoff(self.backoff)
        .with_log(Arc::clone(&self.log));

        if let Some(path) = self.conversations_file {
            // Only track codes actually resolved and applied; never remember
            // unresolved additions so failed lookups retry automatically on
            // subsequent ticks and after reconnection.
            let mut applied_codes: BTreeSet<String> = resolved.keys().cloned().collect();
            let mut known_codes = resolved;
            let chains_ref = Arc::clone(&shared_chains);
            let math_env = self.math_env.clone();
            let rule_digest = self.scores.rule_digest;
            let log_ref = Arc::clone(&self.log);
            let rt_handle = tokio::runtime::Handle::try_current().ok();
            loader = loader.with_reloader(Box::new(move |connected: bool| {
                let raw = std::fs::read_to_string(&path).ok()?;
                let parsed = parse_conversation_codes(&raw);
                if parsed.len() > MAX_CONFIGURED_CHAINS {
                    (log_ref)(
                        &serde_json::json!({
                            "event": "routing_weights_allowlist_over_cap",
                            "listed": parsed.len(),
                            "max": MAX_CONFIGURED_CHAINS,
                        })
                        .to_string(),
                    );
                    return None;
                }
                let desired_codes: BTreeSet<String> = parsed.into_iter().collect();
                // Prune removed code mappings immediately (bounded memory!).
                known_codes.retain(|c, _| desired_codes.contains(c));
                let missing: Vec<String> = desired_codes
                    .iter()
                    .filter(|c| !known_codes.contains_key(*c))
                    .cloned()
                    .collect();
                if connected
                    && !missing.is_empty()
                    && let Some(handle) = rt_handle.as_ref()
                {
                    let p = Arc::clone(&pool);
                    if let Ok(extra) = handle.block_on(p.with(move |c| {
                        c.query(CONVERSATIONS, &[&missing])?
                            .iter()
                            .map(|row| {
                                Ok((row.try_get::<_, String>(0)?, row.try_get::<_, i32>(1)?))
                            })
                            .collect::<anyhow::Result<Vec<(String, i32)>>>()
                    })) {
                        for (code, zid) in extra {
                            if desired_codes.contains(&code) {
                                known_codes.insert(code, zid);
                            }
                        }
                    }
                }
                let next_applied: BTreeSet<String> = desired_codes
                    .iter()
                    .filter(|c| known_codes.contains_key(*c))
                    .cloned()
                    .collect();
                if next_applied == applied_codes {
                    return None;
                }
                applied_codes = next_applied;
                let mut next_map = BTreeMap::new();
                for code in &applied_codes {
                    if let Some(&zid) = known_codes.get(code) {
                        next_map.insert(
                            zid,
                            Chain {
                                zid,
                                math_env: math_env.clone(),
                                rule_digest,
                            },
                        );
                    }
                }
                if let Ok(mut slot) = chains_ref.write() {
                    *slot = next_map.clone();
                }
                Some(next_map.into_values().collect())
            }));
        }

        (self.log)(
            &serde_json::json!({
                "event": "routing_weights_starting",
                "env": self.env,
                "math_env": self.math_env,
                "rule_sha256": self.scores.rule_sha256(),
                "conversations_listed": listed,
                "conversations_found": chains_map.len(),
                "cache_bytes": self.cache_bytes,
            })
            .to_string(),
        );
        let started = Started {
            cache,
            chains: shared_chains,
            stats: loader.stats(),
            stop: loader.stop_flag(),
        };
        // Set before the thread runs: until a plan is held a draw is
        // `no_plan`, as it is for a conversation with no stored scores.
        if self.scores.started.set(started).is_err() || spawn(loader).is_err() {
            not_started(&self.log, "loader_thread");
        }
    }
}

fn not_started(log: &LogSink, reason: &str) {
    log(&serde_json::json!({"event": "routing_weights_not_started", "reason": reason}).to_string());
}

/// Where the lines go in production.
pub(crate) fn log() -> LogSink {
    Arc::new(to_stderr)
}

#[cfg(test)]
#[path = "start_tests.rs"]
pub(crate) mod tests;
