//! What the routing weights job is configured with. Every value is a
//! setting, read once at start; none is a clock. The code identity is not a
//! setting: it is built in (`crate::CODE_DIGEST`).
use crate::capture::DEFAULT_MAX_CAPTURE_BYTES;
use anyhow::{Context, Result, anyhow, ensure};
use polis_queue_adapter::jobs::math::store::ChainKey;
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::shadow;
use polis_routing_draw::{chain::chain_identity, params::EarlyTerm, resolve, rule_text_digest};
use polis_routing_plan::{DivisiveGicParams, RuleConfig, SourceLimits};
use serde_json::json;
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// The schema of a chain's identity, whose SHA-256 is its chain key.
pub const CHAIN_SCHEMA: &str = "polis-math.routing-chain/1";

/// The most conversations one worker may list.
pub const MAX_CONVERSATIONS: usize = 1000;

/// The conversations whose routing weights are kept: their internal ids,
/// separated by commas. Required; never every conversation.
pub const ENV_CONVERSATIONS: &str = "POLIS_JOBS_ROUTING_CONVERSATIONS";
/// One canonical rule per line. The paired rule has a fixed count policy
/// and also accepts the older line with that policy after a tab.
pub const ENV_RULES: &str = "POLIS_JOBS_ROUTING_RULES";
/// How many math updates must pass before a chain is due again (k, at least
/// 1; default 1, every update the worker can take). Counted in updates.
pub const ENV_EVERY_UPDATES: &str = "POLIS_JOBS_ROUTING_EVERY_UPDATES";
/// The largest routing capture accepted, in bytes of its JSON text (the
/// seven keys the plan reads); a larger one is a refused capture.
pub const ENV_MAX_CAPTURE_BYTES: &str = "POLIS_JOBS_ROUTING_MAX_CAPTURE_BYTES";
/// The served math label (`math_main.math_env`) whose updates are read.
pub const ENV_MATH_ENV: &str = "POLIS_JOBS_ROUTING_MATH_ENV";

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
}

/// Explicit approval to sample this shadow for the listed conversations.
/// An unset or empty value means no source.
pub const ENV_SHADOW: &str = "POLIS_JOBS_ROUTING_SHADOW_ENV";

/// Worker configuration. Keep the original projection-only rule API intact.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreSettings {
    common: Box<RoutingSettings>,
    pub pairs: Vec<DivisiveGicParams>,
    shadow: Option<String>,
}

impl std::ops::Deref for ScoreSettings {
    type Target = RoutingSettings;
    fn deref(&self) -> &Self::Target {
        &self.common
    }
}

impl From<RoutingSettings> for ScoreSettings {
    fn from(common: RoutingSettings) -> Self {
        Self {
            common: Box::new(common),
            pairs: vec![],
            shadow: None,
        }
    }
}

impl ScoreSettings {
    pub fn from_env(env: &str, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let mut pairs = Vec::new();
        let common = RoutingSettings::parse(env, &get, Some(&mut pairs))?;
        let shadow = if pairs.is_empty() {
            None
        } else {
            get(ENV_SHADOW).filter(|v| shadow::config::valid_env(v))
        };
        Ok(Self {
            common: Box::new(common),
            pairs,
            shadow,
        })
    }

    pub fn approved_shadow(&self, zid: i32) -> Option<&str> {
        self.shadow
            .as_deref()
            .filter(|_| self.conversations.contains(&zid))
    }

    pub fn pair_key(&self, zid: i32, pair: &DivisiveGicParams) -> ChainKey {
        let digest = rule_text_digest(&pair.to_plain());
        ChainKey::of(chain_identity(zid, &self.math_env, &digest).as_bytes())
    }

    pub fn chains(&self) -> Vec<(i32, ChainKey)> {
        let mut chains = self.common.chains();
        for &zid in &self.conversations {
            for pair in &self.pairs {
                chains.push((zid, self.pair_key(zid, pair)));
            }
        }
        chains
    }
}

impl RoutingSettings {
    /// Checks every value.
    pub fn check(&self) -> Result<()> {
        self.check_rules(0)
    }

    fn check_rules(&self, paired: usize) -> Result<()> {
        ensure!(!self.env.is_empty(), "routing settings: no queue env");
        ensure!(!self.math_env.is_empty(), "routing settings: no math label");
        ensure!(
            (1..=MAX_CONVERSATIONS).contains(&self.conversations.len()),
            "routing settings: 1 to {MAX_CONVERSATIONS} conversations must be listed"
        );
        ensure!(
            paired > 0 || !self.rules.is_empty(),
            "routing settings: no rule"
        );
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
        Ok(())
    }

    /// Reads the settings from the environment (`get`), for the queue's
    /// environment `env`.
    pub fn from_env(env: &str, get: impl Fn(&str) -> Option<String>) -> Result<Self> {
        Self::parse(env, &get, None)
    }

    fn parse(
        env: &str,
        get: &impl Fn(&str) -> Option<String>,
        mut pairs: Option<&mut Vec<DivisiveGicParams>>,
    ) -> Result<Self> {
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
                Some((plain, policy)) => (plain, Some(policy)),
                None => (line, None),
            };
            if let Some(pairs) = pairs.as_deref_mut()
                && let Ok(pair) = DivisiveGicParams::from_plain(plain)
            {
                let policy = policy.unwrap_or(DivisiveGicParams::COUNT_POLICY.name());
                resolve(DivisiveGicParams::NAME, policy)
                    .map_err(|_| anyhow!("{ENV_RULES}: invalid paired count policy"))?;
                ensure!(
                    matches!(
                        pair.settings().early,
                        EarlyTerm::Spread | EarlyTerm::Extremity { n: 2, .. }
                    ),
                    "{ENV_RULES}: unsupported fitted component count"
                );
                ensure!(!pairs.contains(&pair), "{ENV_RULES}: duplicate paired rule");
                pairs.push(pair);
                continue;
            }
            let rule = RuleConfig::parse(plain.trim(), policy.map(str::trim))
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
            None => DEFAULT_MAX_CAPTURE_BYTES,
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
        };
        settings.check_rules(pairs.map_or(0, |p| p.len()))?;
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
        assert_eq!(s.max_capture_bytes, DEFAULT_MAX_CAPTURE_BYTES);
        assert_eq!(s.chains().len(), 6);
        // One key per conversation and rule, and the key names its rule.
        let keys: BTreeSet<_> = s.chains().into_iter().map(|(_, k)| k).collect();
        assert_eq!(keys.len(), 6);
        let k = s.chain_key(2, &RuleConfig::Uniform1);
        assert_eq!(s.rule_of(2, &k), Some(&RuleConfig::Uniform1));
        assert_eq!(s.rule_of(3, &k), None);
    }

    #[test]
    fn settings_refuse_no_list_and_a_zero_k() {
        let stored = RuleConfig::StoredWeights1.to_plain();
        let base = [
            (ENV_CONVERSATIONS, "1"),
            (ENV_RULES, stored.as_str()),
            (ENV_MATH_ENV, "prod"),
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
        let mut rule = without(ENV_RULES);
        rule.push((ENV_RULES, "no such rule"));
        assert!(RoutingSettings::from_env("test", env(&rule)).is_err());
    }
}

#[cfg(test)]
mod paired_tests {
    use super::*;
    use polis_routing_draw::{DivisiveGicSettings, chain::routing_chain_key_of_rule_text};

    #[test]
    fn paired_lines_require_complete_canonical_settings_and_lag_zero() -> Result<()> {
        let parse = |rule: &str| {
            ScoreSettings::from_env("test", |key| match key {
                ENV_RULES => Some(rule.to_owned()),
                ENV_CONVERSATIONS => Some("7".into()),
                ENV_MATH_ENV => Some("example".into()),
                ENV_SHADOW => Some("shadow-test".into()),
                _ => None,
            })
        };
        let plain = DivisiveGicParams::default().to_plain();
        let line = format!("{plain}\tbase-counts:lag-0");
        for bad in [
            "divisive-gic/1".into(),
            format!("{plain}\t"),
            format!("{line}\tbase-counts:lag-0"),
            format!("{plain}\n{line}"),
            line.replace("lag-0", "lag-1"),
        ] {
            assert!(parse(&bad).is_err());
        }
        for text in [&plain, &line] {
            assert!(parse(&format!(" {text}")).is_err());
            assert!(parse(&format!("{text} ")).is_err());
            assert!(parse(&format!("{text}\n{text}")).is_err());
            let unsupported = text.replace(
                r#""early":"spread""#,
                r#""early":{"extremity":{"n":3,"r":1.0}}"#,
            );
            assert!(parse(&unsupported).is_err());
        }
        let extremity = DivisiveGicParams::new(DivisiveGicSettings {
            early: EarlyTerm::Extremity { n: 2, r: 1.0 },
            ..DivisiveGicParams::default().settings()
        })
        .map_err(|_| anyhow!("extremity settings"))?;
        let both = parse(&format!("{plain}\n{}", extremity.to_plain()))?;
        assert_eq!(both.pairs, [DivisiveGicParams::default(), extremity]);
        assert_eq!(
            both,
            parse(&format!(
                "{line}\n{}\tbase-counts:lag-0",
                extremity.to_plain()
            ))?
        );
        let settings = parse(&plain)?;
        let explicit = parse(&line)?;
        assert_eq!(settings, explicit);
        assert_eq!(settings.chains(), explicit.chains());
        assert_eq!(
            settings.chains()[0].1.as_str(),
            routing_chain_key_of_rule_text(7, "example", &plain).to_hex()
        );
        assert_eq!(settings.approved_shadow(7), Some("shadow-test"));
        assert!(settings.approved_shadow(8).is_none());
        let other = DivisiveGicParams::new(DivisiveGicSettings {
            h: 9,
            ..DivisiveGicParams::default().settings()
        })
        .map_err(|_| anyhow!("settings"))?;
        assert_ne!(settings.pair_key(7, &other), settings.chains()[0].1);
        let old = RuleConfig::StoredWeights1.to_plain();
        assert_eq!(parse(&format!("{old}\n{line}"))?.chains().len(), 2);
        assert!(parse(&old)?.approved_shadow(7).is_none());
        Ok(())
    }
}
