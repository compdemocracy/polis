#![allow(clippy::unwrap_used, clippy::expect_used)]
//! participant_info on small matrices. Its comparison with the Python
//! engine's stored `participant_info` is `tests/stored_fields_witness.rs`.

use std::collections::BTreeSet;

use super::*;
use polis_pca_kmeans::kmeans::Cluster;
use polis_pca_kmeans::{Order, Tid, Vote, VoteChoice, fold};

fn vote(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

fn base(id: i64, pids: &[i32]) -> BaseCluster {
    Cluster {
        id,
        members: pids.iter().map(|p| Pid(*p)).collect(),
        center: [0.0, 0.0],
    }
}

fn group(id: i64, bases: &[i64]) -> GroupCluster {
    Cluster {
        id,
        members: bases.to_vec(),
        center: [0.0, 0.0],
    }
}

/// The correlations, each within a few units in the last place of the value
/// worked by hand (a square root squared is not always its square).
fn near(got: &[(i64, f64)], want: &[(i64, f64)]) {
    assert_eq!(got.len(), want.len());
    for ((g, r), (wg, w)) in got.iter().zip(want) {
        assert_eq!(g, wg);
        assert!(
            (r - w).abs() <= 4.0 * f64::EPSILON,
            "group {g}: {r} against {w}"
        );
    }
}

/// The dot product is in plain written order: each product is rounded, then
/// added. With `a` one and 2^-27, `a * a` rounds to one and 2^-26 (the exact
/// square is 2^-54 more), so added to minus that it gives exactly 0.0, where
/// a fused step would keep the 2^-54. The matrix is column-major:
/// participant `i`'s value on comment `c` is `p[c * n + i]`.
#[test]
fn the_dot_product_rounds_each_product_and_then_adds() {
    let a = 1.0 + 2.0_f64.powi(-27);
    let rounded = 1.0 + 2.0_f64.powi(-26);
    assert_eq!(a * a, rounded);
    assert_eq!(covariance_sums(1, &[1.0, a], &[-rounded, a]), [0.0]);
    // Two participants by three comments: each participant's own sum,
    // comment after comment.
    let p = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
    assert_eq!(covariance_sums(2, &p, &[1.0, 10.0, 100.0]), [531.0, 642.0]);
    assert_eq!(covariance_sums(0, &[], &[1.0]), Vec::<f64>::new());
}

/// The bound on a correlation is its dot product's rounding and no wider.
#[test]
fn a_correlation_of_0_500_against_0_504_is_not_within_the_rounding() {
    assert!(!correlation_within_roundoff(0.500, 0.504));
    assert!(!correlation_within_roundoff(0.504, 0.500));
    assert!(correlation_within_roundoff(1.000_000_000_000_000_2, 1.0));
    assert!(correlation_within_roundoff(-0.25, -0.25));
    assert!(!correlation_within_roundoff(
        0.5,
        0.5 + 2.0 * DOT_PRODUCT_ROUNDOFF
    ));
    assert!(!correlation_within_roundoff(f64::NAN, 0.5));
    assert!(!correlation_within_roundoff(f64::INFINITY, f64::INFINITY));
}

#[test]
fn numpy_s_pairwise_sum_is_not_the_sequential_sum() {
    let big = 2f64.powi(53);
    // Fewer than eight: in order from 0.0; each 1.0 is lost against 2^53
    // (2^53 + 1 is a tie, and rounds to the even 2^53).
    assert_eq!(pairwise_sum(&[big, 1.0, 1.0]).to_bits(), big.to_bits());
    // Eight: eight running sums combined in pairs, so the ones are added to
    // each other first: ((2^53 + 1) + (1 + 1)) + ((1 + 1) + (1 + 1)).
    let eight = [big, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0];
    assert_eq!(pairwise_sum(&eight).to_bits(), (big + 6.0).to_bits());
    let mut sequential = 0.0;
    for x in eight {
        sequential += x;
    }
    assert_eq!(sequential.to_bits(), big.to_bits());
    // Past 128: halves at half the count less its remainder by eight.
    let many: Vec<f64> = (0..300).map(|i| f64::from(i) * 0.1).collect();
    assert_eq!(
        pairwise_sum(&many).to_bits(),
        (pairwise_sum(&many[..144]) + pairwise_sum(&many[144..])).to_bits()
    );
}

/// Two groups of three who vote opposite ways on four comments, and a
/// seventh participant in no group.
fn two_camps() -> (
    polis_pca_kmeans::Matrix,
    Vec<GroupCluster>,
    Vec<BaseCluster>,
) {
    use VoteChoice::{Agree, Disagree, Pass};
    let mut votes = Vec::new();
    let mut t = 0;
    for p in 0..6 {
        for c in 0..4 {
            t += 1;
            let (mine, theirs) = if p < 3 {
                (Agree, Disagree)
            } else {
                (Disagree, Agree)
            };
            let choice = match c {
                0 | 1 => mine,
                2 => theirs,
                _ => Pass,
            };
            votes.push(vote(p, c, choice, t));
        }
    }
    // Participant 6 agrees with comment 0 only.
    votes.push(vote(6, 0, Agree, 100));
    let matrix = fold(&Order::default(), &votes, &BTreeSet::new());
    let bases = vec![base(10, &[0, 1, 2]), base(11, &[3, 4, 5])];
    let groups = vec![group(0, &[10]), group(1, &[11])];
    (matrix, groups, bases)
}

#[test]
fn opposite_camps_correlate_plus_and_minus_one() {
    let (matrix, groups, bases) = two_camps();
    let info = participant_info(&matrix, &groups, &bases).unwrap();
    let p0 = &info[0];
    assert_eq!(p0.pid, Pid(0));
    assert_eq!(
        (p0.n_agree, p0.n_disagree, p0.n_pass, p0.n_votes),
        (2, 1, 1, 3)
    );
    assert_eq!(p0.group, Some(0));
    // Comment 3 is a pass for everyone: fewer than three non-zero values in
    // either group, so not valid; the other three are.
    near(&p0.group_correlations, &[(0, 1.0), (1, -1.0)]);
    near(&info[3].group_correlations, &[(0, -1.0), (1, 1.0)]);
}

#[test]
fn n_pass_counts_every_zero_a_comment_never_voted_on_included() {
    let (matrix, groups, bases) = two_camps();
    let info = participant_info(&matrix, &groups, &bases).unwrap();
    // Participant 6 agreed with comment 0 and saw nothing else: its three
    // empty cells are read as 0.0, and counted as passes.
    let p6 = info.iter().find(|p| p.pid == Pid(6)).unwrap();
    assert_eq!(
        (p6.n_agree, p6.n_disagree, p6.n_pass, p6.n_votes),
        (1, 0, 3, 1)
    );
    // In no group: null.
    assert_eq!(p6.group, None);
    // Its values on the valid comments are [1, 0, 0] against a group mean
    // of [1, 1, -1]: a correlation of one half.
    near(&p6.group_correlations, &[(0, 0.5), (1, -0.5)]);
    let r = |g: usize| crate::document::python_float_repr(p6.group_correlations[g].1);
    assert_eq!(
        to_json(std::slice::from_ref(p6)).to_python_json().unwrap(),
        format!(
            r#"{{"6": {{"n_agree": 1, "n_disagree": 0, "n_pass": 3, "n_votes": 1, "group": null, "group_correlations": {{"0": {}, "1": {}}}}}}}"#,
            r(0),
            r(1)
        )
    );
}

#[test]
fn a_constant_participant_has_correlation_zero_and_one_with_no_vote_no_entry() {
    use VoteChoice::Pass;
    let (matrix, groups, bases) = two_camps();
    let mut votes: Vec<Vote> = Vec::new();
    // Rebuild the camps' votes and add two participants: 7 passes on every
    // comment (n_votes 0: no entry); 8 is constant on the valid comments.
    for (i, p) in matrix.rows().iter().enumerate() {
        for (j, t) in matrix.cols().iter().enumerate() {
            let v = matrix.get(i, j).unwrap();
            if v.is_nan() {
                continue;
            }
            let choice = [VoteChoice::Agree, VoteChoice::Disagree, Pass]
                .into_iter()
                .find(|c| c.semantic_value() == v)
                .unwrap();
            votes.push(vote(p.0, t.0, choice, 1 + (i * 4 + j) as i64));
        }
    }
    for c in 0..4 {
        votes.push(vote(7, c, Pass, 1000 + i64::from(c)));
    }
    for c in 0..3 {
        votes.push(vote(8, c, VoteChoice::Agree, 2000 + i64::from(c)));
    }
    let matrix = fold(&Order::default(), &votes, &BTreeSet::new());
    let info = participant_info(&matrix, &groups, &bases).unwrap();
    assert!(info.iter().all(|p| p.pid != Pid(7)));
    let p8 = info.iter().find(|p| p.pid == Pid(8)).unwrap();
    assert_eq!(p8.group_correlations, [(0, 0.0), (1, 0.0)]);
}

#[test]
fn small_groups_and_no_group() {
    let (matrix, _, _) = two_camps();
    // No group: the engine's {} (nothing written).
    assert_eq!(participant_info(&matrix, &[], &[]), None);
    // A group of two members found in the matrix: its correlations are 0.0.
    let bases = vec![base(10, &[0, 1]), base(11, &[3, 4, 5])];
    let groups = vec![group(0, &[10]), group(1, &[11])];
    let info = participant_info(&matrix, &groups, &bases).unwrap();
    assert_eq!(info[0].group_correlations[0], (0, 0.0));
    near(&info[0].group_correlations[1..], &[(1, -1.0)]);
}
