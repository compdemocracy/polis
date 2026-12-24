use super::*;
use crate::tallies::Ads;

fn ads(agree: u64, disagree: u64, seen: u64) -> Ads {
    Ads {
        agree,
        disagree,
        seen,
    }
}

fn group(votes: &[(i32, Ads)]) -> GroupVotes {
    GroupVotes {
        n_members: 1,
        votes: votes.iter().map(|(t, a)| (Tid(*t), *a)).collect(),
    }
}

fn tids(ts: &[i32]) -> Vec<Tid> {
    ts.iter().map(|t| Tid(*t)).collect()
}

/// No previous counts: A = P = S = 0, so p = a = 1/2, the novelty is
/// 1 + 8 * 2^0 = 9, and with E = 0 the priority is (1/2 * 1 * 1/2 * 9)^2.
#[test]
fn a_first_update_gives_every_column_the_zero_count_priority() {
    let out = comment_priorities_of(None, &[0.0, 0.0], &BTreeSet::new(), &tids(&[4, 9]), 3);
    assert_eq!(out.skipped, None);
    assert_eq!(out.values.len(), 2);
    for v in out.values.values() {
        assert_eq!(v.to_bits(), 5.0625_f64.to_bits());
    }
    assert!(out.keeps_this_update_s_group_votes());
    assert_eq!(out.written(), Some(&out.values));
}

#[test]
fn a_meta_comment_weighs_forty_nine_whatever_its_counts() {
    let previous: BTreeMap<GroupId, GroupVotes> =
        [(0, group(&[(1, ads(3, 1, 9))]))].into_iter().collect();
    let meta: BTreeSet<Tid> = [Tid(1)].into_iter().collect();
    let out = comment_priorities_of(Some(&previous), &[2.5, 2.5], &meta, &tids(&[1, 2]), 1);
    assert_eq!(out.values[&Tid(1)].to_bits(), 49.0_f64.to_bits());
    assert_ne!(out.values[&Tid(2)], 49.0);
}

/// The counts are summed over every previous group; a comment the previous
/// groups do not count has 0, 0, 0 (here comment 3, new in this update).
#[test]
fn counts_are_summed_over_the_previous_groups_and_a_new_comment_has_none() {
    let previous: BTreeMap<GroupId, GroupVotes> = [
        (0, group(&[(1, ads(2, 1, 4))])),
        (1, group(&[(1, ads(1, 0, 3))])),
    ]
    .into_iter()
    .collect();
    let out = comment_priorities_of(
        Some(&previous),
        &[0.75, 0.75],
        &BTreeSet::new(),
        &tids(&[1, 3]),
        2,
    );
    // A = 3, D = 1, S = 7, P = 3.
    assert_eq!(
        out.values[&Tid(1)].to_bits(),
        priority_metric(false, 3, 3, 7, 0.75).to_bits()
    );
    assert_eq!(
        out.values[&Tid(3)].to_bits(),
        priority_metric(false, 0, 0, 0, 0.75).to_bits()
    );
}

/// The engine's own behaviour on a desynchronised update, printed by it
/// (delphi/polismath at the commit the recordings name, arm64): after a
/// vote on a new comment is folded in without a recompute, the PCA has two
/// columns and the matrix three; `_compute_comment_priorities` logs
/// "extremity length 2 != rating_mat column count 3", returns `{}`, and
/// keeps the group votes it held.
#[test]
fn an_extremity_of_another_length_gives_no_priority_and_keeps_the_held_counts() {
    let out = comment_priorities_of(None, &[0.5, 0.5], &BTreeSet::new(), &tids(&[1, 2, 3]), 4);
    assert_eq!(
        out.skipped,
        Some(Skipped::ExtremityLength {
            extremity: 2,
            columns: 3
        })
    );
    assert!(out.values.is_empty());
    assert_eq!(out.written(), None);
    assert!(!out.keeps_this_update_s_group_votes());
}

#[test]
fn an_empty_matrix_gives_no_priority() {
    for (cols, rows) in [(tids(&[]), 0), (tids(&[]), 3), (tids(&[1]), 0)] {
        let extremity = vec![0.0; cols.len()];
        let out = comment_priorities_of(None, &extremity, &BTreeSet::new(), &cols, rows);
        assert_eq!(out.skipped, Some(Skipped::EmptyMatrix));
        assert_eq!(out.written(), None);
        assert!(!out.keeps_this_update_s_group_votes());
    }
}

/// From 5375 votes seen the novelty's power underflows to 0 (Python on
/// arm64 macOS and on Linux glibc gives 5e-324 at 5373 and 0.0 at 5375,
/// with no error), so the novelty is exactly 1.
#[test]
fn the_novelty_power_runs_into_the_subnormals_and_reaches_zero() {
    assert_eq!(py_pow(2.0, -5373.0 / 5.0).to_bits(), 1);
    assert_eq!(py_pow(2.0, -5375.0 / 5.0).to_bits(), 0);
    assert_eq!(py_pow(2.0, -0.0).to_bits(), 1.0_f64.to_bits());
}
