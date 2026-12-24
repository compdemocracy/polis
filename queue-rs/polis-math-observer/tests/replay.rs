//! The public replay: both public conversations' four recordings driven
//! through the math job daemon's worker (edge's code, unchanged), the
//! observer sampling once after each update, through its library, on the
//! math login. Each line is held to the daemon's own line of the same update
//! by the join key (environment, job and tick), and the four verdict counts
//! of each recording are pinned to what this test measures.
//!
//! The design's table (the earlier build's replay, read from the same four
//! recordings): 589 attempts, 0 identical, 469 within bounds, 78 differs, 42
//! not compared; per recording VW straight 0/65/0/12, VW single 0/124/78/4,
//! Biodiversity straight 0/79/0/26, Biodiversity single 0/201/0/0. A count
//! here that differs from it is a finding, pinned as measured.
//!
//! Every not_compared must be exactly an update published while the database
//! held comments Python had not polled (the recording's own moderation
//! window), with the reason `moderation_changed`; every other update is
//! compared and flagged `cells_unverified`.
//!
//! Run with `POLIS_JOBS_TEST_DATABASE_URL` (see `tests/support`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use polis_math_observer::Observer;
use std::collections::BTreeMap;
use support::{BIODIVERSITY, Export, Recording, Replay, VW, observer_settings, says};

/// identical, within_bounds, differs, not_compared: as measured.
const PINNED: [(&str, [usize; 4]); 4] = [
    ("vw-straight", [0, 65, 0, 12]),
    ("vw-single", [0, 124, 78, 4]),
    ("biodiversity-straight", [0, 79, 0, 26]),
    ("biodiversity-single", [0, 201, 0, 0]),
];

fn replay(name: &'static str, export: &Export) {
    let recording = Recording::read(name, export);
    let mut r = Replay::new(&recording, export);
    let settings = observer_settings();
    let mut observer = Observer::default();
    let mut counts = [0usize; 4];
    let mut said: BTreeMap<String, usize> = BTreeMap::new();
    let mut unexpected = Vec::new();
    for n in 0..recording.len() {
        let update = r.update(n);
        let daemon = r.daemon_line();
        let line = r
            .sample(&mut observer, &settings)
            .unwrap_or_else(|| panic!("update {n}: no line"));
        // The join key: the same environment, job and tick as the daemon's
        // own line of the update.
        assert_eq!(line["env"], daemon["env"], "update {n}");
        assert_eq!(line["job_id"], daemon["job_id"], "update {n}: {line}");
        assert_eq!(line["math_tick"], update.update, "update {n}");
        assert_eq!(daemon["math_tick"], update.update, "update {n}");
        assert_eq!(line["column"], "jsonb", "update {n}");
        let verdict = line["verdict"].as_str().unwrap();
        let index = ["identical", "within_bounds", "differs", "not_compared"]
            .iter()
            .position(|v| *v == verdict)
            .unwrap();
        counts[index] += 1;
        *said.entry(says(&line)).or_default() += 1;
        let window = r.in_moderation_window(&update);
        if window != (verdict == "not_compared")
            || (window && line["reason"] != "moderation_changed")
        {
            unexpected.push(format!("update {n}: window {window}, {}", says(&line)));
        }
        assert_eq!(
            line["cells_unverified"],
            if verdict == "not_compared" {
                serde_json::Value::Null
            } else {
                serde_json::Value::Bool(true)
            },
            "update {n}"
        );
        if verdict == "not_compared" {
            // A refused pair carries its reason and nothing else.
            for key in ["facts", "max_abs_error"] {
                assert!(
                    line[key]
                        .as_object()
                        .unwrap()
                        .values()
                        .all(serde_json::Value::is_null),
                    "update {n}: {line}"
                );
            }
            assert!(line["failures"].is_null(), "update {n}: {line}");
        }
        if verdict == "differs" && !said.is_empty() && said[&says(&line)] == 1 {
            println!("{name} update {n}: {line}");
        }
    }
    let tally: Vec<String> = said.iter().map(|(k, v)| format!("{k}={v}")).collect();
    println!(
        "math_observer_replay {name}: identical {} within_bounds {} differs {} not_compared {}; {}; counters {}",
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        tally.join(", "),
        observer.counters.line()
    );
    assert!(unexpected.is_empty(), "{name}:\n{}", unexpected.join("\n"));
    assert_eq!(observer.counters.duplicate, 0);
    assert_eq!(observer.counters.missing, 0);
    assert_eq!(observer.counters.unjudged as usize, counts[3]);
    let pinned = PINNED.iter().find(|(n, _)| *n == name).unwrap().1;
    assert_eq!(
        counts, pinned,
        "{name}: identical, within_bounds, differs, not_compared"
    );
}

#[test]
fn vw_in_steps_of_100_rows() {
    replay("vw-straight", &VW);
}

#[test]
fn vw_one_row_at_a_time() {
    replay("vw-single", &VW);
}

#[test]
fn biodiversity_in_steps_of_500_rows() {
    replay("biodiversity-straight", &BIODIVERSITY);
}

#[test]
fn biodiversity_one_row_at_a_time() {
    replay("biodiversity-single", &BIODIVERSITY);
}
