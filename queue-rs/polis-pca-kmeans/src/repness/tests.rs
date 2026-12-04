#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;
use crate::{Order, Vote, fold};

const A: VoteChoice = VoteChoice::Agree;
const D: VoteChoice = VoteChoice::Disagree;
const P: VoteChoice = VoteChoice::Pass;

/// A matrix from (participant, comment, choice) in time order.
fn matrix(votes: &[(i32, i32, VoteChoice)], moderated_out: &[i32]) -> Matrix {
    let votes: Vec<Vote> = votes
        .iter()
        .enumerate()
        .map(|(i, &(p, t, choice))| Vote {
            pid: Pid(p),
            tid: Tid(t),
            choice,
            created: i as i64,
        })
        .collect();
    fold(&Order::default(), &votes, &set(moderated_out))
}

fn set(tids: &[i32]) -> BTreeSet<Tid> {
    tids.iter().map(|&t| Tid(t)).collect()
}

fn group(id: GroupId, pids: &[i32]) -> Group {
    Group {
        id,
        members: pids.iter().map(|&p| Pid(p)).collect(),
    }
}

/// The counts of Python's `count_stats` in test_repness_fallback_precision.py.
fn count_stats(tids: &[i32]) -> Vec<CommentStats> {
    tids.iter()
        .map(|&t| {
            comment_stats(
                Tid(t),
                0,
                Counts {
                    na: 0,
                    nd: 1,
                    ns: 3,
                    other_agree: 0,
                    other_disagree: 0,
                    other_votes: 3,
                },
            )
        })
        .collect()
}

fn tids(entries: &[RepEntry]) -> Vec<i32> {
    entries.iter().map(|e| e.stats.tid.0).collect()
}

#[test]
fn no_votes_give_the_uninformative_prior_and_a_test_of_one() {
    let s = comment_stats(Tid(1), 0, Counts::default());
    assert_eq!(s.pa.to_bits(), 0.5f64.to_bits());
    assert_eq!(s.pd.to_bits(), 0.5f64.to_bits());
    assert_eq!(s.pat.to_bits(), 1.0f64.to_bits());
    assert_eq!(s.pdt.to_bits(), 1.0f64.to_bits());
    // Every count zero: pi_hat = 1/2, both proportions equal, z = 0.
    assert_eq!(s.rat.to_bits(), 0.0f64.to_bits());
    assert_eq!(s.ra.to_bits(), 1.0f64.to_bits());
    // A tie of rat and rdt goes to disagree.
    assert_eq!(s.repful, Side::Disagree);
}

#[test]
fn smoothing_is_plus_one_over_plus_two() {
    assert_eq!(smoothed(3, 4), 4.0 / 6.0);
    assert_eq!(smoothed(0, 0), 0.5);
    assert_eq!(prop_test(1, 3), (2.0 * 4f64.sqrt()) * (2.0 / 4.0 - 0.5));
}

#[test]
fn two_prop_test_with_every_vote_agreeing_on_both_sides_is_zero() {
    // pi_hat == 1: 0 / 0.
    assert_eq!(two_prop_test(5, 7, 5, 7).to_bits(), 0.0f64.to_bits());
    assert!(two_prop_test(5, 0, 5, 7) > 0.0);
    assert!(two_prop_test(0, 7, 5, 7) < 0.0);
}

#[test]
fn one_group_compares_against_the_prior() {
    // No one outside the group: other_votes = 0, other_pa = other_pd = 0.5.
    let s = comment_stats(
        Tid(1),
        0,
        Counts {
            na: 3,
            nd: 0,
            ns: 3,
            ..Counts::default()
        },
    );
    assert_eq!(s.ra, s.pa / 0.5);
    assert_eq!(s.rd, s.pd / 0.5);
    assert_eq!(s.agree_metric, ((s.ra * s.rat) * s.pa) * s.pat);
    assert_eq!(s.repful, Side::Agree);
}

#[test]
fn integer_count_witness() {
    // Python: rdt == approx(0.7302967433402214), and its float32 is lower.
    let stats = count_stats(&[0, 1]);
    assert_eq!(stats[0].rdt, 0.7302967433402214);
    assert!(through_f32(stats[0].rdt) < stats[0].rdt);
    let rows = select_rep_comments(&stats, &BTreeSet::new());
    assert_eq!(tids(&rows), vec![1]);
    assert!(!rows[0].best_agree);
    let served = rows[0].served();
    assert_eq!(served.tid, Tid(1));
    assert_eq!(served.repness_test, through_f32(stats[0].rdt));
    // The selection keeps the raw statistic; only the served value is rounded.
    assert_eq!(rows[0].stats.rdt, stats[1].rdt);
}

#[test]
fn fallback_precision_boundaries() {
    // Python's seven cases (test_fallback_precision_boundaries): the fallback
    // compares a raw score against the previous winner's float32.
    for (first, second, winner) in [
        (0.7302967433402214, 0.7302967433402214, 1),
        (0.7, 0.7, 1),
        (0.8, 0.8, 0),
        (0.75, 0.75, 0),
        (0.8, 0.800000005, 0),
        (0.8, 0.80000002, 1),
        (0.7302967433402214, 0.73029674, 1),
    ] {
        let mut stats = count_stats(&[0, 1]);
        stats[0].rdt = first;
        stats[1].rdt = second;
        let rows = select_rep_comments(&stats, &BTreeSet::new());
        assert_eq!(tids(&rows), vec![winner], "{first} then {second}");
    }
}

#[test]
fn order_and_moderation_are_preserved() {
    let stats = count_stats(&[1, 0]);
    assert_eq!(
        tids(&select_rep_comments(&stats, &BTreeSet::new())),
        vec![0]
    );
    assert_eq!(tids(&select_rep_comments(&stats, &set(&[0]))), vec![1]);
}

/// A group row that passes on the agree side with metric controlled by na.
fn agree_row(tid: i32, na: u64, ns: u64) -> CommentStats {
    comment_stats(
        Tid(tid),
        0,
        Counts {
            na,
            nd: 0,
            ns,
            other_agree: 0,
            other_disagree: 10,
            other_votes: 10,
        },
    )
}

fn disagree_row(tid: i32, nd: u64, ns: u64) -> CommentStats {
    comment_stats(
        Tid(tid),
        0,
        Counts {
            na: 0,
            nd,
            ns,
            other_agree: 10,
            other_disagree: 0,
            other_votes: 10,
        },
    )
}

#[test]
fn the_best_agree_entry_takes_one_of_five_places_and_equal_metrics_keep_their_order() {
    // Seven sufficient agree rows with equal metrics: the best-agree entry is
    // the first (later equal rows do not beat it, strict >), then the next
    // four in order.
    let rows: Vec<CommentStats> = (0..7).map(|t| agree_row(t, 10, 10)).collect();
    assert!(rows.iter().all(passes_by_test));
    let out = select_rep_comments(&rows, &BTreeSet::new());
    assert_eq!(tids(&out), vec![0, 1, 2, 3, 4]);
    assert!(out[0].best_agree);
    assert!(out[1..].iter().all(|e| !e.best_agree));
    assert_eq!(out[0].served().n_agree, Some(10));
}

#[test]
fn sufficient_rows_sort_by_their_winning_metric_and_agrees_come_first() {
    let rows = vec![
        disagree_row(0, 10, 10),
        agree_row(1, 6, 10),
        disagree_row(2, 8, 10),
        agree_row(3, 9, 10),
    ];
    let out = select_rep_comments(&rows, &BTreeSet::new());
    // Best agree: row 1 first (no current), then row 3 beats it.
    assert!(out[0].best_agree);
    assert_eq!(out[0].stats.tid, Tid(3));
    assert_eq!(tids(&out), vec![3, 0, 2]);
    assert!(
        out[1..].windows(2).all(|w| {
            !(w[0].stats.repful == Side::Disagree && w[1].stats.repful == Side::Agree)
        })
    );
    let disagrees: Vec<&RepEntry> = out
        .iter()
        .filter(|e| e.stats.repful == Side::Disagree)
        .collect();
    assert!(
        disagrees
            .windows(2)
            .all(|w| w[0].stats.metric() >= w[1].stats.metric())
    );
}

#[test]
fn a_best_agree_entry_whose_side_is_disagree_moves_into_the_disagree_part() {
    // Rows 0 and 1 are sufficient on the disagree side. Row 2 has more
    // agrees than disagrees inside the group (best agree by pa and pat)
    // but its disagree test beats its agree test against the others.
    let rows = vec![
        disagree_row(0, 10, 10),
        disagree_row(1, 9, 10),
        comment_stats(
            Tid(2),
            0,
            Counts {
                na: 6,
                nd: 4,
                ns: 10,
                other_agree: 8,
                other_disagree: 0,
                other_votes: 20,
            },
        ),
    ];
    let out = select_rep_comments(&rows, &BTreeSet::new());
    let ba: Vec<&RepEntry> = out.iter().filter(|e| e.best_agree).collect();
    assert_eq!(ba.len(), 1);
    assert_eq!(ba[0].stats.tid, Tid(2));
    assert_eq!(ba[0].stats.repful, Side::Disagree);
    // Every entry is a disagree; the best-agree entry keeps its place at the head.
    assert!(out.iter().all(|e| e.stats.repful == Side::Disagree));
    assert_eq!(out[0].stats.tid, Tid(2));
}

#[test]
fn with_nothing_sufficient_and_no_best_agree_the_fallback_is_alone() {
    let stats = count_stats(&[0]);
    let out = select_rep_comments(&stats, &BTreeSet::new());
    assert_eq!(tids(&out), vec![0]);
    // A group with no vote on any comment: never sufficient, never best
    // agree, but still a fallback.
    let empty = vec![comment_stats(Tid(9), 0, Counts::default())];
    assert_eq!(
        tids(&select_rep_comments(&empty, &BTreeSet::new())),
        vec![9]
    );
    assert!(select_rep_comments(&empty, &set(&[9])).is_empty());
}

fn cstat(tid: i32, na: u64, nd: u64, ns: u64) -> ConsensusStat {
    ConsensusStat {
        tid: Tid(tid),
        na,
        nd,
        ns,
        pa: smoothed(na, ns),
        pd: smoothed(nd, ns),
        pat: prop_test(na, ns),
        pdt: prop_test(nd, ns),
    }
}

#[test]
fn consensus_keeps_exact_ties_in_row_order_and_the_first_five() {
    // Seven equal rows, then one better: the better first, then rows in order.
    let mut stats: Vec<ConsensusStat> = [24, 19, 47, 57, 27, 3, 8]
        .iter()
        .map(|&t| cstat(t, 9, 0, 10))
        .collect();
    stats.push(cstat(5, 20, 0, 20));
    let c = select_consensus(&stats);
    assert_eq!(
        c.agree.iter().map(|e| e.tid.0).collect::<Vec<_>>(),
        vec![5, 24, 19, 47, 57]
    );
    assert!(c.disagree.is_empty());
    // Five or fewer, all tied: row order, not tid order.
    let few: Vec<ConsensusStat> = [24, 19, 47].iter().map(|&t| cstat(t, 1, 0, 1)).collect();
    let c = select_consensus(&few);
    assert_eq!(
        c.agree.iter().map(|e| e.tid.0).collect::<Vec<_>>(),
        vec![24, 19, 47]
    );
    let e = c.agree[0];
    assert_eq!((e.n_success, e.n_trials), (1, 1));
    assert_eq!(e.p_success, 2.0 / 3.0);
    assert_eq!(e.p_test, (2.0 * 2f64.sqrt()) * 0.5);
}

#[test]
fn consensus_needs_a_majority_and_a_significant_test() {
    let stats = vec![cstat(1, 5, 5, 10), cstat(2, 0, 9, 10), cstat(3, 1, 0, 1)];
    let c = select_consensus(&stats);
    // Comment 1 is even (pa = 0.5, not above); comment 3, one agree of one,
    // passes: pa = 2/3 and pat = sqrt(2) > Z_90.
    assert_eq!(c.agree.iter().map(|e| e.tid.0).collect::<Vec<_>>(), vec![3]);
    assert_eq!(
        c.disagree.iter().map(|e| e.tid.0).collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(c.disagree[0].n_success, 9);
}

#[test]
fn a_moderated_out_comment_counts_as_a_pass_by_everyone_and_is_never_chosen() {
    let m = matrix(
        &[
            (1, 10, A),
            (2, 10, A),
            (3, 10, D),
            (1, 11, A),
            (2, 11, A),
            (3, 11, A),
            (4, 11, A),
        ],
        &[11],
    );
    let out = repness(&m, &[group(0, &[1, 2]), group(1, &[3])], &set(&[11])).unwrap();
    let rows = out.comment_repness.as_ref().unwrap();
    // Two groups by two comments, groups first.
    assert_eq!(
        rows.iter().map(|r| (r.gid, r.tid.0)).collect::<Vec<_>>(),
        vec![(0, 10), (0, 11), (1, 10), (1, 11)]
    );
    // Comment 11 is zeroed for every row, participant 4 (in no group) too.
    let stats = consensus_stats(&m, &set(&[11])).unwrap();
    assert_eq!(stats.iter().map(|s| s.tid.0).collect::<Vec<_>>(), vec![10]);
    assert!(
        out.group_repness
            .iter()
            .all(|(_, l)| l.iter().all(|e| e.stats.tid != Tid(11)))
    );
    // In the group stats it is a pass by each member.
    assert_eq!(rows[1].pa, 1.0 / 4.0);
}

#[test]
fn no_groups_give_the_no_group_shape() {
    let m = matrix(&[(1, 10, A)], &[]);
    let out = repness(&m, &[], &BTreeSet::new()).unwrap();
    assert_eq!(out.comment_ids, vec![Tid(10)]);
    assert!(out.group_repness.is_empty());
    assert_eq!(out.comment_repness, None);
    assert_eq!(out.consensus, Consensus::default());
    let doc = out.to_document();
    assert!(doc["repness_full"].get("comment_repness").is_none());
    assert_eq!(doc["repness"], json!({}));
}

#[test]
fn a_comment_voted_only_by_unclustered_participants_has_all_zero_rows() {
    let m = matrix(&[(1, 10, A), (2, 11, A)], &[]);
    let out = repness(&m, &[group(0, &[1])], &BTreeSet::new()).unwrap();
    let rows = out.comment_repness.unwrap();
    assert_eq!(
        rows.iter().map(|r| r.tid.0).collect::<Vec<_>>(),
        vec![10, 11]
    );
    assert_eq!(rows[1].pa.to_bits(), 0.5f64.to_bits());
    assert_eq!(rows[1].pd.to_bits(), 0.5f64.to_bits());
}

#[test]
fn a_group_whose_members_never_voted_gives_empty_lists_and_no_consensus() {
    // The empty result needs no clustered vote at all: participant 2's only
    // cell is NaN, their row carried from an earlier order.
    let carried = Order {
        rows: vec![Pid(1), Pid(2)],
        cols: vec![Tid(10)],
    };
    let votes = [Vote {
        pid: Pid(1),
        tid: Tid(10),
        choice: A,
        created: 0,
    }];
    let m = fold(&carried, &votes, &BTreeSet::new());
    let out = repness(&m, &[group(0, &[2])], &BTreeSet::new()).unwrap();
    assert_eq!(out.group_repness, vec![(0, Vec::new())]);
    assert_eq!(out.comment_repness, Some(Vec::new()));
    // The engine evaluates no consensus here, though one participant voted.
    assert_eq!(out.consensus, Consensus::default());
}

#[test]
fn invalid_input_is_a_typed_error_never_an_empty_list() {
    let m = matrix(&[(1, 10, A), (2, 10, D)], &[]);
    let none = BTreeSet::new();
    assert_eq!(
        repness(&m, &[group(0, &[1]), group(0, &[2])], &none),
        Err(RepnessError::DuplicateGroup { group: 0 })
    );
    assert_eq!(
        repness(&m, &[group(0, &[1]), group(1, &[1])], &none),
        Err(RepnessError::MemberInTwoGroups {
            pid: Pid(1),
            first: 0,
            second: 1
        })
    );
    assert_eq!(
        repness(&m, &[group(0, &[9])], &none),
        Err(RepnessError::MemberNotInMatrix {
            group: 0,
            pid: Pid(9)
        })
    );
    // A moderated-out comment the matrix did not zero.
    assert_eq!(
        repness(&m, &[group(0, &[1])], &set(&[10])),
        Err(RepnessError::ModeratedOutNotZeroed {
            tid: Tid(10),
            pid: Pid(1)
        })
    );
    assert!(
        !RepnessError::DuplicateGroup { group: 3 }
            .to_string()
            .is_empty()
    );
}

#[test]
fn cells_are_read_by_the_typed_choice() {
    assert_eq!(classify(A.semantic_value()), Some(Cell::Agree));
    assert_eq!(classify(D.semantic_value()), Some(Cell::Disagree));
    assert_eq!(classify(P.semantic_value()), Some(Cell::Pass));
    assert_eq!(classify(f64::NAN), Some(Cell::Missing));
    assert_eq!(classify(2.0), None);
    assert_eq!(classify(0.5), None);
}

#[test]
fn unfolding_concatenates_base_members_in_group_order() {
    let base = vec![
        BaseCluster {
            id: 0,
            members: vec![Pid(5), Pid(1)],
            center: [0.0, 0.0],
        },
        BaseCluster {
            id: 1,
            members: vec![Pid(3)],
            center: [0.0, 0.0],
        },
    ];
    let groups = vec![GroupCluster {
        id: 4,
        members: vec![1, 0],
        center: [0.0, 0.0],
    }];
    assert_eq!(
        unfold_groups(&groups, &base),
        Ok(vec![group(4, &[3, 5, 1])])
    );
    let unknown = vec![GroupCluster {
        id: 4,
        members: vec![2],
        center: [0.0, 0.0],
    }];
    assert_eq!(
        unfold_groups(&unknown, &base),
        Err(RepnessError::UnknownBaseCluster { group: 4, base: 2 })
    );
}

#[test]
fn the_served_entry_rounds_only_the_test_through_float32() {
    let s = agree_row(1, 7, 9);
    let e = RepEntry {
        stats: s,
        best_agree: false,
    }
    .served();
    assert_eq!(e.repful_for, Side::Agree);
    assert_eq!((e.n_success, e.n_trials), (7, 9));
    assert_eq!(e.p_success.to_bits(), s.pa.to_bits());
    assert_eq!(e.repness.to_bits(), s.ra.to_bits());
    assert_eq!(e.repness_test.to_bits(), f64::from(s.rat as f32).to_bits());
    assert_eq!(e.n_agree, None);
}
