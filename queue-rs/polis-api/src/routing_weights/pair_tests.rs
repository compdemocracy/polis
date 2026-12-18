#![allow(clippy::unwrap_used)]
use super::*;
use crate::routing_weights::{
    cache::HeldMeta, cache_tests::stored_weights_bytes, draw::paired_tid, load::decode_plan,
};
use polis_routing_draw::cache::{CachedPlan, StatedUpdate};
use polis_routing_draw::{DivisiveGicSettings, Fallback, PAIR_FORMAT};
use sha2::{Digest, Sha256};
use std::time::Instant;

pub(in crate::routing_weights) const SOURCE: [u8; 32] = [0xab; 32];

pub(in crate::routing_weights) fn params() -> DivisiveGicParams {
    DivisiveGicParams::new(DivisiveGicSettings {
        h: 2,
        ..DivisiveGicParams::default().settings()
    })
    .unwrap()
}

pub(in crate::routing_weights) fn chain() -> Chain {
    Chain {
        zid: 1,
        math_env: "test".into(),
        rule_digest: rule_text_digest(&params().to_plain()),
    }
}

// At unit 0.5 among ids 0..4, the early column chooses 2 and the later one 3.
pub(in crate::routing_weights) fn bytes(n: u32) -> Vec<u8> {
    let plain = params().to_plain();
    let mut b = vec![u8::try_from(PAIR_FORMAT.len()).unwrap()];
    b.extend(PAIR_FORMAT.as_bytes());
    b.extend(u32::try_from(plain.len()).unwrap().to_be_bytes());
    b.extend(plain.as_bytes());
    b.extend(rule_text_digest(&plain));
    b.push(3);
    b.extend(64u32.to_be_bytes());
    b.extend(hex(&SOURCE).as_bytes());
    b.extend(n.to_be_bytes());
    for id in 0..n {
        b.extend(id.to_be_bytes());
        b.extend(if id == 2 { 10f64 } else { 1f64 }.to_be_bytes());
        b.extend(if id == 3 { 10f64 } else { 1f64 }.to_be_bytes());
    }
    b
}

fn update(output: &[u8]) -> StatedUpdate {
    StatedUpdate {
        job_id: [1; 16],
        root_job_id: [2; 16],
        order_key: 7,
        math_tick: Some(7),
        output_sha256: Sha256::digest(output).into(),
        skipped_updates: Some(0),
        chain_state: ChainState::Active,
    }
}

pub(crate) fn scores(corrupt: bool) -> Arc<StoredScores> {
    let chain = chain();
    let mut output = bytes(4);
    let stated = update(&output);
    if corrupt {
        *output.last_mut().unwrap() ^= 1;
    }
    let cache = Arc::new(RoutingWeightsCache::new(64 * 1024 * 1024, [chain.key()]).unwrap());
    if let Some(held) = decode_plan(&chain, stated, &output, Some(SOURCE), Some(&params())) {
        let held = PlanRef::new(held);
        let room = cache.reserve(held.charge()).unwrap().unwrap();
        assert_eq!(cache.install(held, room).unwrap(), Ok(false));
    }
    cache.set_verified_deadline(Instant::now() + Duration::from_secs(60));
    Arc::new(StoredScores {
        rule_digest: chain.rule_digest,
        started: OnceLock::from(Started {
            cache,
            chains: BTreeMap::from([(chain.zid, chain)]),
            stats: Arc::default(),
            stop: Arc::default(),
        }),
    })
}

pub(crate) fn stale(scores: &StoredScores) {
    scores.started.get().unwrap().cache.set_stale(true);
}

pub(crate) fn single() -> Arc<StoredScores> {
    StoredScores::holding(
        1,
        Some((&stored_weights_bytes("test", 3), 7, ChainState::Active)),
    )
}

#[test]
fn only_live_replies_accept_a_fully_specified_pair() {
    let plain = params().to_plain();
    for key in [
        "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE",
        "POLIS_API_NEXT_COMMENT_STORED_WEIGHTS_RULE",
    ] {
        assert_eq!(
            configured_rule(key, Some(&plain)),
            Some((plain.clone(), Some(params())))
        );
        for invalid in ["divisive-gic/1", "{}", &format!(" {plain}")] {
            assert!(configured_rule(key, Some(invalid)).is_none());
        }
        assert_eq!(
            configured_rule(key, None),
            Some((rule_text(None).unwrap(), None))
        );
    }
    assert!(configured_rule(ENV_COMPARE_RULE, Some(&plain)).is_none());
}

#[test]
fn stage_counts_visible_votes_and_the_draw_uses_only_the_given_ids() {
    let held = scores(false).lookup_plan(1).unwrap();
    let CachedPlan::Pair(plan) = held.plan() else {
        panic!()
    };
    let pick = |counts| paired_tid(plan, &[0, 1, 2, 3], 0.5, counts);
    assert_eq!(pick(Some((5, 5))), Ok(2));
    assert_eq!(pick(Some((4, 5))), Ok(2));
    assert_eq!(pick(Some((3, 5))), Ok(3));
    assert_eq!(pick(Some((0, i64::MAX))), Ok(3));
    for bad in [
        None,
        Some((5, 4)),
        Some((-2, 5)),
        Some((0, -2)),
        Some((i64::MIN, i64::MAX)),
    ] {
        assert_eq!(pick(bad), Err(Fallback::MissingStage));
    }
    assert_eq!(paired_tid(plan, &[3, 0], 0.5, Some((4, 5))), Ok(0));
    assert_eq!(paired_tid(plan, &[42], 0.5, Some((1, 5))), Ok(42));
    assert!(paired_tid(plan, &[2, 3], f64::NAN, Some((2, 5))).is_err());
}

#[test]
fn loader_requires_the_stated_digest_capture_and_rule() {
    let output = bytes(4);
    let decode = |source, params: Option<&DivisiveGicParams>, bytes: &[u8]| {
        decode_plan(&chain(), update(bytes), bytes, source, params)
    };
    let rule = params();
    let held = decode(Some(SOURCE), Some(&rule), &output).unwrap();
    assert_eq!(HeldMeta::of(&held).source, Some(SOURCE));
    assert!(decode(None, Some(&rule), &output).is_none());
    assert!(decode(Some([0; 32]), Some(&rule), &output).is_none());
    assert!(decode(Some(SOURCE), Some(&DivisiveGicParams::default()), &output).is_none());
    assert!(decode(Some(SOURCE), None, &output).is_none());
    assert!(decode(Some(SOURCE), Some(&rule), &output[1..]).is_none());
    assert!(scores(true).lookup_plan(1).is_err());
}

#[test]
fn original_loader_and_draw_keep_the_same_id_and_random_number() {
    let chain = Chain {
        rule_digest: tests::digest(),
        ..chain()
    };
    let output = stored_weights_bytes("test", 3);
    let held = decode_plan(&chain, update(&output), &output, None, None).unwrap();
    let original = single().lookup_plan(1).unwrap();
    let ids = [0, 1, 2, 3];
    let expected = original.plan().draw(&ids, 0.5).unwrap();
    let CachedPlan::Single(plan) = held.plan() else {
        panic!()
    };
    let selected = plan.draw(&ids, 0.5).unwrap();
    assert_eq!(selected, expected);
    assert_eq!(selected.tid(), 2);
    assert_eq!(selected.drawn().random_n().to_bits(), 2f64.to_bits());
    let mut wrong = update(&output);
    wrong.output_sha256[0] ^= 1;
    assert!(decode_plan(&chain, wrong, &output, None, None).is_none());
}

#[test]
fn first_request_busy_and_stale_lookups_miss_immediately() {
    assert_eq!(
        StoredScores::waiting().lookup_plan(1).err(),
        Some("not_started")
    );
    let scores = scores(false);
    assert_eq!(
        scores.while_locked(|| scores.lookup_plan(1).err()),
        Some("lock_busy")
    );
    assert!(scores.lookup_plan(1).is_ok());
    stale(&scores);
    assert_eq!(scores.lookup_plan(1).err(), Some("stale_refresh"));
}
