#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The vote counts on small matrices. Their comparison with the Python
//! engine's stored `vote_stats` is `tests/stored_fields_witness.rs`.

use super::*;
use crate::raw::fold_raw;
use polis_pca_kmeans::{Order, Vote};

fn vote(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

#[test]
fn n_pass_counts_the_cells_with_no_vote_not_the_passes() {
    use VoteChoice::{Agree, Pass};
    // Two participants, two comments: participant 1 agrees with comment 0
    // and passes on comment 1; participant 2 passes on comment 1 and has no
    // vote on comment 0.
    let raw = fold_raw(
        &Order::default(),
        &[
            vote(1, 0, Agree, 1),
            vote(1, 1, Pass, 2),
            vote(2, 1, Pass, 3),
        ],
    );
    let s = vote_stats(&raw);
    // Three votes (an agree and two passes), one empty cell.
    assert_eq!((s.n_votes, s.n_agree, s.n_disagree), (3, 1, 0));
    assert_eq!(s.n_pass, 1, "the one empty cell, not the two passes");
}

#[test]
fn counts_and_ratios_per_comment_and_participant_in_matrix_order() {
    use VoteChoice::{Agree, Disagree, Pass};
    let raw = fold_raw(
        &Order::default(),
        &[
            vote(5, 9, Agree, 1),
            vote(3, 9, Disagree, 2),
            vote(3, 4, Agree, 3),
            vote(5, 4, Pass, 4),
            vote(7, 4, Agree, 5),
            // A revote: the latest choice is the one counted.
            vote(7, 4, Disagree, 6),
        ],
    );
    let s = vote_stats(&raw);
    assert_eq!((s.n_votes, s.n_agree, s.n_disagree, s.n_pass), (5, 2, 2, 1));
    let tids: Vec<i32> = s.comment_stats.iter().map(|(t, _)| t.0).collect();
    assert_eq!(tids, [9, 4], "columns in the order of their first vote");
    let pids: Vec<i32> = s.participant_stats.iter().map(|(p, _)| p.0).collect();
    assert_eq!(pids, [5, 3, 7], "rows in the order of their first vote");
    assert_eq!(s.comment_stats[0].1, Counts::of(2, 1, 1));
    assert_eq!(s.comment_stats[0].1.agree_ratio.to_bits(), 0.5f64.to_bits());
    assert_eq!(s.comment_stats[1].1, Counts::of(3, 1, 1));
    assert_eq!(
        s.comment_stats[1].1.agree_ratio.to_bits(),
        (1.0f64 / 3.0).to_bits()
    );
    // Participant 7 has one vote on comment 4 (the latest, a disagree) and
    // none on comment 9.
    assert_eq!(s.participant_stats[2].1, Counts::of(1, 0, 1));
}

#[test]
fn no_vote_gives_zero_counts_and_a_zero_ratio() {
    let s = vote_stats(&fold_raw(&Order::default(), &[]));
    assert_eq!(s, VoteStats::default());
    assert_eq!(
        s.to_json(),
        serde_json::from_str::<Json>(
            r#"{"n_votes": 0, "n_agree": 0, "n_disagree": 0, "n_pass": 0, "comment_stats": {}, "participant_stats": {}}"#
        )
        .unwrap()
    );
    // max(n_votes, 1): a comment or participant with no vote has ratio 0.0.
    assert_eq!(Counts::of(0, 0, 0).agree_ratio.to_bits(), 0.0f64.to_bits());
}

#[test]
fn the_json_is_the_engine_s_keys_in_its_order() {
    use VoteChoice::{Agree, Disagree};
    let raw = fold_raw(
        &Order::default(),
        &[vote(2, 6, Agree, 1), vote(1, 6, Disagree, 2)],
    );
    let text = vote_stats(&raw).to_json().to_python_json().unwrap();
    assert_eq!(
        text,
        concat!(
            r#"{"n_votes": 2, "n_agree": 1, "n_disagree": 1, "n_pass": 0, "#,
            r#""comment_stats": {"6": {"n_votes": 2, "n_agree": 1, "n_disagree": 1, "agree_ratio": 0.5}}, "#,
            r#""participant_stats": {"2": {"n_votes": 1, "n_agree": 1, "n_disagree": 0, "agree_ratio": 1.0}, "#,
            r#""1": {"n_votes": 1, "n_agree": 0, "n_disagree": 1, "agree_ratio": 0.0}}}"#
        )
    );
}
