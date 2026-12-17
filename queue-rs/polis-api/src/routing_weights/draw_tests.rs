//! One draw over a held plan: the comment with the facts read with the plan,
//! or a named miss for which the caller draws today's way; never a wait, a
//! read or a clock.

use super::cache::{PlanRef, RoutingWeightsCache};
use super::draw::{HeldDraw, Miss, draw};
use super::load::Chain;
use polis_routing_draw::cache::{HeldPlan, MissReason, StatedUpdate};
use polis_routing_draw::chain::ChainState;
use polis_routing_draw::{Fallback, StoredPlan};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Stored plans and the draws the plans as built made from them, for every
/// rule the stored form carries. The rule side writes the file (the draw
/// crate's README says how); nothing in this crate can build a plan.
// Every draw is made again through the loader, by its database tests.
#[cfg_attr(not(feature = "db-tests"), allow(dead_code))]
pub(super) struct StoredDraws {
    pub(super) units: Vec<f64>,
    pub(super) plans: Vec<StoredCase>,
}

#[cfg_attr(not(feature = "db-tests"), allow(dead_code))]
pub(super) struct StoredCase {
    pub(super) name: String,
    pub(super) stored: Vec<u8>,
    pub(super) cases: Vec<Value>,
}

impl StoredDraws {
    pub(super) fn read() -> Self {
        let v: Value = serde_json::from_str(include_str!(
            "../../../polis-routing-draw/tests/fixtures/stored-draws-1.json"
        ))
        .unwrap();
        let units = v["unit_bits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| f64::from_bits(u64::from_str_radix(u.as_str().unwrap(), 16).unwrap()))
            .collect();
        let plans = v["plans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let hex = p["stored"].as_str().unwrap();
                StoredCase {
                    name: p["name"].as_str().unwrap().into(),
                    stored: (0..hex.len() / 2)
                        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                        .collect(),
                    cases: p["cases"].as_array().unwrap().clone(),
                }
            })
            .collect();
        Self { units, plans }
    }
}

impl StoredCase {
    /// The chain that would store this plan, for conversation `zid`.
    pub(super) fn chain(&self, zid: i32) -> Chain {
        Chain {
            zid,
            math_env: "prod".into(),
            rule_digest: *StoredPlan::read(&self.stored).unwrap().rule_digest(),
        }
    }

    /// Every committed draw of this plan, made again through `draw`: the same
    /// comment or the same refusal by name, and the same receipts. Returns
    /// how many drew a comment.
    #[cfg_attr(not(feature = "db-tests"), allow(dead_code))]
    pub(super) fn check(
        &self,
        units: &[f64],
        mut draw: impl FnMut(&[i32], f64) -> Result<HeldDraw, Miss>,
    ) -> usize {
        let mut drew = 0;
        for case in &self.cases {
            let candidates: Vec<i32> = serde_json::from_value(case["candidates"].clone()).unwrap();
            let mut receipts = Sha256::new();
            let mut draws = vec![];
            for unit in units {
                match draw(&candidates, *unit) {
                    Ok(d) => {
                        drew += 1;
                        receipts.update(d.drawn().to_plain());
                        draws.push(json!(d.tid()));
                    }
                    Err(miss) => {
                        assert!(matches!(miss, Miss::Refused(_)), "{miss:?}");
                        receipts.update(miss.name());
                        draws.push(json!(miss.name()));
                    }
                }
                receipts.update("\n");
            }
            assert_eq!(case["draws"], json!(draws), "{}", self.name);
            let digest = polis_routing_draw::chain::hex(&receipts.finalize());
            assert_eq!(case["receipts_sha256"], json!(digest), "{}", self.name);
        }
        drew
    }
}

/// A cache holding `case`'s plan for conversation 1, at math update 7 with
/// three updates skipped.
fn holding(case: &StoredCase) -> (RoutingWeightsCache, Chain) {
    let chain = case.chain(1);
    let cache = RoutingWeightsCache::new(16 * 1024 * 1024, [chain.key()]).unwrap();
    let held = PlanRef::new(HeldPlan::new(
        chain.key(),
        StatedUpdate {
            job_id: [1; 16],
            root_job_id: [2; 16],
            order_key: 7,
            math_tick: Some(7),
            output_sha256: Sha256::digest(&case.stored).into(),
            skipped_updates: Some(3),
            chain_state: ChainState::Stopped,
        },
        StoredPlan::read(&case.stored).unwrap(),
    ));
    let reserved = cache.reserve(held.charge()).unwrap().unwrap();
    assert_eq!(cache.install(held, reserved).unwrap(), Ok(false));
    cache.set_verified_deadline(Instant::now() + Duration::from_secs(60));
    (cache, chain)
}

fn named(name: &str) -> StoredCase {
    let mut plans = StoredDraws::read().plans;
    let at = plans.iter().position(|p| p.name == name).unwrap();
    plans.swap_remove(at)
}

#[test]
fn a_held_plan_draws_with_the_facts_read_with_it() {
    let (cache, chain) = holding(&named("stored-weights"));
    let d = draw(&cache, &chain, &[1_000_000, 1_000_001], 0.75).unwrap();
    assert_eq!(d.tid(), 1_000_001);
    assert_eq!(d.update().order_key, 7);
    assert_eq!(d.update().skipped_updates, Some(3));
    assert_eq!(d.update().chain_state, ChainState::Stopped);
}

/// With nothing loaded, or nothing configured, the answer is a named miss.
#[test]
fn no_weights_loaded_draws_todays_way() {
    let case = named("uniform");
    let chain = case.chain(1);
    let cache = RoutingWeightsCache::new(16 * 1024 * 1024, [chain.key()]).unwrap();
    let miss = draw(&cache, &chain, &[1, 2], 0.5).unwrap_err();
    assert_eq!(miss, Miss::Lookup(MissReason::NoPlan));
    assert_eq!(miss.name(), "no_plan");
    let miss = draw(&cache, &case.chain(2), &[1, 2], 0.5).unwrap_err();
    assert_eq!(miss.name(), "not_configured");
    assert_eq!(cache.counts().no_plan.load(Ordering::Relaxed), 1);
    assert_eq!(cache.counts().not_configured.load(Ordering::Relaxed), 1);
}

/// What the stored plan's rule says of a comment with no stored score:
/// `stored-weights/1` counts it as 1, as today's draw does; the floor refuses
/// one newer than the plan, and the caller draws today's way.
#[test]
fn a_comment_with_no_stored_score_follows_the_stored_plans_rule() {
    let newer = [1_000_000, 1_000_001];
    let (cache, chain) = holding(&named("stored-weights"));
    let d = draw(&cache, &chain, &newer, 0.25).unwrap();
    assert_eq!((d.tid(), d.drawn().probability()), (1_000_000, 0.5));
    let (cache, chain) = holding(&named("floor-exclude-meta"));
    let miss = draw(&cache, &chain, &newer, 0.25).unwrap_err();
    assert_eq!(miss, Miss::Refused(Fallback::NeedsBaseline));
    assert_eq!(miss.name(), "needs_baseline");
    assert_eq!(cache.counts().refused.load(Ordering::Relaxed), 1);
}

/// While the loader holds the lock every draw misses at once, and draws
/// again when the lock is free. The sources of the request's side take no
/// blocking lock: `draw.rs` names none, and `lookup` is `try_lock`.
#[test]
fn request_never_takes_a_blocking_lock() {
    let (cache, chain) = holding(&named("stored-weights"));
    let cache = Arc::new(cache);
    let held = cache.locked().unwrap();
    let (c, ch) = (Arc::clone(&cache), chain.clone());
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        let start = Instant::now();
        let busy = (0..1000)
            .filter(|_| draw(&c, &ch, &[1, 2], 0.5) == Err(Miss::Lookup(MissReason::LockBusy)))
            .count();
        let _ = tx.send((busy, start.elapsed()));
    });
    // A draw that waits for the lock fails here by the limit; the lock is let
    // go before anything is asserted, so nothing hangs.
    let answered = rx.recv_timeout(Duration::from_secs(5));
    drop(held);
    t.join().unwrap();
    let (busy, took) = answered.expect("no answer while the lock was held: a draw waited for it");
    assert_eq!(busy, 1000);
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert!(draw(&cache, &chain, &[1, 2], 0.5).is_ok());
    for name in ["lock()", "locked(", "reserve(", "install(", "reclaim("] {
        assert!(!code(include_str!("draw.rs")).contains(name), "{name}");
    }
}

/// A source's code without its comment lines.
fn code(source: &str) -> String {
    source
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Many draws, misses among them, change nothing the cache holds, and the
/// source names no loader, connection, channel or thread to start a read by.
#[test]
fn request_never_triggers_a_read() {
    let (cache, chain) = holding(&named("stored-weights"));
    let used = cache.locked().unwrap().budget().used();
    for i in 0..5_000 {
        let _ = draw(&cache, &chain, &[1, 2, i], 0.5);
    }
    assert_eq!(cache.locked().unwrap().budget().used(), used);
    let code = code(include_str!("draw.rs"));
    for name in [
        "Loader",
        "Stats",
        "Sender",
        "mpsc",
        "Client",
        "query",
        "Connector",
        "spawn",
        "async",
        "notify",
    ] {
        assert!(!code.contains(name), "draw.rs names {name}");
    }
}

/// Verification expiry uses a monotonic deadline only (never wall clock),
/// keeps serving within the verified window, and misses once the deadline passes.
#[test]
fn verification_deadline_is_monotonic_never_wall_clock() {
    for (file, source) in [
        ("draw.rs", include_str!("draw.rs")),
        ("cache.rs", include_str!("cache.rs")),
    ] {
        assert!(
            !code(source).contains("SystemTime"),
            "{file} names SystemTime"
        );
    }
    assert!(!code(include_str!("draw.rs")).contains("Instant"));
    let (cache, chain) = holding(&named("stored-weights"));
    let first = draw(&cache, &chain, &[1, 2], 0.5);
    std::thread::sleep(Duration::from_millis(20));
    assert!(first.is_ok());
    assert_eq!(draw(&cache, &chain, &[1, 2], 0.5), first);
    cache.set_verified_deadline(Instant::now() + Duration::from_millis(30));
    std::thread::sleep(Duration::from_millis(50));
    assert!(cache.is_stale());
    assert!(draw(&cache, &chain, &[1, 2], 0.5).is_err());
}
