//! What the routing weights job is configured with. Every value is a
//! setting, read once at start; none is a clock.
use anyhow::{Context, Result, anyhow, ensure};
use polis_queue_adapter::jobs::math::store::{ChainKey, check_code_digest};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::capture::{CaptureLimits, DEFAULT_PROJECTION_LIMIT};
use polis_routing_plan::{RuleConfig, SourceLimits};
use serde_json::json;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::time::Duration;

/// The schema of a chain's identity, whose SHA-256 is its chain key.
pub const CHAIN_SCHEMA: &str = "polis-math.routing-chain/1";

/// The most conversations one worker may list.
pub const MAX_CONVERSATIONS: usize = 1000;

/// The conversations whose routing weights are kept: their internal ids,
/// separated by commas. Required; never every conversation.
pub const ENV_CONVERSATIONS: &str = "POLIS_JOBS_ROUTING_CONVERSATIONS";
/// The rules, one per line, each the rule's canonical plain text, then a tab
/// and its count policy when the rule reads base counts.
pub const ENV_RULES: &str = "POLIS_JOBS_ROUTING_RULES";
/// How many math updates must pass before a chain is due again (k, at least
/// 1; default 1, every update the worker can take). Counted in updates.
pub const ENV_EVERY_UPDATES: &str = "POLIS_JOBS_ROUTING_EVERY_UPDATES";
/// The largest capture accepted, in bytes of its JSON text; a larger one is a
/// refused capture.
pub const ENV_MAX_CAPTURE_BYTES: &str = "POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES";
/// The served math label (`math_main.math_env`) whose updates are read.
pub const ENV_MATH_ENV: &str = "POLIS_JOBS_ROUTING_MATH_ENV";
/// The code identity the worker runs (40 to 64 lowercase hex); a chain whose
/// newest result names another starts again.
pub const ENV_CODE_DIGEST: &str = "POLIS_JOBS_ROUTING_CODE_DIGEST";

/// The routing weights job's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutingSettings {
    /// The queue's environment.
    pub env: String,
    /// The served math label.
    pub math_env: String,
    /// The listed conversations.
    pub conversations: BTreeSet<i32>,
    /// The rules, each its own chain per conversation.
    pub rules: Vec<RuleConfig>,
    /// k: a chain is due when the stored `math_tick` has moved at least this
    /// many updates past the newest tick it admitted or refused.
    pub every_updates: u32,
    /// The largest capture accepted, in bytes.
    pub max_capture_bytes: i32,
    /// The routing plan's limits, which the decode is held to.
    pub source_limits: SourceLimits,
    /// The code identity.
    pub code_digest: String,
}

impl RoutingSettings {
    /// Checks every value.
    pub fn check(&self) -> Result<()> {
        ensure!(!self.env.is_empty(), "routing settings: no queue env");
        ensure!(!self.math_env.is_empty(), "routing settings: no math label");
        ensure!(
            (1..=MAX_CONVERSATIONS).contains(&self.conversations.len()),
            "routing settings: 1 to {MAX_CONVERSATIONS} conversations must be listed"
        );
        ensure!(!self.rules.is_empty(), "routing settings: no rule");
        let digests: BTreeSet<[u8; 32]> = self.rules.iter().map(RuleConfig::digest).collect();
        ensure!(
            digests.len() == self.rules.len(),
            "routing settings: a rule is listed twice"
        );
        ensure!(
            self.every_updates >= 1,
            "routing settings: k must be at least 1"
        );
        ensure!(
            self.max_capture_bytes > 0,
            "routing settings: the capture limit must be positive"
        );
        check_code_digest(&self.code_digest)
            .map_err(|_| anyhow!("routing settings: the code identity is 40 to 64 lowercase hex"))
    }

    /// Reads the settings from the environment (`get`), for the queue's
    /// environment `env`.
    pub fn from_env(env: &str, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let required = |name: &str| {
            get(name)
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| anyhow!("{name} is required"))
        };
        let mut conversations = BTreeSet::new();
        for part in required(ENV_CONVERSATIONS)?.split(',') {
            let zid: i32 = part
                .trim()
                .parse()
                .with_context(|| format!("{ENV_CONVERSATIONS}: not a conversation id"))?;
            ensure!(zid > 0, "{ENV_CONVERSATIONS}: not a conversation id");
            ensure!(
                conversations.insert(zid),
                "{ENV_CONVERSATIONS}: {zid} is listed twice"
            );
        }
        let mut rules = Vec::new();
        for line in required(ENV_RULES)?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let (plain, policy) = match line.split_once('\t') {
                Some((plain, policy)) => (plain, Some(policy.trim())),
                None => (line, None),
            };
            let rule = RuleConfig::parse(plain.trim(), policy)
                .map_err(|e| anyhow!("{ENV_RULES}: a rule is refused: {e:?}"))?;
            rules.push(rule);
        }
        let every_updates = match get(ENV_EVERY_UPDATES) {
            None => 1,
            Some(v) => v
                .trim()
                .parse()
                .with_context(|| format!("{ENV_EVERY_UPDATES}: not a count"))?,
        };
        let max_capture_bytes = match get(ENV_MAX_CAPTURE_BYTES) {
            None => DEFAULT_PROJECTION_LIMIT,
            Some(v) => v
                .trim()
                .parse()
                .with_context(|| format!("{ENV_MAX_CAPTURE_BYTES}: not a size"))?,
        };
        let settings = Self {
            env: env.to_owned(),
            math_env: required(ENV_MATH_ENV)?,
            conversations,
            rules,
            every_updates,
            max_capture_bytes,
            source_limits: SourceLimits::default(),
            code_digest: required(ENV_CODE_DIGEST)?,
        };
        settings.check()?;
        Ok(settings)
    }

    /// A chain's key: the SHA-256 of its identity, the conversation, the
    /// served math label, the kind and the rule's digest (the rule's
    /// canonical text). k and the code identity are not part of it: they are
    /// recorded on every admission.
    pub fn chain_key(&self, zid: i32, rule: &RuleConfig) -> ChainKey {
        ChainKey::of(&canonical_json(&json!({
            "schema": CHAIN_SCHEMA,
            "zid": zid,
            "math_env": self.math_env,
            "kind": crate::KIND.name(),
            "rule_sha256": rule_hex(rule),
        })))
    }

    /// The limits of a capture read.
    pub fn capture_limits(&self) -> CaptureLimits {
        CaptureLimits {
            projection_bytes: self.max_capture_bytes,
            statement_timeout: Duration::from_secs(2),
        }
    }

    /// The listed conversation and rule of a chain key, if it is one of ours.
    pub fn rule_of(&self, zid: i32, key: &ChainKey) -> Option<&RuleConfig> {
        self.rules.iter().find(|r| &self.chain_key(zid, r) == key)
    }

    /// Every (conversation, chain key) this worker keeps.
    pub fn chains(&self) -> Vec<(i32, ChainKey)> {
        let mut out = Vec::new();
        for zid in &self.conversations {
            for rule in &self.rules {
                out.push((*zid, self.chain_key(*zid, rule)));
            }
        }
        out
    }
}

/// A rule's digest as 64 lowercase hex.
pub fn rule_hex(rule: &RuleConfig) -> String {
    let mut s = String::with_capacity(64);
    for b in rule.digest() {
        // Writing into a String cannot fail.
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const CODE: &str = "0123456789abcdef0123456789abcdef01234567";

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k: &str| m.get(k).cloned()
    }

    #[test]
    fn settings_read_the_listed_conversations_rules_and_k() {
        let stored = RuleConfig::StoredWeights1.to_plain();
        let uniform = RuleConfig::Uniform1.to_plain();
        let rules = format!("{stored}\n{uniform}\n");
        let s = RoutingSettings::from_env(
            "test",
            env(&[
                (ENV_CONVERSATIONS, "3, 1,2"),
                (ENV_RULES, &rules),
                (ENV_EVERY_UPDATES, "4"),
                (ENV_MATH_ENV, "prod"),
                (ENV_CODE_DIGEST, CODE),
            ]),
        );
        let s = match s {
            Ok(s) => s,
            Err(e) => panic!("{e}"),
        };
        assert_eq!(s.conversations, [1, 2, 3].into_iter().collect());
        assert_eq!(
            s.rules,
            vec![RuleConfig::StoredWeights1, RuleConfig::Uniform1]
        );
        assert_eq!(s.every_updates, 4);
        assert_eq!(s.max_capture_bytes, DEFAULT_PROJECTION_LIMIT);
        assert_eq!(s.chains().len(), 6);
        // One key per conversation and rule, and the key names its rule.
        let keys: BTreeSet<_> = s.chains().into_iter().map(|(_, k)| k).collect();
        assert_eq!(keys.len(), 6);
        let k = s.chain_key(2, &RuleConfig::Uniform1);
        assert_eq!(s.rule_of(2, &k), Some(&RuleConfig::Uniform1));
        assert_eq!(s.rule_of(3, &k), None);
    }

    #[test]
    fn settings_refuse_no_list_a_zero_k_and_a_bad_code_identity() {
        let stored = RuleConfig::StoredWeights1.to_plain();
        let base = [
            (ENV_CONVERSATIONS, "1"),
            (ENV_RULES, stored.as_str()),
            (ENV_MATH_ENV, "prod"),
            (ENV_CODE_DIGEST, CODE),
        ];
        assert!(RoutingSettings::from_env("test", env(&base)).is_ok());
        let without = |name: &str| -> Vec<(&str, &str)> {
            base.iter().copied().filter(|(k, _)| *k != name).collect()
        };
        assert!(RoutingSettings::from_env("test", env(&without(ENV_CONVERSATIONS))).is_err());
        assert!(RoutingSettings::from_env("test", env(&without(ENV_RULES))).is_err());
        let mut zero = base.to_vec();
        zero.push((ENV_EVERY_UPDATES, "0"));
        assert!(RoutingSettings::from_env("test", env(&zero)).is_err());
        let mut twice = without(ENV_CONVERSATIONS);
        twice.push((ENV_CONVERSATIONS, "1,1"));
        assert!(RoutingSettings::from_env("test", env(&twice)).is_err());
        let mut code = without(ENV_CODE_DIGEST);
        code.push((ENV_CODE_DIGEST, "not hex"));
        assert!(RoutingSettings::from_env("test", env(&code)).is_err());
        let mut rule = without(ENV_RULES);
        rule.push((ENV_RULES, "no such rule"));
        assert!(RoutingSettings::from_env("test", env(&rule)).is_err());
    }
}
