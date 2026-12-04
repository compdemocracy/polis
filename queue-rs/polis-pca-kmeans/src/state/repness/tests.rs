#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;
use crate::repness::{Group, repness};
use crate::state::{PcaOutput, write_pca};
use crate::{Order, Pid, Vote, VoteChoice, fold};

/// A conversation of 12 participants and 9 comments, two groups, comment 4
/// moderated out: a representativeness output with entries, rows and
/// consensus.
fn computed() -> Repness {
    let mut votes = Vec::new();
    let mut created = 0;
    for pid in 0..12 {
        for tid in 0..9 {
            created += 1;
            let choice = match (pid < 6, (pid * 5 + tid * 3) % 7) {
                (_, 0) => VoteChoice::Pass,
                (true, n) if n < 5 => VoteChoice::Agree,
                (false, n) if n > 2 => VoteChoice::Agree,
                _ => VoteChoice::Disagree,
            };
            votes.push(Vote {
                pid: Pid(pid),
                tid: Tid(tid),
                choice,
                created,
            });
        }
    }
    let out: BTreeSet<Tid> = [Tid(4)].into_iter().collect();
    let matrix = fold(&Order::default(), &votes, &out);
    let groups = vec![
        Group {
            id: 0,
            members: (0..6).map(Pid).collect(),
        },
        Group {
            id: 1,
            members: (6..12).map(Pid).collect(),
        },
    ];
    repness(&matrix, &groups, &out).unwrap()
}

fn empty() -> Repness {
    Repness {
        comment_ids: vec![Tid(3), Tid(1)],
        group_repness: Vec::new(),
        comment_repness: None,
        consensus: Consensus::default(),
    }
}

fn refused_both_ways(value: &Repness) {
    assert!(matches!(
        write_repness(value),
        Err(StateError::Malformed(_))
    ));
    let bytes = repness_bytes(value).unwrap();
    assert!(matches!(
        read_repness(&bytes),
        Err(StateError::Malformed(_))
    ));
}

#[test]
fn a_computed_output_returns_to_the_value_and_the_bytes() {
    let value = computed();
    assert!(!value.group_repness.iter().all(|(_, e)| e.is_empty()));
    let bytes = write_repness(&value).unwrap();
    let back = read_repness(&bytes).unwrap();
    assert_eq!(back, value);
    assert_eq!(write_repness(&back).unwrap(), bytes);
    let none = empty();
    let bytes = write_repness(&none).unwrap();
    assert_eq!(read_repness(&bytes).unwrap(), none);
}

#[test]
fn the_bytes_begin_with_the_schema_and_step_and_keep_their_field_order() {
    let bytes = write_repness(&empty()).unwrap();
    assert_eq!(
        String::from_utf8(bytes).unwrap(),
        concat!(
            "{\"schema\":\"polis-math-state/1\",\"step\":\"repness\",",
            "\"comment_ids\":[3,1],\"groups\":[],\"comment_repness\":null,",
            "\"consensus\":{\"agree\":[],\"disagree\":[]}}"
        )
    );
}

#[test]
fn every_float_returns_to_the_bit() {
    let mut value = computed();
    let odd = [f64::NAN, -0.0, f64::MIN_POSITIVE / 4.0, 1.0 / 3.0];
    let (_, entries) = &mut value.group_repness[0];
    let e = &mut entries[0];
    e.stats.pa = odd[0];
    e.stats.rdt = odd[1];
    e.stats.agree_metric = odd[2];
    value.comment_repness.as_mut().unwrap()[0].repness = odd[3];
    let bytes = write_repness(&value).unwrap();
    let back = read_repness(&bytes).unwrap();
    let s = &back.group_repness[0].1[0].stats;
    assert_eq!(s.pa.to_bits(), odd[0].to_bits());
    assert_eq!(s.rdt.to_bits(), odd[1].to_bits());
    assert_eq!(s.agree_metric.to_bits(), odd[2].to_bits());
    assert_eq!(
        back.comment_repness.as_ref().unwrap()[0].repness.to_bits(),
        odd[3].to_bits()
    );
    assert_eq!(write_repness(&back).unwrap(), bytes);
}

#[test]
fn another_schema_another_step_and_an_unknown_or_missing_field_are_refused() {
    let bytes = String::from_utf8(write_repness(&empty()).unwrap()).unwrap();
    let other = bytes.replace("polis-math-state/1", "polis-math-state/2");
    assert!(matches!(
        read_repness(other.as_bytes()),
        Err(StateError::Schema(_))
    ));
    let pca = write_pca(&PcaOutput::cold()).unwrap();
    assert!(matches!(read_repness(&pca), Err(StateError::Step { .. })));
    let unknown = bytes.replacen("\"groups\":[]", "\"groups\":[],\"extra\":1", 1);
    assert!(matches!(
        read_repness(unknown.as_bytes()),
        Err(StateError::Malformed(_))
    ));
    let missing = bytes.replacen("\"comment_repness\":null,", "", 1);
    assert!(matches!(
        read_repness(missing.as_bytes()),
        Err(StateError::Malformed(_))
    ));
    let side = String::from_utf8(write_repness(&computed()).unwrap())
        .unwrap()
        .replacen("\"repful\":\"agree\"", "\"repful\":\"both\"", 1)
        .replacen("\"repful\":\"disagree\"", "\"repful\":\"both\"", 1);
    assert!(matches!(
        read_repness(side.as_bytes()),
        Err(StateError::Malformed(_))
    ));
}

#[test]
fn a_group_twice_is_refused() {
    let mut value = computed();
    let first = value.group_repness[0].clone();
    value.group_repness.push(first);
    refused_both_ways(&value);
}

#[test]
fn an_entry_outside_the_comment_order_or_its_group_is_refused() {
    let mut value = computed();
    value.group_repness[0].1[0].stats.tid = Tid(99);
    refused_both_ways(&value);
    let mut value = computed();
    value.group_repness[0].1[0].stats.group_id = 7;
    refused_both_ways(&value);
}

#[test]
fn two_best_agree_entries_or_too_many_entries_are_refused() {
    let mut value = computed();
    for e in value.group_repness[0].1.iter_mut() {
        e.best_agree = true;
    }
    if value.group_repness[0].1.len() > 1 {
        refused_both_ways(&value);
    }
    let mut value = computed();
    let entries = &mut value.group_repness[0].1;
    while entries.len() <= REP_CAP {
        let mut e = entries[0];
        e.stats.tid = Tid(100 + entries.len() as i32);
        entries.push(e);
    }
    value.comment_ids.extend((100..110).map(Tid));
    refused_both_ways(&value);
}

#[test]
fn rows_or_consensus_that_do_not_fit_the_groups_are_refused() {
    let mut value = computed();
    value.comment_repness = None;
    refused_both_ways(&value);
    let mut value = empty();
    value.comment_repness = Some(Vec::new());
    refused_both_ways(&value);
    let mut value = empty();
    value.consensus.agree.push(ConsensusEntry {
        tid: Tid(3),
        n_success: 1,
        n_trials: 1,
        p_success: 0.5,
        p_test: 0.5,
    });
    refused_both_ways(&value);
}

#[test]
fn a_repeated_row_for_one_group_and_comment_is_refused() {
    let mut value = computed();
    let rows = value.comment_repness.as_mut().unwrap();
    assert!(!rows.is_empty());
    let again = rows[0];
    rows.push(again);
    refused_both_ways(&value);
}
