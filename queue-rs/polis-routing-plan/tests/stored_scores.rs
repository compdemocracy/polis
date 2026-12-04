//! The committed bytes a job stores for the math engine's own weights:
//! `polis-routing-draw/tests/fixtures/stored-scores-1.json`.
//!
//! Each conversation is the math engine's `comment-priorities`, as its result
//! holds them, and the stored plan `stored-weights/1` makes of them. A program
//! that only loads and draws has no dependency that can build a plan, so its
//! tests read both from here and check that a draw over the stored bytes is
//! the draw over the priorities themselves. Nothing here is worked out from a
//! floating-point function, so the file is compared whole. To write it again:
//!
//! ```text
//! cargo test --locked -p polis-routing-plan --test stored_scores -- --ignored write_stored_scores
//! ```
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    // The committed file is read, and written by name only.
    clippy::disallowed_methods
)]

mod support;

use polis_routing_plan::Plan;
use serde_json::{Value, json};
use support::*;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../polis-routing-draw/tests/fixtures/stored-scores-1.json"
);

/// Fourteen comments, 0 to 13, with stored weights for five of them: the
/// conversation the vote shadow's database tests build.
fn small() -> Convo {
    let mut c = conversation(11, 14, 0, 0, 0, Priorities::Absent);
    c.tids = (0..14).collect();
    c.value["tids"] = json!(c.tids);
    c.value["comment-priorities"] = json!({"0": 2, "1": 0.5, "2": 3, "4": 1.5, "9": 4});
    c
}

fn fixture() -> String {
    let conversations: Vec<String> = [
        ("small", small()),
        ("mixed", conversation(21, 400, 3, 4, 2, Priorities::Mixed)),
        (
            "absorbing",
            conversation(22, 30, 2, 0, 0, Priorities::Absorbing),
        ),
        ("no-map", conversation(23, 40, 4, 5, 3, Priorities::Absent)),
    ]
    .iter()
    .map(|(name, c)| {
        let plan = Plan::build(&frames(&c.value, &stored()), &stored()).unwrap();
        let hex: String = plan
            .to_stored()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        json!({
            "name": name,
            "tids": c.tids,
            "priorities": c.value.get("comment-priorities").map_or(Value::Null, Value::clone),
            "stored": hex,
        })
        .to_string()
    })
    .collect();
    format!(
        "{{\"schema\":\"stored-scores/1\",\"conversations\":[\n{}\n]}}\n",
        conversations.join(",\n")
    )
}

#[test]
#[ignore = "writes the fixture; run it by name"]
fn write_stored_scores() {
    std::fs::write(FIXTURE, fixture()).unwrap();
}

#[test]
fn the_committed_bytes_are_what_a_job_stores_for_the_priorities() {
    assert_eq!(std::fs::read_to_string(FIXTURE).unwrap(), fixture());
}
