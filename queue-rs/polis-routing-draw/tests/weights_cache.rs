//! The cache of stored routing plans, the chain key and the notification,
//! and the reader's charge: held plans replaced only by newer results of
//! their chain, nothing timed, every byte charged.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use polis_routing_draw::cache::{
    CACHE_FIXED, ENTRY_OVERHEAD, HeldPlan, Installed, Lookup, MissReason, PlanCache, PlanHandle,
    RETRY_BASE_NS, RETRY_CAP_NS, Refused, SLOT_OVERHEAD, StatedUpdate, WeightsKey, retry_delay_ns,
};
use polis_routing_draw::chain::{
    ChainKey, ChainState, NOTIFY_SCHEMA, Notice, chain_identity, hex, routing_chain_key,
};
use polis_routing_draw::{ParamSet, STORED_FORMAT, StoredPlan, rule_text_digest};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// A stored-weights plan's bytes, written by hand in the stored layout:
/// `n` comments from id 1, each weight a number.
pub fn stored_weights_bytes(source: &str, n: u32) -> Vec<u8> {
    let plain = ParamSet::StoredWeights1.to_plain();
    let mut b = vec![STORED_FORMAT.len() as u8];
    b.extend_from_slice(STORED_FORMAT.as_bytes());
    b.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    b.extend_from_slice(plain.as_bytes());
    b.extend_from_slice(&rule_text_digest(&plain));
    b.push(0);
    b.extend_from_slice(&(source.len() as u32).to_be_bytes());
    b.extend_from_slice(source.as_bytes());
    b.push(1);
    let map_source = "math-engine:comment-priorities";
    b.extend_from_slice(&(map_source.len() as u32).to_be_bytes());
    b.extend_from_slice(map_source.as_bytes());
    b.push(0);
    b.extend_from_slice(&n.to_be_bytes());
    for id in 1..=n {
        b.extend_from_slice(&id.to_be_bytes());
        b.push(0);
        b.extend_from_slice(&(f64::from(id) * 0.5).to_bits().to_be_bytes());
    }
    b
}

#[derive(Clone, Debug, PartialEq)]
struct Handle(Arc<HeldPlan>);
impl PlanHandle for Handle {
    fn held(&self) -> &HeldPlan {
        &self.0
    }
    fn sole_owner(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }
}

fn key(zid: i32) -> WeightsKey {
    WeightsKey {
        zid,
        chain_key: routing_chain_key(
            zid,
            "prod",
            &rule_text_digest(&ParamSet::StoredWeights1.to_plain()),
        ),
    }
}

fn job(n: u8) -> [u8; 16] {
    [n; 16]
}

fn held(key: WeightsKey, job_n: u8, root_n: u8, order_key: i64, state: ChainState) -> Handle {
    let bytes = stored_weights_bytes(&format!("plan-source/1:{order_key}"), 20);
    Handle(Arc::new(HeldPlan::new(
        key,
        StatedUpdate {
            job_id: job(job_n),
            root_job_id: job(root_n),
            order_key,
            output_sha256: Sha256::digest(&bytes).into(),
            chain_state: state,
        },
        StoredPlan::read(&bytes).unwrap(),
    )))
}

fn cache(keys: &[WeightsKey]) -> PlanCache<Handle> {
    PlanCache::new(8 * 1024 * 1024, keys.iter().copied()).unwrap()
}

fn install(c: &mut PlanCache<Handle>, h: Handle) -> Installed<Handle> {
    let r = c.try_reserve(h.held().charge()).unwrap();
    c.install(h, r)
}

fn order_of(c: &PlanCache<Handle>, k: &WeightsKey) -> Option<i64> {
    match c.lookup(k) {
        Lookup::Hit(h) => Some(h.held().update().order_key),
        Lookup::Miss(_) => None,
    }
}

/// An older order key of the same chain root never replaces a newer one; a
/// newer one does; a result of another root (the chain that started again
/// after its math update went backwards, chosen by the read) does, whatever
/// its order key; the same result twice is refused as unchanged. Every
/// refusal gives the reservation back whole.
#[test]
fn older_order_key_superseded() {
    let k = key(7);
    let mut c = cache(&[k]);
    assert!(matches!(
        install(&mut c, held(k, 1, 1, 5, ChainState::Active)),
        Installed::Held { replaced: false }
    ));
    assert!(matches!(
        install(&mut c, held(k, 2, 1, 7, ChainState::Active)),
        Installed::Held { replaced: true }
    ));
    assert_eq!(order_of(&c, &k), Some(7));
    let used = c.budget().used();
    for (h, reason) in [
        (held(k, 3, 1, 6, ChainState::Active), Refused::Older),
        (held(k, 4, 1, 7, ChainState::Active), Refused::Older),
        (held(k, 2, 1, 7, ChainState::Active), Refused::Unchanged),
    ] {
        match install(&mut c, h) {
            Installed::Refused {
                reservation,
                reason: r,
                ..
            } => {
                assert_eq!(r, reason);
                c.release(reservation);
            }
            Installed::Held { .. } => panic!("an older or the same result was held"),
        }
        assert_eq!(c.budget().used(), used);
    }
    assert_eq!(order_of(&c, &k), Some(7));
    // The tick went down; a new root's first result is served.
    assert!(matches!(
        install(&mut c, held(k, 9, 9, 2, ChainState::Active)),
        Installed::Held { replaced: true }
    ));
    assert_eq!(order_of(&c, &k), Some(2));
}

/// A stopped chain's result is held with its state, and served.
#[test]
fn stopped_chain_keeps_serving_its_newest_result() {
    let k = key(3);
    let mut c = cache(&[k]);
    assert!(matches!(
        install(&mut c, held(k, 1, 1, 4, ChainState::Stopped)),
        Installed::Held { .. }
    ));
    match c.lookup(&k) {
        Lookup::Hit(h) => {
            assert_eq!(h.held().update().chain_state, ChainState::Stopped);
            assert_eq!(h.held().update().order_key, 4);
        }
        Lookup::Miss(r) => panic!("missed: {r:?}"),
    }
}

/// Nothing loaded is a miss (the caller draws today's way); a chain not
/// configured is a miss and is never installed.
#[test]
fn no_weights_loaded_draws_todays_way() {
    let k = key(1);
    let mut c = cache(&[k]);
    assert_eq!(c.lookup(&k), Lookup::Miss(MissReason::NoPlan));
    let other = key(2);
    assert_eq!(c.lookup(&other), Lookup::Miss(MissReason::NotConfigured));
    match install(&mut c, held(other, 1, 1, 1, ChainState::Active)) {
        Installed::Refused {
            reason,
            reservation,
            ..
        } => {
            assert_eq!(reason, Refused::NotConfigured);
            c.release(reservation);
        }
        Installed::Held { .. } => panic!("an unconfigured chain was held"),
    }
}

/// No lookup misses for elapsed time: the cache has no clock, and a plan
/// held is a hit however long ago it was installed. The source holds no
/// clock or timer of any kind.
#[test]
fn no_lookup_misses_for_elapsed_time() {
    let k = key(4);
    let mut c = cache(&[k]);
    assert!(matches!(
        install(&mut c, held(k, 1, 1, 1, ChainState::Active)),
        Installed::Held { .. }
    ));
    std::thread::sleep(std::time::Duration::from_millis(50));
    for _ in 0..1000 {
        assert!(matches!(c.lookup(&k), Lookup::Hit(_)));
    }
    let source = include_str!("../src/cache.rs");
    for name in [
        "Instant",
        "SystemTime",
        "Duration",
        "head_lag",
        "note_seen",
        "Monotonic",
        "Freshness",
    ] {
        assert!(!source.contains(name), "src/cache.rs names {name}");
    }
}

/// A replaced plan still in a caller's hands keeps its charge on the
/// retired list until the caller lets go; then it is reclaimed and its
/// charge credited back, down to the fixed charges.
#[test]
fn a_replaced_plan_is_charged_until_its_last_reader_lets_go() {
    let k = key(5);
    let mut c = cache(&[k]);
    let fixed = CACHE_FIXED + SLOT_OVERHEAD;
    assert_eq!(c.budget().used(), fixed);
    let first = held(k, 1, 1, 1, ChainState::Active);
    let charge = first.held().charge();
    assert!(charge > ENTRY_OVERHEAD);
    assert!(matches!(install(&mut c, first), Installed::Held { .. }));
    let reader = match c.lookup(&k) {
        Lookup::Hit(h) => h,
        Lookup::Miss(r) => panic!("{r:?}"),
    };
    assert!(matches!(
        install(&mut c, held(k, 2, 1, 2, ChainState::Active)),
        Installed::Held { replaced: true }
    ));
    assert_eq!(c.retired_len(), 1);
    assert!(
        c.reclaim_one().is_none(),
        "reclaimed while a reader held it"
    );
    drop(reader);
    let r = c.reclaim_one().unwrap();
    assert_eq!(r.bytes(), charge);
    c.credit(r.destroy());
    assert_eq!(c.retired_len(), 0);
    assert!(c.evict_oldest());
    let r = c.reclaim_one().unwrap();
    c.credit(r.destroy());
    assert_eq!(c.budget().used(), fixed);
    assert_eq!(c.lookup(&k), Lookup::Miss(MissReason::NoPlan));
}

/// A plan over one chain's share, or a reservation short of its charge,
/// is refused; a budget too small for the fixed charges makes no cache.
#[test]
fn the_budget_and_the_share_bound_what_is_held() {
    let k = key(6);
    assert!(PlanCache::<Handle>::new(CACHE_FIXED, [k]).is_none());
    let h = held(k, 1, 1, 1, ChainState::Active);
    let budget = (h.held().charge() - 1) * 4;
    assert!(budget > CACHE_FIXED + SLOT_OVERHEAD);
    let mut small = PlanCache::<Handle>::new(budget, [k]).unwrap();
    assert!(h.held().charge() > small.max_share());
    let r = small.try_reserve(small.budget().available()).unwrap();
    match small.install(h.clone(), r) {
        Installed::Refused {
            reason,
            reservation,
            ..
        } => {
            assert_eq!(reason, Refused::OverShare);
            small.release(reservation);
        }
        Installed::Held { .. } => panic!("over its share"),
    }
    let mut c = cache(&[k]);
    let r = c.try_reserve(10).unwrap();
    match c.install(h, r) {
        Installed::Refused {
            reason,
            reservation,
            ..
        } => {
            assert_eq!(reason, Refused::ReservationShort);
            c.release(reservation);
        }
        Installed::Held { .. } => panic!("short reservation"),
    }
}

/// The backoff after a failed read: 30 s, doubling, capped, jitter at most
/// a quarter off.
#[test]
fn the_backoff_after_a_failed_read_is_named_and_bounded() {
    assert_eq!(retry_delay_ns(1, 0), RETRY_BASE_NS);
    assert_eq!(retry_delay_ns(2, 0), 2 * RETRY_BASE_NS);
    assert_eq!(retry_delay_ns(40, 0), RETRY_CAP_NS);
    assert_eq!(retry_delay_ns(1, 1000), RETRY_BASE_NS - RETRY_BASE_NS / 4);
}

/// The chain key is the SHA-256 of the chain's identity written as
/// canonical JSON (keys in byte order, no whitespace): the routing job
/// names its chains this way, and the loader names the same chains.
#[test]
fn the_chain_key_is_the_sha256_of_the_canonical_identity() {
    let digest = [0xab; 32];
    let identity = chain_identity(42, "prod", &digest);
    assert_eq!(
        identity,
        format!(
            "{{\"kind\":\"routing_weights\",\"math_env\":\"prod\",\"rule_sha256\":\"{}\",\"schema\":\"polis-math.routing-chain/1\",\"zid\":42}}",
            "ab".repeat(32)
        )
    );
    let k = routing_chain_key(42, "prod", &digest);
    assert_eq!(
        k.as_bytes(),
        &<[u8; 32]>::from(Sha256::digest(identity.as_bytes()))
    );
    assert_eq!(ChainKey::parse_hex(&k.to_hex()), Some(k));
    assert_eq!(hex(&[0, 255]), "00ff");
    assert_ne!(routing_chain_key(43, "prod", &digest), k);
    assert_ne!(routing_chain_key(42, "prod2", &digest), k);
    assert_eq!(
        chain_identity(1, "a\"b", &digest).matches("a\\\"b").count(),
        1
    );
    for bad in ["", "AB", &"g".repeat(64), &"A".repeat(64)] {
        assert_eq!(ChainKey::parse_hex(bad), None, "{bad}");
    }
}

/// The notification: its payload reads back, carries no participant,
/// comment or weight, and anything else is not a notice.
#[test]
fn the_notice_round_trips_and_refuses_anything_else() {
    let n = Notice {
        env: "prod".into(),
        zid: 12,
        chain_key: key(12).chain_key,
    };
    let p = n.payload();
    assert!(p.len() < 200, "{p}");
    assert!(p.contains(NOTIFY_SCHEMA));
    assert_eq!(Notice::parse(&p), Some(n.clone()));
    let wrong_schema = p.replace(NOTIFY_SCHEMA, "polis-routing-weights/2");
    let extra = p.replacen('{', "{\"pid\":1,", 1);
    for bad in [
        "",
        "{}",
        "not json",
        wrong_schema.as_str(),
        extra.as_str(),
        &"x".repeat(600),
    ] {
        assert_eq!(Notice::parse(bad), None, "{bad}");
    }
}
