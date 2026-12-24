#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use super::*;
use crate::raw::fold_raw;
use VoteChoice::{Agree, Disagree, Pass};
use polis_pca_kmeans::fold::{Order, Vote, fold};
use polis_pca_kmeans::kmeans::Cluster;

fn v(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

fn base(id: ClusterId, members: &[i32]) -> BaseCluster {
    Cluster {
        id,
        members: members.iter().map(|p| Pid(*p)).collect(),
        center: [0.0, 0.0],
    }
}

fn group(id: ClusterId, members: &[ClusterId]) -> GroupCluster {
    Cluster {
        id,
        members: members.to_vec(),
        center: [0.0, 0.0],
    }
}

fn ads(agree: u64, disagree: u64, seen: u64) -> Ads {
    Ads {
        agree,
        disagree,
        seen,
    }
}

fn raw(choices: &[Vote]) -> RawMatrix {
    fold_raw(&Order::default(), choices)
}

#[test]
fn no_votes_give_the_empty_tallies() {
    let t = tallies_of(&raw(&[]), &[], &[]).unwrap();
    assert_eq!(t, Tallies::default());
}

#[test]
fn one_participant_and_one_comment() {
    let t = tallies_of(
        &raw(&[v(4, 9, Agree, 1)]),
        &[base(0, &[4])],
        &[group(0, &[0])],
    )
    .unwrap();
    let expected = GroupVotes {
        n_members: 1,
        votes: [(Tid(9), ads(1, 0, 1))].into_iter().collect(),
    };
    assert_eq!(t.group_votes, [(0, expected.clone())].into_iter().collect());
    assert_eq!(t.priority_group_votes, t.group_votes);
    assert_eq!(
        t.gac.get(&Tid(9)).map(|x| x.to_bits()),
        Some((2.0_f64 / 3.0).to_bits())
    );
    let bucket = BucketAds {
        agree: vec![1],
        disagree: vec![0],
        seen: vec![1],
    };
    assert_eq!(t.votes_base, [(Tid(9), bucket)].into_iter().collect());
    assert_eq!(t.user_vote_counts, vec![(Pid(4), 1)]);
}

#[test]
fn a_pass_is_seen_and_neither_agree_nor_disagree() {
    let choices = [v(1, 1, Pass, 1), v(2, 1, Disagree, 2), v(3, 1, Agree, 3)];
    let t = tallies_of(&raw(&choices), &[base(0, &[1, 2, 3])], &[group(0, &[0])]).unwrap();
    assert_eq!(t.group_votes[&0].votes[&Tid(1)], ads(1, 1, 3));
}

#[test]
fn a_moderated_out_comment_is_counted_as_voted() {
    let choices = [v(1, 1, Agree, 1), v(1, 2, Disagree, 2), v(2, 2, Agree, 3)];
    let r = raw(&choices);
    let out: BTreeSet<Tid> = [Tid(2)].into_iter().collect();
    // The moderated matrix is the fold's, in the same order.
    let bits =
        |m: &polis_pca_kmeans::Matrix| m.values().iter().map(|x| x.to_bits()).collect::<Vec<_>>();
    let (moderated, folded) = (r.moderated(&out), fold(&Order::default(), &choices, &out));
    assert_eq!(moderated.order(), folded.order());
    assert_eq!(bits(&moderated), bits(&folded));
    let t = tallies_of(&r, &[base(0, &[1, 2])], &[group(0, &[0])]).unwrap();
    assert_eq!(t.group_votes[&0].votes[&Tid(2)], ads(1, 1, 2));
    // Participant 2 has one vote: the zeroed cell of comment 1 is no vote.
    assert_eq!(t.user_vote_counts, vec![(Pid(1), 2), (Pid(2), 1)]);
}

#[test]
fn the_two_copies_differ_only_for_members_with_no_row() {
    // Group 0 has participants 1 and 7, and 7 has no row; group 1 has only 8,
    // who has no row either.
    let choices = [v(1, 1, Agree, 1), v(2, 1, Disagree, 2)];
    let bases = [base(0, &[1, 7]), base(1, &[8]), base(2, &[2])];
    let groups = [group(0, &[0]), group(1, &[1]), group(2, &[2])];
    let t = tallies_of(&raw(&choices), &bases, &groups).unwrap();
    // Served: group 1 is left out, group 0 counts its member with a row.
    assert_eq!(
        t.group_votes.keys().copied().collect::<Vec<_>>(),
        vec![0, 2]
    );
    assert_eq!(t.group_votes[&0].n_members, 1);
    // Priorities: every group, n-members as named, the empty one all zero.
    assert_eq!(
        t.priority_group_votes.keys().copied().collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(t.priority_group_votes[&0].n_members, 2);
    assert_eq!(t.priority_group_votes[&1].n_members, 1);
    assert_eq!(t.priority_group_votes[&1].votes[&Tid(1)], ads(0, 0, 0));
    assert_eq!(t.priority_group_votes[&0].votes, t.group_votes[&0].votes);
    // The consensus multiplies the served groups only.
    let expected = ((2.0_f64 / 3.0) * (1.0 / 3.0)).to_bits();
    assert_eq!(t.gac[&Tid(1)].to_bits(), expected);
}

#[test]
fn a_group_that_saw_nothing_still_multiplies_one_half() {
    let choices = [v(1, 1, Agree, 1), v(2, 2, Agree, 2)];
    let bases = [base(0, &[1]), base(1, &[2])];
    let groups = [group(0, &[0]), group(1, &[1])];
    let t = tallies_of(&raw(&choices), &bases, &groups).unwrap();
    assert_eq!(t.group_votes[&1].votes[&Tid(1)], ads(0, 0, 0));
    assert_eq!(t.gac[&Tid(1)].to_bits(), ((2.0_f64 / 3.0) * 0.5).to_bits());
}

#[test]
fn the_consensus_multiplies_in_ascending_group_order_one_rounding_at_a_time() {
    // Three groups with factors 1/3, 1/3 and 1/5: multiplied the other way
    // round, the product's last bit differs.
    let choices = [
        v(1, 1, Disagree, 1),
        v(2, 1, Disagree, 2),
        v(3, 1, Disagree, 3),
        v(4, 1, Pass, 4),
        v(5, 1, Disagree, 5),
    ];
    let bases = [base(0, &[1]), base(1, &[2]), base(2, &[3, 4, 5])];
    let groups = [group(3, &[0]), group(5, &[1]), group(9, &[2])];
    let t = tallies_of(&raw(&choices), &bases, &groups).unwrap();
    let f: Vec<f64> = [3, 5, 9]
        .iter()
        .map(|g| {
            let a = t.group_votes[g].votes[&Tid(1)];
            (a.agree as f64 + 1.0) / (a.seen as f64 + 2.0)
        })
        .collect();
    let mut in_order = 1.0_f64;
    for factor in &f {
        in_order *= factor;
    }
    assert_eq!(t.gac[&Tid(1)].to_bits(), in_order.to_bits());
    // Another order gives other bits here, so the order is what is tested.
    let mut reversed = 1.0_f64;
    for factor in f.iter().rev() {
        reversed *= factor;
    }
    assert_ne!(in_order.to_bits(), reversed.to_bits());
}

#[test]
fn groups_must_be_in_strictly_ascending_id() {
    let r = raw(&[v(1, 1, Agree, 1)]);
    let bases = [base(0, &[1])];
    for groups in [
        vec![group(2, &[0]), group(1, &[])],
        vec![group(1, &[0]), group(1, &[])],
    ] {
        assert!(matches!(
            tallies_of(&r, &bases, &groups),
            Err(TallyError::GroupsOutOfOrder { .. })
        ));
    }
}

#[test]
fn a_group_naming_an_unknown_base_cluster_is_refused() {
    let r = raw(&[v(1, 1, Agree, 1)]);
    let refused = tallies_of(&r, &[base(0, &[1])], &[group(0, &[4])]);
    assert!(matches!(refused, Err(TallyError::Unfold(_))));
}

#[test]
fn votes_base_is_by_base_cluster_id_and_skips_the_unclustered() {
    let choices = [v(1, 1, Agree, 1), v(2, 1, Disagree, 2), v(3, 1, Agree, 3)];
    // Given out of id order; participant 3 is in no base cluster.
    let bases = [base(5, &[2]), base(1, &[1])];
    let t = tallies_of(&raw(&choices), &bases, &[]).unwrap();
    let bucket = BucketAds {
        agree: vec![1, 0],
        disagree: vec![0, 1],
        seen: vec![1, 1],
    };
    assert_eq!(t.votes_base[&Tid(1)], bucket);
    // No groups: no group votes and no consensus.
    assert!(t.group_votes.is_empty() && t.priority_group_votes.is_empty() && t.gac.is_empty());
}

#[test]
fn user_vote_counts_follow_the_matrix_rows() {
    let carried = Order {
        rows: vec![Pid(9), Pid(3)],
        cols: vec![Tid(1)],
    };
    let choices = [v(3, 1, Agree, 1), v(5, 2, Pass, 2), v(3, 2, Disagree, 3)];
    let t = tallies_of(&fold_raw(&carried, &choices), &[], &[]).unwrap();
    assert_eq!(
        t.user_vote_counts,
        vec![(Pid(9), 0), (Pid(3), 2), (Pid(5), 1)]
    );
}
