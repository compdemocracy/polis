#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use polis_pca_kmeans::kmeans::Cluster;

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

fn pids(v: &[i32]) -> Vec<Pid> {
    v.iter().map(|p| Pid(*p)).collect()
}

#[test]
fn bid_to_pid_sorts_the_base_clusters_by_id_and_keeps_each_members_order() {
    let b = bid_to_pid_of(&[base(7, &[9, 3]), base(2, &[5, 1, 4]), base(4, &[])]);
    assert_eq!(b, BidToPid(vec![pids(&[5, 1, 4]), vec![], pids(&[9, 3])]));
    assert_eq!(bid_to_pid_of(&[]), BidToPid(vec![]));
}

#[test]
fn bid_to_pid_keeps_two_clusters_with_one_id_in_the_order_given() {
    let b = bid_to_pid_of(&[base(3, &[1]), base(1, &[2]), base(3, &[0])]);
    assert_eq!(b, BidToPid(vec![pids(&[2]), pids(&[1]), pids(&[0])]));
}

#[test]
fn up_to_eight_groups_are_visited_in_the_order_given() {
    let ids = [40, 3, 17, 5, 22, 1, 9, 30];
    assert_eq!(group_visit_order(&ids), (0..8).collect::<Vec<_>>());
}

#[test]
fn more_than_eight_groups_are_visited_in_clojure_hash_map_order() {
    let ids: Vec<ClusterId> = (0..9).collect();
    let order: Vec<ClusterId> = group_visit_order(&ids).iter().map(|i| ids[*i]).collect();
    assert_eq!(order, clojure_hash_map_key_order(&ids));
    // The order is not ascending: the threshold matters.
    assert_ne!(order, ids);
    let mut sorted = order.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ids);
}

#[test]
fn a_hand_computed_case() {
    // Global centre over all three projections, participant 9 in no group:
    // (0 + 2 + 4) / 3 = 2 and (0 + 0 + 3) / 3 = 1.
    let proj = [
        (Pid(1), [0.0, 0.0]),
        (Pid(2), [2.0, 0.0]),
        (Pid(9), [4.0, 3.0]),
    ];
    let s = ptptstats_of(
        &proj,
        &[base(0, &[1, 2])],
        &[group(5, &[0])],
        &[(Pid(1), 3), (Pid(9), 1)],
    )
    .unwrap();
    assert_eq!(s.pid, pids(&[1, 2]));
    assert_eq!(s.gid, vec![5, 5]);
    assert_eq!(s.n_votes, vec![Some(3), None]);
    // Group centre (1, 0); the direction is minus one on each axis, over sqrt(2).
    assert_eq!(s.centricness, vec![1.0 - 5.0_f64.sqrt(), 0.0]);
    assert_eq!(s.coreness, vec![0.0, 0.0]);
    let d = 1.0 / 2.0_f64.sqrt();
    assert_eq!(s.extremeness, vec![-1.0 * -d + 0.0, -d]);
}

#[test]
fn one_group_of_everyone_has_a_zero_direction_and_extremeness_zero() {
    let proj = [(Pid(0), [-1.0, -1.0]), (Pid(1), [1.0, 1.0])];
    let s = ptptstats_of(&proj, &[base(0, &[0, 1])], &[group(0, &[0])], &[]).unwrap();
    assert_eq!(s.len(), 2);
    for e in &s.extremeness {
        // Each product is -0.0; their sum from +0.0 is +0.0 here, not -0.0.
        assert_eq!(e.to_bits(), 0.0_f64.to_bits());
    }
    assert_eq!(s.n_votes, vec![None, None]);
}

#[test]
fn members_without_a_projection_are_left_out_and_such_a_group_has_no_rows() {
    let proj = [(Pid(0), [0.0, 1.0]), (Pid(1), [1.0, 0.0])];
    let s = ptptstats_of(
        &proj,
        &[base(0, &[0, 7]), base(1, &[8]), base(2, &[1])],
        &[group(0, &[0]), group(1, &[1]), group(2, &[2])],
        &[(Pid(0), 1), (Pid(1), 1)],
    )
    .unwrap();
    assert_eq!(s.pid, pids(&[0, 1]));
    assert_eq!(s.gid, vec![0, 2]);
}

#[test]
fn no_groups_or_no_projections_give_no_rows() {
    let proj = [(Pid(0), [0.0, 1.0])];
    assert!(
        ptptstats_of(&proj, &[base(0, &[0])], &[], &[])
            .unwrap()
            .is_empty()
    );
    assert!(
        ptptstats_of(&[], &[base(0, &[0])], &[group(0, &[0])], &[])
            .unwrap()
            .is_empty()
    );
    assert!(ptptstats_of(&[], &[], &[], &[]).unwrap().is_empty());
}

#[test]
fn inputs_the_engine_would_read_one_way_are_refused() {
    let proj = [(Pid(0), [0.0, 1.0])];
    assert_eq!(
        ptptstats_of(&[(Pid(0), [0.0, 0.0]), (Pid(0), [1.0, 1.0])], &[], &[], &[]),
        Err(CompanionError::DuplicateProjection { pid: Pid(0) })
    );
    assert_eq!(
        ptptstats_of(&proj, &[], &[], &[(Pid(0), 1), (Pid(0), 2)]),
        Err(CompanionError::DuplicateVoteCount { pid: Pid(0) })
    );
    assert_eq!(
        ptptstats_of(
            &proj,
            &[base(0, &[0])],
            &[group(1, &[0]), group(1, &[0])],
            &[]
        ),
        Err(CompanionError::DuplicateGroup { group: 1 })
    );
    assert!(matches!(
        ptptstats_of(&proj, &[base(0, &[0])], &[group(1, &[4])], &[]),
        Err(CompanionError::Unfold(_))
    ));
    assert!(matches!(
        ptptstats_of(
            &proj,
            &[base(0, &[0]), base(0, &[1])],
            &[group(1, &[0])],
            &[]
        ),
        Err(CompanionError::Unfold(_))
    ));
}

#[test]
fn the_mean_starts_from_the_first_point() {
    // From +0.0 the sum of two -0.0 would be +0.0; from the first, -0.0.
    let m = mean([[-0.0, 1.0], [-0.0, 3.0]].into_iter());
    assert_eq!(m[0].to_bits(), (-0.0_f64).to_bits());
    assert_eq!(m[1], 2.0);
}
