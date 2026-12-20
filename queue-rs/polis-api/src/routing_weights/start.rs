//! Starting the loader for live replies or the vote shadow's comparison.
//!
//! - **Who starts it.** Each caller needs an explicit list and
//!   `POLIS_API_ROUTING_WEIGHTS_DATABASE_URL`. Only the two live replies
//!   accept a paired rule, with all parameters supplied.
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
use super::draw::{HeldDraw, draw_held};
use super::load::{
    Chain, DEFAULT_MAX_STALE, DEFAULT_RECONCILE_INTERVAL, ENV_MAX_STALE_SECS, Loader, LogSink,
    Settings, Stats, backoff, spawn, to_stderr,
};
use super::replies::{Draw, LivePlan, PostPlan};
use crate::db;
use polis_queue_adapter::jobs::transport::Connector;
use polis_routing_draw::cache::Lookup;
use polis_routing_draw::chain::{ChainState, hex};
use polis_routing_draw::{DivisiveGicParams, ParamSet, lookup, rule_text_digest};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The rule whose stored scores are drawn from: its canonical text, or its
/// name for the rule with its default parameters. Absent or empty:
/// `stored-weights/1`.
pub(crate) const ENV_COMPARE_RULE: &str = "POLIS_API_ROUTING_COMPARE_RULE";
/// The queue env the scores are stored under: the scores worker's
/// `QUEUE_ENV`.
pub(crate) const ENV_QUEUE_ENV: &str = "POLIS_API_ROUTING_WEIGHTS_ENV";
/// The numbers of the listed conversations, by the unique index on the code.
const CONVERSATIONS: &str = "select zid from zinvites where zinvite = any($1::text[])";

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

fn configured_rule(
    rule_env: &str,
    asked: Option<&str>,
) -> Option<(String, Option<DivisiveGicParams>)> {
    if matches!(
        rule_env,
        "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE" | "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE"
    ) && let Some(text) = asked
        && let Ok(params) = DivisiveGicParams::from_plain(text)
    {
        return Some((text.to_owned(), Some(params)));
    }
    rule_text(asked).map(|plain| (plain, None))
}

/// What each caller draws from: one rule's stored scores for the listed
/// conversations, once the loader has been started for them.
pub(crate) struct StoredScores {
    rule_digest: [u8; 32],
    started: OnceLock<Started>,
}

struct Started {
    cache: Arc<RoutingWeightsCache>,
    /// The chains by conversation number, so a copy works out no key.
    chains: BTreeMap<i32, Chain>,
    stats: Arc<Stats>,
    stop: Arc<AtomicBool>,
}

/// Keep the loader's diagnosis for an absent record. A lookup failure
/// takes precedence over that last observation.
fn miss(reason: &str, state: u8, absent: Draw) -> Draw {
    match reason {
        "stale_refresh" => Draw::Stale,
        "lock_busy" => Draw::Busy,
        "lock_poisoned" if absent == Draw::NoPlan => Draw::Invalid,
        "chain_stopped" | "chain_superseded" => Draw::Inactive,
        _ => match state {
            v if v == Draw::Invalid as u8 => Draw::Invalid,
            v if v == Draw::DifferentRuleOrLabel as u8 => Draw::DifferentRuleOrLabel,
            v if v == Draw::Inactive as u8 => Draw::Inactive,
            _ => absent,
        },
    }
}

impl StoredScores {
    /// The rule, as the stored results and the loader's lines name it: the
    /// SHA-256 of its canonical text, 64 hex.
    pub(crate) fn rule_sha256(&self) -> String {
        hex(&self.rule_digest)
    }

    /// Shared active-only non-blocking lookup used by both live lookup and
    /// shadow comparison: never waits, never reads Postgres, requires a
    /// verified in-budget cache (`!is_stale()`) and `ChainState::Active`.
    pub(crate) fn lookup_plan(&self, zid: i32) -> Result<PlanRef, &'static str> {
        let started = self.started.get().ok_or("not_started")?;
        if started.cache.is_stale() {
            return Err("stale_refresh");
        }
        let chain = started.chains.get(&zid).ok_or("not_configured")?;
        let plan = match started.cache.lookup(&chain.key()) {
            Lookup::Hit(plan) => plan,
            Lookup::Miss(reason) => return Err(reason.name()),
        };
        match plan.update().chain_state {
            ChainState::Active => Ok(plan),
            ChainState::Superseded => Err("chain_superseded"),
            ChainState::Stopped => Err("chain_stopped"),
        }
    }

    pub(crate) fn pair_stats(&self) -> Option<&Stats> {
        let stats = self.started.get()?.stats.as_ref();
        stats.pair.get()?;
        Some(stats)
    }

    pub(crate) fn is_stored_weights(&self) -> bool {
        self.rule_digest == super::load::stored_weights_digest()
    }

    pub(crate) fn stored_stats(&self) -> Option<&Stats> {
        let stats = self.started.get()?.stats.as_ref();
        stats.stored.get()?;
        Some(stats)
    }

    /// Preserve a listed miss for this vote. The post-commit read checks
    /// the math update only if admission could use the stored record.
    pub(crate) fn post_plan(&self, zid: i32, env: &str) -> Option<Result<PostPlan, Draw>> {
        let started = self.started.get()?;
        if !self.is_stored_weights() {
            return self.live_plan(zid).map(|plan| plan.map(PostPlan::Other));
        }
        if started.chains.get(&zid)?.math_env != env {
            return Some(Err(Draw::DifferentRuleOrLabel));
        }
        Some(match self.lookup_plan(zid) {
            Ok(held) if held.math_update().is_none() => Err(Draw::Invalid),
            Ok(held) => Ok(PostPlan::Stored {
                held,
                cache: started.cache.clone(),
            }),
            Err(reason) => {
                let state = self.stored_stats()?.stored.get()?.get(&zid)?;
                Err(miss(reason, state.load(Ordering::Relaxed), Draw::NoPlan))
            }
        })
    }

    pub(crate) fn live_plan(&self, zid: i32) -> Option<LivePlan> {
        let reason = match self.lookup_plan(zid) {
            Ok(held) => return Some(Ok(held)),
            Err(reason) => reason,
        };
        let state = self.pair_stats()?.pair.get()?.get(&zid)?;
        Some(Err(miss(
            reason,
            state.load(Ordering::Relaxed),
            Draw::NoPair,
        )))
    }

    /// One draw for conversation `zid`, using the exact same active-only
    /// decision as `lookup_plan`. Memory only (`super::draw`).
    pub(crate) fn draw(
        &self,
        zid: i32,
        candidates: &[i32],
        unit: f64,
    ) -> Result<HeldDraw, &'static str> {
        let held = self.lookup_plan(zid)?;
        let started = self.started.get().ok_or("not_started")?;
        draw_held(&started.cache, &held, candidates, unit).map_err(|miss| miss.name())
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
        [
            (
                "conversations",
                started.map_or(0, |s| u64::try_from(s.chains.len()).unwrap_or(u64::MAX)),
            ),
            ("connects", n(|s| &s.connects)),
            ("failures", n(|s| &s.failures)),
            ("reads", n(|s| &s.reads)),
            ("installed", n(|s| &s.installs)),
            ("refused", n(|s| &s.refused)),
        ]
    }
}

/// Parses comma- or newline-separated conversation codes, deduplicated in order.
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

/// Normalized scope identity so endpoints with identical settings and
/// conversation lists share one background loader and cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoaderScopeKey {
    pub(crate) env: String,
    pub(crate) math_env: String,
    pub(crate) rule_digest: [u8; 32],
    pub(crate) cache_bytes: u64,
    pub(crate) max_stale: Duration,
    pub(crate) codes: Vec<String>,
}

/// Everything the loader needs but the conversations' numbers.
pub(crate) struct Start {
    scores: Arc<StoredScores>,
    pair: Option<DivisiveGicParams>,
    connector: Connector,
    env: String,
    math_env: String,
    cache_bytes: u64,
    max_stale: Duration,
    reconcile_interval: Duration,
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
        let Some((rule, pair)) = configured_rule(rule_env, get(rule_env).as_deref()) else {
            return refused("compare_rule");
        };
        let Some(env) = get(ENV_QUEUE_ENV)
            .map(|env| env.trim().to_owned())
            .filter(|env| !env.is_empty())
        else {
            return refused("queue_env");
        };
        if let Some(math_queue_env) = get("POLIS_MATH_QUEUE_ENV")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            && env == math_queue_env
        {
            return refused("queue_env_collision");
        }
        let max_stale = match get(ENV_MAX_STALE_SECS)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            None => DEFAULT_MAX_STALE,
            Some(raw) => match raw.parse::<u64>() {
                Ok(secs) if (1..=3600).contains(&secs) => Duration::from_secs(secs),
                _ => return refused("max_stale_secs"),
            },
        };
        let Ok(connector) = settings.connector() else {
            return refused("database_connection");
        };
        Some(Self {
            pair,
            scores: Arc::new(StoredScores {
                rule_digest: rule_text_digest(&rule),
                started: OnceLock::new(),
            }),
            connector,
            env,
            math_env: math_env.to_owned(),
            cache_bytes: settings.cache_bytes,
            max_stale,
            reconcile_interval: DEFAULT_RECONCILE_INTERVAL,
            backoff,
            log,
        })
    }

    pub(crate) fn scope_key(&self, codes: &[String]) -> LoaderScopeKey {
        let mut sorted: Vec<String> = codes.to_vec();
        sorted.sort();
        sorted.dedup();
        LoaderScopeKey {
            env: self.env.clone(),
            math_env: self.math_env.clone(),
            rule_digest: self.scores.rule_digest,
            cache_bytes: self.cache_bytes,
            max_stale: self.max_stale,
            codes: sorted,
        }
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
    pub(crate) fn with_reconcile_interval(mut self, interval: Duration) -> Self {
        self.reconcile_interval = interval;
        self
    }

    /// Reads the numbers of the conversations `codes` on `pool`, then starts
    /// the loader for them.
    pub(crate) async fn run(self, pool: Arc<db::Pool>, codes: Vec<String>) {
        let mut failures = 0u32;
        let found = loop {
            let asked = codes.clone();
            let read = pool
                .with(move |c| {
                    c.query(CONVERSATIONS, &[&asked])?
                        .iter()
                        .map(|row| Ok(row.try_get::<_, i32>(0)?))
                        .collect::<anyhow::Result<BTreeSet<i32>>>()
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
        };
        self.begin(found, codes.len());
    }

    /// Starts the loader for the conversations numbered `found`.
    fn begin(self, found: BTreeSet<i32>, listed: usize) {
        if found.is_empty() {
            return not_started(&self.log, "no_listed_conversation_exists");
        }
        let chains: BTreeMap<i32, Chain> = found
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
            RoutingWeightsCache::new(self.cache_bytes, chains.values().map(Chain::key))
        else {
            return not_started(&self.log, "cache_bytes_too_small");
        };
        let cache = Arc::new(cache);
        let loader = Loader::new(
            self.connector,
            self.env.clone(),
            chains.values().cloned(),
            Arc::clone(&cache),
        )
        .with_pair(self.pair)
        .with_backoff(self.backoff)
        .with_max_stale(self.max_stale)
        .with_reconcile_interval(self.reconcile_interval)
        .with_log(Arc::clone(&self.log));
        (self.log)(
            &serde_json::json!({
                "event": "routing_weights_starting",
                "env": self.env,
                "math_env": self.math_env,
                "rule_sha256": self.scores.rule_sha256(),
                "conversations_listed": listed,
                "conversations_found": chains.len(),
                "cache_bytes": self.cache_bytes,
            })
            .to_string(),
        );
        let started = Started {
            cache,
            chains,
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

pub(super) fn not_started(log: &LogSink, reason: &str) {
    log(&serde_json::json!({"event": "routing_weights_not_started", "reason": reason}).to_string());
}

/// Where the lines go in production.
pub(crate) fn log() -> LogSink {
    Arc::new(to_stderr)
}

#[cfg(test)]
#[path = "start_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "pair_tests.rs"]
pub(crate) mod pair_tests;
