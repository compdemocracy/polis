//! Committed stored plans, read and drawn from: every draw is the one the
//! built plan made, receipts included. The file is written by the plan
//! crate's `tests/stored_draws.rs`, which says how.
#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use polis_routing_draw::{Fallback, ParamSet, StoredPlan, StoredRule};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const FIXTURE: &str = include_str!("fixtures/stored-draws-1.json");

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn plan(v: &Value, name: &str) -> StoredPlan {
    let plans = v["plans"].as_array().unwrap();
    let p = plans.iter().find(|p| p["name"] == json!(name)).unwrap();
    StoredPlan::read(&unhex(p["stored"].as_str().unwrap())).unwrap()
}

#[test]
fn a_stored_plan_draws_as_the_built_plan_drew() {
    let v: Value = serde_json::from_str(FIXTURE).unwrap();
    let units: Vec<f64> = v["unit_bits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| f64::from_bits(u64::from_str_radix(u.as_str().unwrap(), 16).unwrap()))
        .collect();
    let (mut rules, mut drew) = ([false; 3], 0);
    for p in v["plans"].as_array().unwrap() {
        let plan = StoredPlan::read(&unhex(p["stored"].as_str().unwrap())).unwrap();
        rules[match plan.rule() {
            StoredRule::StoredWeights1 => 0,
            StoredRule::Uniform1 => 1,
            StoredRule::SymmetricGicFloor2(_) => 2,
        }] = true;
        for case in p["cases"].as_array().unwrap() {
            let candidates: Vec<i32> = serde_json::from_value(case["candidates"].clone()).unwrap();
            let mut receipts = Sha256::new();
            let mut draws = vec![];
            for u in &units {
                match plan.draw(&candidates, *u) {
                    Ok(d) => {
                        assert!(candidates.contains(&d.tid()));
                        receipts.update(d.drawn().to_plain().as_bytes());
                        draws.push(json!(d.tid()));
                        drew += 1;
                    }
                    Err(f) => {
                        receipts.update(f.name().as_bytes());
                        draws.push(json!(f.name()));
                    }
                }
                receipts.update(b"\n");
            }
            assert_eq!(case["draws"], json!(draws), "{}", p["name"]);
            assert_eq!(case["receipts_sha256"], json!(hex(&receipts.finalize())));
        }
    }
    assert_eq!(rules, [true; 3]);
    assert!(drew > 1_000, "{drew}");
}

/// Where a comment with no stored score is decided, rule by rule.
#[test]
fn a_comment_with_no_stored_score_follows_the_plans_rule() {
    let v: Value = serde_json::from_str(FIXTURE).unwrap();
    let newer = [1_000_000, 1_000_001];
    // `stored-weights/1`: each counts as 1, as in today's draw.
    let stored = plan(&v, "stored-weights");
    assert_eq!(stored.rule().param_set(), ParamSet::StoredWeights1);
    for (unit, tid) in [(0.25, 1_000_000), (0.75, 1_000_001)] {
        let d = stored.draw(&newer, unit).unwrap();
        assert_eq!((d.tid(), d.drawn().probability()), (tid, 0.5));
        assert_eq!(d.drawn().flags().absent_mapped_to_one(), 2);
    }
    // The floor: one the plan lists as unscored counts as 1; one it does not
    // know refuses the draw.
    let floor = plan(&v, "floor-fixed-meta");
    assert_eq!(floor.draw(&newer, 0.25), Err(Fallback::NeedsBaseline));
}

/// The floor's unscored comments are drawn at 1 from the stored form: a plan
/// of one scored comment at weight 3 and one unscored, with no floor share.
#[test]
fn a_floor_comment_listed_as_unscored_counts_as_one() {
    let v: Value = serde_json::from_str(FIXTURE).unwrap();
    let floor = plan(&v, "floor-fixed-meta");
    let f = floor.floor().unwrap();
    let share = f.floor_share();
    let unscored = unscored_floor(&v);
    let g = unscored.floor().unwrap();
    let (scored, weight) = g.scored()[0];
    let extra = g.unscored()[0];
    let pair = [scored.get() as i32, extra.get() as i32];
    let d = unscored.draw(&pair, 0.999).unwrap();
    assert_eq!(d.tid(), pair[1]);
    assert_eq!(d.drawn().flags().absent_mapped_to_one(), 1);
    let want = share / 2.0 + (1.0 - share) / (weight + 1.0);
    assert!((d.drawn().probability() - want).abs() < 1e-12);
}

/// The committed floor with its last scored comment moved to the unscored
/// list, edited in the stored bytes: ids are four bytes, weights eight, and
/// the scored list is followed by the unscored one's count.
fn unscored_floor(v: &Value) -> StoredPlan {
    let plans = v["plans"].as_array().unwrap();
    let p = plans
        .iter()
        .find(|p| p["name"] == json!("floor-fixed-meta"))
        .unwrap();
    let bytes = unhex(p["stored"].as_str().unwrap());
    let read = StoredPlan::read(&bytes).unwrap();
    let f = read.floor().unwrap();
    let (last, weight) = *f.scored().last().unwrap();
    let mut entry = last.get().to_be_bytes().to_vec();
    entry.extend_from_slice(&weight.to_bits().to_be_bytes());
    let at = bytes.windows(12).rposition(|w| w == entry).unwrap();
    let n = f.scored().len();
    let count_at = at - 12 * (n - 1) - 4;
    let count = |n: usize| u32::try_from(n).unwrap().to_be_bytes();
    assert_eq!(bytes[count_at..count_at + 4], count(n));
    assert_eq!(bytes[at + 12..at + 16], count(0), "none is unscored yet");
    let mut out = bytes[..count_at].to_vec();
    out.extend_from_slice(&count(n - 1));
    out.extend_from_slice(&bytes[count_at + 4..at]);
    out.extend_from_slice(&count(1));
    out.extend_from_slice(&last.get().to_be_bytes());
    out.extend_from_slice(&bytes[at + 16..]);
    StoredPlan::read(&out).unwrap()
}
