//! Representativeness and consensus on the parity harness: polis-pca-kmeans'
//! whole chain (its own groups, nothing of Python's going in) over every
//! short case, against the Python engine's recording of each
//! (`tests/fixtures/repness/`), judged by the rule table of the math's
//! parity map for these outputs: every value exact, every float equal in
//! its bits (no floating-point sum in this step; given the same groups a
//! difference is a defect, not noise), except the order of each consensus
//! list, judged tie-aware by each entry's rank (`p-success * p-test`, the
//! product the selection sorts by): entries of exactly equal rank in another
//! order are a named tie, never a difference; any other reordering is one.
//! See `three_outputs/mod.rs` for the cases and the chain.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod three_outputs;

use std::collections::BTreeSet;

use polis_math_parity::compare::{DiffKind, compare_updates, float};
use polis_math_parity::rule::{Rule, RuleTable};
use polis_pca_kmeans::Tid;
use serde_json::Value;
use three_outputs::{
    Named, engine_moderated_out, every_case_by_the_rule_table, fixture, load, polled_moderated_out,
    recording, repness_value, run_chain,
};

fn rules() -> RuleTable {
    let ranked = Rule::TieAwareOrder {
        key: "/rank".to_owned(),
    };
    RuleTable::new("repness", Rule::Exact)
        .unwrap()
        .with("/consensus/agree", ranked.clone())
        .unwrap()
        .with("/consensus/disagree", ranked)
        .unwrap()
}

/// The differences named on the generated hard shapes, each brought back,
/// none loosened.
const NAMED: &[Named] = &[Named {
    case: "generated-zero-votes",
    why: "no vote: the engine computes no representativeness and its document \
          has no repness and no repness_full (its consensus is the two empty \
          lists, as Rust's); the function gives an empty repness ({}) and a \
          repness_full of no comments and no groups; whoever writes the \
          document leaves both out at zero votes, as the engine's complete \
          empty structure does",
    at: &[(0, "/repness"), (0, "/repness_full")],
}];

#[test]
fn every_short_case_agrees_with_python_by_the_rule_table() {
    every_case_by_the_rule_table("repness", &rules(), repness_value, NAMED);
}

/// The engine keeps a comment moderated out after it is moderated back in,
/// when it was the last one out: its moderation poll lists no comment, and
/// `update_moderation` keeps the set it had. The generated case moderates
/// comment 0 in, out, then in again; the engine's set at the third update is
/// still comment 0, where the poll lists none. The chain reproduces the
/// engine; the recording's `mod_out` is the engine's own.
#[test]
fn a_comment_moderated_back_in_stays_out_as_the_engine_holds_it() {
    let case = load(fixture("generated-moderated-out-and-back-in")).case;
    let polled: Vec<BTreeSet<Tid>> = (0..case.schedule.len())
        .map(|u| polled_moderated_out(&case, u))
        .collect();
    let held = engine_moderated_out(&case);
    let zero: BTreeSet<Tid> = [Tid(0)].into_iter().collect();
    assert_eq!(polled, vec![BTreeSet::new(), zero.clone(), BTreeSet::new()]);
    assert_eq!(held, vec![BTreeSet::new(), zero.clone(), zero]);
}

/// The rule table judges what it says: on public vw's second update, whose
/// agree consensus has two entries of exactly equal rank, those two swapped
/// in the recording are a tie and no difference; two entries of different
/// rank swapped are a difference; one float of a group's list one bit off is
/// a difference.
#[test]
fn the_consensus_order_is_judged_tie_aware_and_every_float_by_its_bits() {
    let f = fixture("public-vw");
    let case = load(f);
    let rec = recording(f.repness, "repness", &case);
    let rust: Vec<Value> = run_chain(&case.case).iter().map(repness_value).collect();
    let table = rules();
    assert!(compare_updates(&table, &rust, &rec.updates).agrees());

    let agree = rec.updates[1]["consensus"]["agree"].as_array().unwrap();
    let rank = |i: usize| agree[i]["rank"].as_f64().unwrap().to_bits();
    let tied = (1..agree.len())
        .find(|&i| rank(i) == rank(i - 1))
        .expect("vw's second update has an exact tie in its agree consensus");
    let untied = (1..agree.len())
        .find(|&i| rank(i) != rank(i - 1))
        .expect("and two entries of different rank");

    let swapped = |i: usize| {
        let mut python = rec.updates.clone();
        python[1]["consensus"]["agree"]
            .as_array_mut()
            .unwrap()
            .swap(i - 1, i);
        compare_updates(&table, &rust, &python)
    };
    let tie = swapped(tied);
    assert!(tie.agrees(), "{:?}", tie.differences);
    assert_eq!(tie.ties.len(), 1);
    assert_eq!(tie.ties[0].path, "/consensus/agree");

    let reordered = swapped(untied);
    assert!(!reordered.agrees());
    assert!(
        reordered
            .differences
            .iter()
            .all(|d| d.path == "/consensus/agree" && matches!(d.kind, DiffKind::RunDiffers { .. })),
        "{:?}",
        reordered.differences
    );

    let mut python = rec.updates.clone();
    let x = python[1]["repness"]["0"][0]["p-test"].as_f64().unwrap();
    python[1]["repness"]["0"][0]["p-test"] = float(f64::from_bits(x.to_bits() + 1));
    let off = compare_updates(&table, &rust, &python);
    assert_eq!(off.differences.len(), 1, "{:?}", off.differences);
    assert_eq!(off.differences[0].kind, DiffKind::Value);
}
