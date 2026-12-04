//! The committed stored plans and the draws they must make:
//! `polis-routing-draw/tests/fixtures/stored-draws-1.json`.
//!
//! A program that only loads and draws (the web side) has no dependency that
//! can build a plan, so its tests draw from these committed bytes. They are
//! made here, from built plans: constructed conversations, every rule the
//! stored form carries, many candidate lists and units. Each draw is the
//! built plan's own. To write the file again (a new case, a new stored
//! layout):
//!
//! ```text
//! cargo test --locked -p polis-routing-plan --test stored_draws -- --ignored write_stored_draws
//! ```
//!
//! The floor's weights come from the platform's `ln`, `exp` and `powf`,
//! which may differ in the last place between platforms, so the committed
//! weights are compared within 1e-12 of each; every id, list and drawn comment
//! is compared exactly.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    // The committed file is read, and written by name only.
    clippy::disallowed_methods
)]

mod support;

use polis_routing_draw::stored::StoredBody;
use polis_routing_equation::{MetaPolicy, StoredWeight};
use polis_routing_plan::{Plan, RuleConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::*;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../polis-routing-draw/tests/fixtures/stored-draws-1.json"
);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// Every rule the stored form carries: stored weights with a map, with one
/// whose ones are absorbed, and with none; uniform; the floor under both
/// meta policies.
fn plans() -> Vec<(&'static str, Convo, Plan)> {
    let mixed = || conversation(3, 50, 3, 4, 2, Priorities::Mixed);
    let cases: Vec<(&'static str, Convo, RuleConfig)> = vec![
        ("stored-weights", mixed(), stored()),
        (
            "stored-weights-absorbing",
            conversation(4, 30, 2, 0, 0, Priorities::Absorbing),
            stored(),
        ),
        (
            "stored-weights-no-map",
            conversation(5, 40, 4, 5, 3, Priorities::Absent),
            stored(),
        ),
        ("uniform", mixed(), uniform()),
        (
            "floor-exclude-meta",
            mixed(),
            floor(MetaPolicy::Exclude, 0.1),
        ),
        (
            "floor-fixed-meta",
            mixed(),
            RuleConfig::SymmetricGicFloor2(floor_params(MetaPolicy::Fixed, 0.25)),
        ),
    ];
    cases
        .into_iter()
        .map(|(name, c, config)| {
            let plan = Plan::build(&frames(&c.value, &config), &config).unwrap();
            (name, c, plan)
        })
        .collect()
}

/// The candidate lists: what a query may return (whole, reordered, in part, a
/// single one, with a comment newer than the plan) and what it never should.
fn candidate_lists(c: &Convo) -> Vec<Vec<i32>> {
    let all = c.tids.clone();
    let mut reversed = all.clone();
    reversed.reverse();
    let mut rotated = all.clone();
    rotated.rotate_left(7);
    let mut newer = all.clone();
    newer.push(1_000_000);
    vec![
        all.clone(),
        reversed,
        rotated,
        all.iter().copied().skip(1).step_by(3).collect(),
        all.iter().copied().skip(2).step_by(5).collect(),
        vec![all[1]],
        newer,
        vec![1_000_000, 1_000_001],
        c.meta.iter().copied().take(3).collect(),
        vec![],
        vec![all[1], all[1]],
        vec![all[1], -1],
    ]
}

fn units() -> Vec<f64> {
    let mut rng = XorShift(23);
    let mut units = vec![0.0, LARGEST_BELOW_ONE, 1.0];
    units.extend((0..29).map(|_| rng.unit()));
    units
}

/// One list's draws, in the units' order: the comment or the refusal's name,
/// and the SHA-256 of every receipt's canonical text (a refusal's name in its
/// place), each ended by a newline.
fn drawn(plan: &Plan, candidates: &[i32], units: &[f64]) -> (Vec<Value>, String) {
    let mut receipts = Sha256::new();
    let out = units
        .iter()
        .map(|u| match plan.draw(candidates, *u) {
            Ok(d) => {
                receipts.update(d.drawn().to_plain().as_bytes());
                receipts.update(b"\n");
                json!(d.tid())
            }
            Err(f) => {
                receipts.update(f.name().as_bytes());
                receipts.update(b"\n");
                json!(f.name())
            }
        })
        .collect();
    (out, hex(&receipts.finalize()))
}

fn fixture() -> String {
    let units = units();
    let bits: Vec<String> = units
        .iter()
        .map(|u| format!("{:016x}", u.to_bits()))
        .collect();
    let plans: Vec<String> = plans()
        .iter()
        .map(|(name, c, plan)| {
            let cases: Vec<String> = candidate_lists(c)
                .iter()
                .map(|candidates| {
                    let (draws, receipts) = drawn(plan, candidates, &units);
                    json!({"candidates": candidates, "draws": draws, "receipts_sha256": receipts})
                        .to_string()
                })
                .collect();
            format!(
                "{{\"name\":{},\"stored\":{},\"cases\":[\n{}\n]}}",
                json!(name),
                json!(hex(&plan.to_stored())),
                cases.join(",\n")
            )
        })
        .collect();
    format!(
        "{{\"schema\":\"stored-draws/1\",\"unit_bits\":{},\"plans\":[\n{}\n]}}\n",
        json!(bits),
        plans.join(",\n")
    )
}

#[test]
#[ignore = "writes the fixture; run it by name"]
fn write_stored_draws() {
    std::fs::write(FIXTURE, fixture()).unwrap();
}

fn close(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a - b).abs() <= 1e-12 * a.abs().max(b.abs())
}

/// The committed bytes hold the plan this build makes, and every committed
/// draw is the one the built plan makes: the same comment or the same
/// refusal. Where this platform's weights are the committed ones bit for bit,
/// the whole file is what the writer writes.
#[test]
fn the_committed_draws_are_the_built_plans() {
    let text = std::fs::read_to_string(FIXTURE).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    let committed = v["plans"].as_array().unwrap();
    let plans = plans();
    let units = units();
    assert_eq!(committed.len(), plans.len());
    let mut same_bytes = true;
    for (want, (name, c, plan)) in committed.iter().zip(&plans) {
        assert_eq!(want["name"], json!(name));
        let bytes = unhex(want["stored"].as_str().unwrap());
        let ours = plan.to_stored();
        assert_eq!(bytes.len(), ours.len(), "{name}");
        let held = polis_routing_draw::StoredPlan::read(&bytes).unwrap();
        let here = polis_routing_draw::StoredPlan::read(&ours).unwrap();
        assert_eq!(held.rule(), here.rule());
        assert_eq!(held.source(), here.source());
        match (held.body(), here.body()) {
            (StoredBody::Uniform, StoredBody::Uniform) => {}
            (
                StoredBody::StoredWeights { map: a, .. },
                StoredBody::StoredWeights { map: b, .. },
            ) => {
                let entries = |m: &Option<polis_routing_draw::StoredWeights>| {
                    m.as_ref()
                        .map(|m| m.entries().collect::<Vec<(_, StoredWeight)>>())
                };
                assert_eq!(entries(a), entries(b), "{name}");
            }
            (StoredBody::Floor(a), StoredBody::Floor(b)) => {
                assert_eq!(a.unscored(), b.unscored());
                assert_eq!(a.excluded(), b.excluded());
                assert_eq!(a.meta(), b.meta());
                assert_eq!(a.scored().len(), b.scored().len());
                for (x, y) in a.scored().iter().zip(b.scored()) {
                    assert_eq!(x.0, y.0);
                    assert!(close(x.1, y.1), "{name}: {x:?} {y:?}");
                }
            }
            _ => panic!("{name}: another kind of plan"),
        }
        let lists = candidate_lists(c);
        let cases = want["cases"].as_array().unwrap();
        assert_eq!(cases.len(), lists.len());
        for (case, candidates) in cases.iter().zip(&lists) {
            assert_eq!(case["candidates"], json!(candidates));
            let (draws, _) = drawn(plan, candidates, &units);
            assert_eq!(case["draws"], json!(draws), "{name}");
        }
        same_bytes &= bytes == ours;
    }
    if same_bytes {
        assert_eq!(text, fixture());
    }
}
