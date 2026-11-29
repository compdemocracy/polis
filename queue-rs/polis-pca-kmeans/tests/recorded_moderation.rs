//! A recorded witness with moderation: the public vw export cut in time
//! order into five updates, with comments moderated out and back in between
//! them, given to the Python engine the way its service does (after the
//! votes, the moderation poll's moderated-out list goes to
//! `Conversation.update_moderation`):
//!
//! - update 1: nothing moderated out;
//! - update 2: comments 5 and 19 moderated out;
//! - update 3: comment 5 moderated back in (the poll returns [19]);
//! - update 4: comment 19, the last one, moderated back in (the poll
//!   returns []);
//! - update 5: nothing moderated out (the poll returns []).
//!
//! What the engine does at updates 4 and 5 is a KNOWN DEFECT, recorded here,
//! not the intended rule: `update_moderation` replaces its set only when the
//! poll's list is not empty, so when the last moderated-out comment comes
//! back it keeps {19}, and comment 19's column stays zeroed. The intended
//! rule is the poll's list: comment 19 is back in at update 4. The defect is
//! to be fixed in the engine and in the Rust job alike. The tests named
//! `known_defect_*` pin today's behaviour so the fix is seen when it lands.
//!
//! When the engine is fixed: make the recording again; the test on the true
//! set must then show no difference at any update (rename it and invert its
//! last assertion); the test given the engine's kept set is then the same
//! test and is removed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use polis_pca_kmeans::Tid;
use serde_json::Value;
use support::recorded::{arr, engine_moderated_out, export_votes, polled_moderated_out, run_chain};

/// The public vw export: agree = +1, decoded through the contracts' typed
/// choice with the export's declared agree value.
const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
const MODERATION: &str = include_str!("fixtures/recorded/vw-moderation.json");

fn doc() -> Value {
    serde_json::from_str(MODERATION).unwrap()
}

#[test]
fn known_defect_the_engine_keeps_the_last_moderated_out_comment_out() {
    let doc = doc();
    let ticks = arr(&doc["ticks"]);
    let polled: Vec<BTreeSet<Tid>> = ticks.iter().map(polled_moderated_out).collect();
    let held: Vec<BTreeSet<Tid>> = ticks.iter().map(engine_moderated_out).collect();
    let set = |t: &[i32]| t.iter().map(|&x| Tid(x)).collect::<BTreeSet<Tid>>();
    assert_eq!(
        polled,
        vec![set(&[]), set(&[5, 19]), set(&[19]), set(&[]), set(&[])]
    );
    // What the engine's function actually did with those lists: the
    // known defect (the last comment back in stays out).
    assert_eq!(
        held,
        vec![set(&[]), set(&[5, 19]), set(&[19]), set(&[19]), set(&[19])]
    );
}

#[test]
fn known_defect_chain_given_the_engines_kept_set_matches_python_at_every_update() {
    let doc = doc();
    let report = run_chain(
        "vw with moderation, the engine's set",
        &export_votes(VW_VOTES),
        &doc,
        engine_moderated_out,
    );
    report.print("vw with moderation, the engine's set");
    assert!(report.steps > 0, "no Lloyd steps were recorded");
    assert!(
        report.step_findings.is_empty(),
        "recorded assignments that are not a named tie (printed above)"
    );
    assert!(
        report.differ.is_empty(),
        "{} discrete values differ (printed above, the first first)",
        report.differ.len()
    );
    let over = report.over();
    assert!(over.is_empty(), "floats over the tolerance: {over:?}");
}

/// Given the conversation's true current set (the poll's list), the fold
/// shows comment 19's votes again at update 4, and the engine, holding {19},
/// does not: from update 4 on the two differ. Before update 4 they are the
/// same input and must agree exactly. The difference is the engine's known
/// defect; Rust given the true set is the intended rule. When the engine is
/// fixed this test must fail, and is then inverted (no difference anywhere).
#[test]
fn known_defect_chain_given_the_true_set_differs_from_python_from_update_four() {
    let doc = doc();
    let report = run_chain(
        "vw with moderation, the polled set",
        &export_votes(VW_VOTES),
        &doc,
        polled_moderated_out,
    );
    report.print("vw with moderation, the polled set");
    let first = report.differ.first().cloned().unwrap_or_default();
    let projections_over = report.over();
    println!(
        "first discrete difference: {}",
        first.lines().next().unwrap_or("none")
    );
    println!(
        "floats over the tolerance: {}; the first: {}",
        projections_over.len(),
        projections_over.first().map_or("none", String::as_str)
    );
    assert!(
        report
            .differ
            .iter()
            .chain(&projections_over)
            .all(|d| d.contains("update 4") || d.contains("update 5")),
        "a difference before update 4, where both sides hold the same set"
    );
    assert!(
        !projections_over.is_empty() || !report.differ.is_empty(),
        "no difference at all: the engine no longer keeps comment 19 moderated out; \
         the known defect is fixed (make the recording again and invert this test)"
    );
}
