//! A recorded witness where the k-smoother switches k: the public vw export
//! cut in time order into ten updates (floor cuts of its 4,683 votes), each
//! warm from the one before. The Python engine chooses k = 2 for five
//! updates, then k = 3 from update 6 (k = 3 had the best silhouette four
//! updates running). Neither of the earlier witnesses switches.
//!
//! The whole chain of this crate runs over the same updates and every
//! discrete value must equal the recording's; every recorded Lloyd step,
//! replayed on Python's own inputs, must give the recorded assignment in the
//! unfused arithmetic or be named a last-bit tie.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use serde_json::Value;
use support::recorded::{export_votes, run_chain};

/// The public vw export: agree = +1, decoded through the contracts' typed
/// choice with the export's declared agree value.
const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
const KSWITCH: &str = include_str!("fixtures/recorded/vw-kswitch.json");

#[test]
fn chain_matches_python_through_a_k_switch() {
    let doc: Value = serde_json::from_str(KSWITCH).unwrap();
    let report = run_chain("vw in ten updates", &export_votes(VW_VOTES), &doc, |_| {
        BTreeSet::new()
    });
    report.print("vw in ten updates");

    // The witness reaches what it is for: k changes.
    let chosen: Vec<Option<usize>> = doc["ticks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["smoother"]["smoothed_k"].as_u64().map(|k| k as usize))
        .collect();
    assert!(
        chosen.windows(2).any(|w| w[0] != w[1]),
        "the recording does not switch k: {chosen:?}"
    );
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
