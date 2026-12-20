//! The loader's start, with no database: which rule is asked for, what each
//! wrong setting does (one line and nothing else), and who may start it.
//! Reading the conversations' numbers and the loader that follows are tested
//! with a database, through the vote shadow
//! (`post_votes_stored_scores_db_tests.rs`).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::routing_weights::cache::PlanRef;
use crate::routing_weights::load::{ENV_CACHE_BYTES, ENV_DATABASE_URL};
use polis_routing_draw::StoredPlan;
use polis_routing_draw::cache::{HeldPlan, StatedUpdate};
use polis_routing_draw::chain::ChainState;
use std::collections::HashMap;
use std::sync::Mutex;

/// The committed conversations: the math engine's priorities and the bytes a
/// job stores for them. The scores side writes and checks the file.
pub(crate) struct Conversation {
    pub(crate) name: String,
    pub(crate) tids: Vec<i32>,
    /// None: the math result has no priorities.
    pub(crate) priorities: Option<String>,
    pub(crate) stored: Vec<u8>,
}

pub(crate) fn conversations() -> Vec<Conversation> {
    let file: serde_json::Value = serde_json::from_str(include_str!(
        "../../../polis-routing-draw/tests/fixtures/stored-scores-1.json"
    ))
    .unwrap();
    file["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            let hex = c["stored"].as_str().unwrap();
            Conversation {
                name: c["name"].as_str().unwrap().into(),
                tids: serde_json::from_value(c["tids"].clone()).unwrap(),
                priorities: Some(&c["priorities"])
                    .filter(|p| !p.is_null())
                    .map(ToString::to_string),
                stored: (0..hex.len() / 2)
                    .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                    .collect(),
            }
        })
        .collect()
}

pub(crate) fn digest() -> [u8; 32] {
    rule_text_digest(&rule_text(None).unwrap())
}

impl StoredScores {
    /// Scores not started yet.
    pub(crate) fn waiting() -> Arc<Self> {
        Arc::new(Self {
            rule_digest: digest(),
            started: OnceLock::new(),
        })
    }

    /// Scores started for conversation `zid`, holding `stored` when given:
    /// the plan's bytes, its math update and its chain's state.
    pub(crate) fn holding(zid: i32, stored: Option<(&[u8], i64, ChainState)>) -> Arc<Self> {
        Self::holding_at(zid, stored, Some(0))
    }

    pub(crate) fn holding_at(
        zid: i32,
        stored: Option<(&[u8], i64, ChainState)>,
        last_vote_timestamp: Option<i64>,
    ) -> Arc<Self> {
        let scores = Self::waiting();
        let chain = Chain {
            zid,
            math_env: "test".into(),
            rule_digest: scores.rule_digest,
        };
        let cache = RoutingWeightsCache::new(64 * 1024 * 1024, [chain.key()]).unwrap();
        if let Some((bytes, order_key, chain_state)) = stored {
            let update = StatedUpdate {
                job_id: [1; 16],
                root_job_id: [2; 16],
                order_key,
                math_tick: Some(order_key),
                output_sha256: [0; 32],
                skipped_updates: Some(0),
                chain_state,
            };
            let plan = StoredPlan::read(bytes).unwrap();
            let held = PlanRef::new(HeldPlan::new(chain.key(), update, plan))
                .with_last_vote_timestamp(last_vote_timestamp);
            let room = cache.reserve(held.charge()).unwrap().unwrap();
            assert_eq!(cache.install(held, room).unwrap(), Ok(false));
        }
        cache.set_verified_deadline(std::time::Instant::now() + Duration::from_secs(60));
        let started = Started {
            cache: Arc::new(cache),
            chains: BTreeMap::from([(zid, chain)]),
            stats: Arc::default(),
            stop: Arc::default(),
        };
        started
            .stats
            .stored
            .set(BTreeMap::from([(zid, Default::default())]))
            .unwrap();
        assert!(scores.started.set(started).is_ok());
        scores
    }

    /// The cache held by somebody else, as the loader holds it to install.
    pub(crate) fn while_locked<T>(&self, f: impl FnOnce() -> T) -> T {
        let _locked = self.started.get().unwrap().cache.locked().unwrap();
        f()
    }

    /// The loader's reads so far.
    #[cfg(feature = "db-tests")]
    pub(crate) fn reads(&self) -> u64 {
        self.counts()[3].1
    }
}

#[cfg(feature = "db-tests")]
impl Start {
    /// A start over a test's own connection.
    pub(crate) fn over(connector: Connector, env: &str, math_env: &str, log: LogSink) -> Self {
        Self::over_with_rule(connector, env, math_env, digest(), log)
    }

    pub(crate) fn over_with_rule(
        connector: Connector,
        env: &str,
        math_env: &str,
        rule_digest: [u8; 32],
        log: LogSink,
    ) -> Self {
        Self {
            pair: None,
            scores: Arc::new(StoredScores {
                rule_digest,
                started: OnceLock::new(),
            }),
            connector,
            env: env.into(),
            math_env: math_env.into(),
            cache_bytes: 64 * 1024 * 1024,
            max_stale: super::DEFAULT_MAX_STALE,
            reconcile_interval: super::DEFAULT_RECONCILE_INTERVAL,
            backoff,
            log,
        }
    }
}

pub(crate) fn lines() -> (LogSink, Arc<Mutex<Vec<serde_json::Value>>>) {
    let lines = Arc::new(Mutex::new(vec![]));
    let sink = {
        let lines = Arc::clone(&lines);
        Arc::new(move |line: &str| {
            lines
                .lock()
                .unwrap()
                .push(serde_json::from_str(line).unwrap());
        })
    };
    (sink, lines)
}

#[test]
fn the_rule_is_named_or_written_out_and_is_one_whose_scores_are_stored() {
    let today = r#"{"rule":"stored-weights/1","params":{},"terms":[]}"#;
    for asked in [
        None,
        Some(""),
        Some("  "),
        Some("stored-weights/1"),
        Some(today),
    ] {
        assert_eq!(rule_text(asked).as_deref(), Some(today), "{asked:?}");
    }
    let uniform = rule_text(Some("uniform/1")).unwrap();
    assert!(uniform.contains("uniform/1"));
    let floor = rule_text(Some("symmetric-gic-floor/2")).unwrap();
    assert_eq!(rule_text(Some(&floor)), Some(floor.clone()));
    for refused in [
        "stored-weights",
        "stored-weights/2",
        "historical/1",
        "symmetric-gic-floor/1",
        "{",
        "{}",
        r#"{"rule": "stored-weights/1","params":{},"terms":[]}"#,
    ] {
        assert_eq!(rule_text(Some(refused)), None, "{refused}");
    }
}

/// Each wrong setting is one line that names the setting and never what it
/// holds, and there is no loader; with no database set there is no line
/// either.
#[test]
fn a_wrong_setting_is_one_line_and_no_loader() {
    let secret = "postgresql://reader:hunter2@db.invalid/polis";
    let settings = |changes: &[(&'static str, &str)]| {
        let mut all: HashMap<&str, String> = HashMap::from([
            (ENV_DATABASE_URL, secret.to_owned()),
            (ENV_QUEUE_ENV, "math-1".to_owned()),
        ]);
        for (key, value) in changes {
            all.insert(key, (*value).to_owned());
        }
        all
    };
    let start = |all: HashMap<&str, String>| {
        let (sink, lines) = lines();
        let start = Start::from_settings(|key| all.get(key).cloned(), "test", sink);
        let lines = lines.lock().unwrap().clone();
        (start.is_some(), lines)
    };
    assert_eq!(start(HashMap::new()), (false, vec![]));
    assert_eq!(start(settings(&[(ENV_DATABASE_URL, " ")])), (false, vec![]));
    for (changes, reason) in [
        (vec![(ENV_CACHE_BYTES, "hunter2")], "cache_bytes"),
        (vec![(ENV_COMPARE_RULE, "hunter2/1")], "compare_rule"),
        (vec![(ENV_QUEUE_ENV, "")], "queue_env"),
        // No test process has the settings a verified connection needs.
        (vec![(ENV_DATABASE_URL, "hunter2")], "database_connection"),
    ] {
        let (started, lines) = start(settings(&changes));
        assert!(!started, "{reason}");
        assert_eq!(
            lines,
            [serde_json::json!({"event": "routing_weights_not_started", "reason": reason})]
        );
    }
}

/// The loader's start is called from one place, the shadow role's own start,
/// through the vote observer, which the main role never builds.
#[test]
fn only_the_vote_shadow_starts_the_loader() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![src.clone(), src.join("routing_weights")]
        .into_iter()
        .flat_map(|dir| std::fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "rs"))
        .filter(|path| !path.to_str().unwrap().ends_with("_tests.rs"))
        .collect::<Vec<_>>();
    files.sort();
    let naming = |word: &str| -> Vec<String> {
        files
            .iter()
            .filter(|path| {
                std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .any(|line| line.contains(word) && !line.trim_start().starts_with("//"))
            })
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        naming("start_stored_scores("),
        ["post_votes_observe.rs", "shadow.rs"]
    );
    assert_eq!(naming("Start::from_settings("), ["post_votes_observe.rs"]);
    assert_eq!(naming("Loader::new("), ["start.rs"]);
    assert_eq!(naming("spawn(loader)"), ["start.rs"]);
}
