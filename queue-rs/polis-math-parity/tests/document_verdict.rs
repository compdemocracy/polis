//! The document verdict (`polis_math_parity::document_verdict`):
//!
//! - one test per rule, failing and passing, on a small document written
//!   here; signed zero; each bound at its edge; missing coordinates; a wrong
//!   group; ordered ties; exchanged base cluster ids; a true identical pair;
//!   the two forms a stored document is read back in;
//! - Python's whole document at each of the 589 updates of the four public
//!   replay recordings (`tests/fixtures/math-document-replay/`), against
//!   itself and against its own `jsonb` form;
//! - pairs formed from files: Python's stored document of each recording of
//!   the document writer's crate and of each reader's case
//!   (`tests/fixtures/document-verdict/`) against the Rust's document of the
//!   same update, built here by the writer's chain from the same votes.

#![allow(clippy::unwrap_used, clippy::expect_used)]
// The small document is one json! literal.
#![recursion_limit = "512"]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use polis_math_outputs::comment_geometry::{CommentGeometry, project_comments};
use polis_math_outputs::document::{DocumentInputs, EmptyContract, Moderation, document};
use polis_math_outputs::priorities::{CommentPriorities, comment_priorities};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{Tallies, tallies};
use polis_math_parity::document_verdict::{
    AXIS, Bound, CORRELATION, Difference, Family, Judged, NotCompared, Pairing, Priorities, Rule,
    STATISTIC, Verdict, identical, judge,
};
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, KmeansState, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{Repness, repness, unfold_groups};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, Vote, fold, pca, project};
use serde_json::{Value, json};

// ---- a small document ----

/// A whole document in the Python engine's shape: six participants in three
/// base clusters and two groups, three comments.
fn doc() -> Value {
    let info = |g: i64, c0: f64, c1: f64| {
        json!({"n_agree": 2, "n_disagree": 1, "n_pass": 0, "n_votes": 3, "group": g,
               "group_correlations": {"0": c0, "1": c1}})
    };
    let entry = |tid: i64, dir: &str, best: bool| {
        let mut e = json!({"tid": tid, "n-success": 2, "n-trials": 2, "p-success": 0.75,
                           "p-test": 1.5, "repness": 2.0, "repness-test": 1.25,
                           "repful-for": dir, "n-agree": 2});
        if best {
            e["best-agree"] = json!(true);
        }
        e
    };
    let stat = |tid: i64| json!({"tid": tid, "n-success": 4, "n-trials": 5, "p-success": 0.71, "p-test": 1.9});
    let column = json!({"A": [1, 0, 2], "D": [0, 1, 0], "S": [2, 2, 2]});
    json!({
        "last_updated": 1_700_000_000_011_i64,
        "participant_count": 6,
        "comment_count": 3,
        "vote_stats": {"n_votes": 12, "n_agree": 6, "n_disagree": 3, "n_pass": 3,
            "comment_stats": {"10": {"n_votes": 4, "n_agree": 2, "n_disagree": 1, "agree_ratio": 0.5}},
            "participant_stats": {"0": {"n_votes": 3, "n_agree": 2, "n_disagree": 1, "agree_ratio": 0.6666666666666666}}},
        "moderation": {"mod_out_tids": [], "mod_in_tids": [10, 11], "meta_tids": [], "mod_out_ptpts": []},
        "pca": {
            "center": [0.5, -0.25, 0.0],
            "comps": [[0.5, 0.5, 0.25], [0.25, -0.5, 0.5]],
            "comment-projection": [[0.5, -0.5, 0.125], [0.25, 0.75, -0.125]],
            "comment-extremity": [0.5, 0.75, 0.25]
        },
        "proj": {"0": [-1.0, 0.25], "1": [-1.5, 0.5], "2": [0.5, -0.5],
                 "3": [0.75, -0.25], "4": [1.5, 0.75], "5": [1.25, 1.0]},
        "base-clusters": {"id": [0, 1, 2], "members": [[0, 1], [2, 3], [4, 5]],
                          "x": [-1.0, 0.5, 1.5], "y": [0.25, -0.5, 0.75], "count": [2, 2, 2]},
        "group-clusters": [{"id": 0, "members": [0], "center": [-1.0, 0.25]},
                           {"id": 1, "members": [1, 2], "center": [1.0, 0.125]}],
        "group_clusters": [{"id": 0, "center": [1.0, -0.25], "members": [0, 1]},
                           {"id": 1, "center": [-1.0, -0.125], "members": [2, 3, 4, 5]}],
        "repness": {"0": [entry(10, "agree", true), entry(11, "agree", false)],
                    "1": [entry(12, "disagree", false)]},
        "participant_info": {"0": info(0, 0.5, -0.25), "1": info(0, 0.25, -0.5), "2": info(1, -0.5, 0.25),
                             "3": info(1, -0.25, 0.5), "4": info(1, -0.125, 0.75), "5": info(1, 0.0, 0.0625)},
        "comment-priorities": {"10": 1.5, "11": 2.25, "12": 0.5},
        "zid": 1,
        "lastVoteTimestamp": 1_700_000_000_011_i64,
        "lastModTimestamp": null,
        "tids": [10, 11, 12],
        "n": 6,
        "n-cmts": 3,
        "user-vote-counts": {"0": 3, "1": 3, "2": 2, "3": 2, "4": 1, "5": 1},
        "votes-base": {"10": column.clone(), "11": {"A": [0, 1, 0], "D": [1, 0, 1], "S": [1, 1, 1]}, "12": column},
        "group-votes": {"0": {"n-members": 2, "votes": {"10": {"A": 1, "D": 0, "S": 2}}},
                        "1": {"n-members": 4, "votes": {"10": {"A": 2, "D": 1, "S": 4}}}},
        "subgroup-votes": {},
        "subgroup-repness": {},
        "group-aware-consensus": {"10": 0.25, "11": 0.125, "12": 0.0625},
        "in-conv": [0, 1, 2, 3, 4, 5],
        "mod-out": [],
        "mod-in": [10, 11],
        "meta-tids": [],
        "consensus": {"agree": [stat(10), stat(12)], "disagree": [stat(11)]},
        "math_tick": 7,
        "repness_full": {
            "comment_ids": [10, 11, 12],
            "group_repness": {"0": [{"comment_id": 10, "group_id": 0, "pa": 0.75, "ra": 2.0,
                                     "repful": "agree", "best_agree": true}]},
            "comment_repness": [{"tid": 10, "gid": 0, "repness": 1.5, "pa": 0.75, "pd": 0.25}],
            "consensus_comments": {"agree": [stat(10)], "disagree": []}
        }
    })
}

fn formed(python: &Value, rust: &Value) -> Judged {
    judge(python, rust, Pairing::Formed)
}

/// The rule and field of a `differs`.
fn differs(j: &Judged) -> (Rule, String) {
    match &j.verdict {
        Verdict::Differs { first } => (first.rule, first.field.clone()),
        other => panic!("not differs: {other:?} {:?}", j.failures),
    }
}

fn at<'a>(v: &'a mut Value, pointer: &str) -> &'a mut Value {
    v.pointer_mut(pointer)
        .unwrap_or_else(|| panic!("{pointer}: not in the document"))
}

fn all_true(j: &Judged) -> bool {
    j.facts.named().iter().all(|(_, v, _)| *v == Some(true))
}

#[test]
fn the_small_document_is_consistent() {
    let d = doc();
    let j = formed(&d, &d);
    assert_eq!(j.verdict, Verdict::Identical, "{:?}", j.failures);
}

#[test]
fn a_true_identical_pair() {
    let (p, r) = (doc(), doc());
    let j = formed(&p, &r);
    assert_eq!(j.verdict, Verdict::Identical);
    assert!(j.failures.is_empty());
    assert!(all_true(&j), "{:?}", j.facts);
    for f in Family::ALL {
        assert_eq!(j.maxima.get(f), Some(0.0), "{}", f.name());
    }
    assert_eq!(j.priorities, Priorities::NotCompared);
    // The key order of the text read is not read.
    let shuffled: Value =
        serde_json::from_str(r#"{"b": [1, 2.5], "a": {"y": -0.0, "x": 1}}"#).unwrap();
    let ordered: Value =
        serde_json::from_str(r#"{"a": {"x": 1, "y": -0.0}, "b": [1, 2.5]}"#).unwrap();
    assert!(identical(&shuffled, &ordered));
}

#[test]
fn signed_zero_is_within_bounds_never_identical() {
    for (python, rust) in [(0.0, -0.0), (-0.0, 0.0)] {
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, "/pca/comment-projection/1/2") = json!(python);
        *at(&mut r, "/pca/comment-projection/1/2") = json!(rust);
        let j = formed(&p, &r);
        assert_eq!(j.verdict, Verdict::WithinBounds, "{python} {rust}");
        assert!(all_true(&j));
        // The largest difference is zero: zero cannot prove bit identity.
        assert_eq!(j.maxima.get(Family::CommentProjection), Some(0.0));
        // In an exact field too.
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, "/group-aware-consensus/12") = json!(python);
        *at(&mut r, "/group-aware-consensus/12") = json!(rust);
        assert_eq!(formed(&p, &r).verdict, Verdict::WithinBounds);
    }
}

#[test]
fn an_integer_against_the_same_float_is_within_bounds_only_where_a_float_is_read() {
    // A coordinate: within bounds, never identical.
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/proj/2/0") = json!(1);
    *at(&mut r, "/proj/2/0") = json!(1.0);
    assert_eq!(formed(&p, &r).verdict, Verdict::WithinBounds);
    // A count: a difference.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/n") = json!(6.0);
    assert_eq!(differs(&formed(&p, &r)), (Rule::Exact, "n".to_owned()));
}

/// Each bounded field: its pointer, family and the bound and rule that hold
/// it.
const BOUNDED: [(&str, Family, Bound, Rule); 14] = [
    ("/proj/2/0", Family::Proj, AXIS, Rule::AxisBound),
    ("/proj/5/1", Family::Proj, AXIS, Rule::AxisBound),
    (
        "/pca/comment-projection/0/1",
        Family::CommentProjection,
        AXIS,
        Rule::AxisBound,
    ),
    ("/pca/comps/1/2", Family::Components, AXIS, Rule::AxisBound),
    (
        "/pca/comment-extremity/0",
        Family::CommentExtremity,
        AXIS,
        Rule::AxisBound,
    ),
    ("/base-clusters/x/1", Family::BaseXy, AXIS, Rule::AxisBound),
    ("/base-clusters/y/2", Family::BaseXy, AXIS, Rule::AxisBound),
    (
        "/group-clusters/1/center/0",
        Family::GroupCenters,
        AXIS,
        Rule::AxisBound,
    ),
    (
        "/group_clusters/0/center/1",
        Family::GroupCenters,
        AXIS,
        Rule::AxisBound,
    ),
    (
        "/pca/center/1",
        Family::PcaCenter,
        STATISTIC,
        Rule::StatisticBound,
    ),
    (
        "/repness/0/1/p-test",
        Family::ListStatistics,
        STATISTIC,
        Rule::StatisticBound,
    ),
    (
        "/consensus/agree/1/p-success",
        Family::ListStatistics,
        STATISTIC,
        Rule::StatisticBound,
    ),
    (
        "/repness_full/group_repness/0/0/ra",
        Family::ListStatistics,
        STATISTIC,
        Rule::StatisticBound,
    ),
    (
        "/participant_info/3/group_correlations/1",
        Family::Correlations,
        CORRELATION,
        Rule::CorrelationBound,
    ),
];

#[test]
fn each_bound_holds_at_its_edge_and_fails_just_past_it() {
    for (pointer, family, bound, rule) in BOUNDED {
        // P zero: the absolute part alone, met exactly, then passed.
        // P one: the relative part, inside by the absolute part, then past
        // (a half for a family whose range ends at one: a correlation past
        // one is not compared).
        let one = family.range().map_or(1.0, |(_, hi)| hi / 2.0);
        let cases = [
            (0.0, bound.abs, true),
            (0.0, -bound.abs, true),
            (0.0, bound.abs * 1.5, false),
            (one, one + one * bound.rel + bound.abs * 0.5, true),
            (one, one - one * bound.rel - bound.abs * 0.5, true),
            (one, one + one * bound.rel + bound.abs * 2.0, false),
        ];
        for (python, rust, holds) in cases {
            let (mut p, mut r) = (doc(), doc());
            *at(&mut p, pointer) = json!(python);
            *at(&mut r, pointer) = json!(rust);
            let j = formed(&p, &r);
            let error = j.maxima.get(family).unwrap();
            assert_eq!(error, (rust - python).abs(), "{pointer} {python} {rust}");
            assert!(error > 0.0, "{pointer}: a nonzero delta");
            if holds {
                assert_eq!(
                    j.verdict,
                    Verdict::WithinBounds,
                    "{pointer} {python} {rust}: {:?}",
                    j.failures
                );
            } else {
                assert_eq!(differs(&j).0, rule, "{pointer} {python} {rust}");
            }
            assert!(
                all_true(&j),
                "{pointer}: the facts hold whatever the numbers"
            );
        }
    }
}

#[test]
fn the_bounds_are_the_design_s() {
    assert_eq!((AXIS.abs, AXIS.rel), (1e-6, 0.01));
    assert_eq!((STATISTIC.abs, STATISTIC.rel), (1e-6, 0.0001));
    assert_eq!((CORRELATION.abs, CORRELATION.rel), (1e-9, 0.0));
    assert!(!AXIS.holds(f64::NAN, 0.0));
}

#[test]
fn an_exact_float_has_no_bound() {
    let (p, mut r) = (doc(), doc());
    let next = f64::from_bits(0.25_f64.to_bits() + 1);
    *at(&mut r, "/group-aware-consensus/10") = json!(next);
    let j = formed(&p, &r);
    assert_eq!(
        differs(&j),
        (Rule::Exact, "group-aware-consensus.*".to_owned())
    );
    assert_eq!(j.maxima.get(Family::GroupAwareConsensus), Some(next - 0.25));
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/vote_stats/comment_stats/10/agree_ratio") = json!(0.5000000000000001);
    assert_eq!(
        differs(&formed(&p, &r)),
        (
            Rule::Exact,
            "vote_stats.comment_stats.*.agree_ratio".to_owned()
        )
    );
}

#[test]
fn missing_coordinates_give_no_maximum_never_zero() {
    type Cut<'a> = &'a dyn Fn(&mut Value);
    let cases: [(&str, Family, Cut); 5] = [
        ("proj", Family::Proj, &|r| {
            r["proj"].as_object_mut().unwrap().remove("5");
        }),
        ("comps", Family::Components, &|r| {
            r["pca"]["comps"].as_array_mut().unwrap().pop();
        }),
        ("extremity", Family::CommentExtremity, &|r| {
            r["pca"]
                .as_object_mut()
                .unwrap()
                .remove("comment-extremity");
        }),
        ("centre", Family::GroupCenters, &|r| {
            r["group_clusters"][1]
                .as_object_mut()
                .unwrap()
                .remove("center");
        }),
        ("correlations", Family::Correlations, &|r| {
            r["participant_info"]["4"]
                .as_object_mut()
                .unwrap()
                .remove("group_correlations");
        }),
    ];
    for (name, family, cut) in cases {
        let (p, mut r) = (doc(), doc());
        cut(&mut r);
        let j = formed(&p, &r);
        assert_eq!(j.maxima.get(family), None, "{name}");
        assert!(
            j.maxima.0.get(&family).unwrap().is_none(),
            "{name}: null, not zero"
        );
        assert_eq!(j.verdict.name(), "differs", "{name}");
        // The other families are still measured.
        assert_eq!(j.maxima.get(Family::PcaCenter), Some(0.0), "{name}");
    }
    // A participant on one side only: proj and correlations both unknown.
    let (p, mut r) = (doc(), doc());
    r["proj"]
        .as_object_mut()
        .unwrap()
        .insert("6".into(), json!([0.0, 0.0]));
    r["participant_info"].as_object_mut().unwrap().remove("5");
    let j = formed(&p, &r);
    assert_eq!(j.maxima.get(Family::Proj), None);
    assert_eq!(j.maxima.get(Family::Correlations), None);
}

#[test]
fn a_wrong_group_differs_at_groups() {
    // Participant 1 in the other group, in every copy alike.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/base-clusters/members") = json!([[0], [1, 2, 3], [4, 5]]);
    *at(&mut r, "/base-clusters/count") = json!([1, 3, 2]);
    *at(&mut r, "/group_clusters/0/members") = json!([0]);
    *at(&mut r, "/group_clusters/1/members") = json!([1, 2, 3, 4, 5]);
    *at(&mut r, "/participant_info/1/group") = json!(1);
    let j = formed(&p, &r);
    assert_eq!(differs(&j).0, Rule::Groups);
    assert_eq!(j.facts.groups, Some(false));
    assert_eq!(j.facts.repness, Some(true));
    // One copy alone tells it: participant_info.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/participant_info/1/group") = json!(1);
    assert_eq!(formed(&p, &r).facts.groups, Some(false));
    assert_eq!(differs(&formed(&p, &r)).0, Rule::Groups);
}

#[test]
fn an_unassigned_participant_is_a_status_of_its_own() {
    // Python: participant 5 in no group; the Rust: in group 1.
    let (mut p, r) = (doc(), doc());
    *at(&mut p, "/base-clusters/members") = json!([[0, 1], [2, 3], [4]]);
    *at(&mut p, "/base-clusters/count") = json!([2, 2, 1]);
    *at(&mut p, "/group_clusters/1/members") = json!([2, 3, 4]);
    *at(&mut p, "/participant_info/5/group") = Value::Null;
    assert_eq!(formed(&p, &p).verdict, Verdict::Identical);
    let j = formed(&p, &r);
    assert_eq!(j.facts.groups, Some(false));
    assert_eq!(differs(&j).0, Rule::Groups);
}

#[test]
fn ordered_ties_swapped_differ() {
    // Two representative comments with every statistic equal, in the other
    // order; the best-agree marker stays first.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/repness/0/0/tid") = json!(11);
    *at(&mut r, "/repness/0/1/tid") = json!(10);
    let j = formed(&p, &r);
    assert_eq!(differs(&j), (Rule::Repness, "repness".to_owned()));
    assert_eq!(j.facts.repness, Some(false));
    // The statistics are of other comments at these places: not aligned.
    assert_eq!(j.maxima.get(Family::ListStatistics), None);
    // The consensus list's two equal entries, swapped.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/consensus/agree/0/tid") = json!(12);
    *at(&mut r, "/consensus/agree/1/tid") = json!(10);
    let j = formed(&p, &r);
    assert_eq!(
        differs(&j),
        (Rule::ConsensusAgree, "consensus.agree".to_owned())
    );
    assert_eq!(j.facts.consensus_disagree, Some(true));
    // The direction and the marker each alone.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/repness/0/1/repful-for") = json!("disagree");
    assert_eq!(differs(&formed(&p, &r)).0, Rule::Repness);
    let (p, mut r) = (doc(), doc());
    r["repness"]["0"][0]
        .as_object_mut()
        .unwrap()
        .remove("best-agree");
    r["repness"]["0"][1]["best-agree"] = json!(true);
    assert_eq!(differs(&formed(&p, &r)).0, Rule::Repness);
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/consensus/disagree/0/tid") = json!(12);
    assert_eq!(differs(&formed(&p, &r)).0, Rule::ConsensusDisagree);
}

#[test]
fn exchanged_base_identities_differ_with_the_groups_kept() {
    // Base clusters 0 and 1 exchange their ids: each id now holds the other's
    // members, centre and votes; the groups name them by the new ids, so every
    // participant keeps its group.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/base-clusters/members") = json!([[2, 3], [0, 1], [4, 5]]);
    *at(&mut r, "/base-clusters/x") = json!([0.5, -1.0, 1.5]);
    *at(&mut r, "/base-clusters/y") = json!([-0.5, 0.25, 0.75]);
    *at(&mut r, "/group-clusters/0/members") = json!([1]);
    *at(&mut r, "/group-clusters/1/members") = json!([0, 2]);
    for t in ["10", "12"] {
        r["votes-base"][t] = json!({"A": [0, 1, 2], "D": [1, 0, 0], "S": [2, 2, 2]});
    }
    r["votes-base"]["11"] = json!({"A": [1, 0, 0], "D": [0, 1, 1], "S": [1, 1, 1]});
    let j = formed(&p, &r);
    assert_eq!(
        differs(&j),
        (Rule::BaseMembers, "base-clusters.members".to_owned())
    );
    assert_eq!(
        j.facts.named().map(|(n, v, _)| (n, v)),
        [
            ("groups", Some(true)),
            ("repness", Some(true)),
            ("consensus_agree", Some(true)),
            ("consensus_disagree", Some(true)),
            ("base_ids", Some(true)),
            ("base_members", Some(false)),
            ("base_counts", Some(true)),
            ("base_references", Some(false)),
            ("vote_columns", Some(false)),
        ]
    );
}

#[test]
fn base_rules_one_at_a_time() {
    // The same clusters at other positions: the id order differs.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/base-clusters") = json!({"id": [1, 0, 2], "members": [[2, 3], [0, 1], [4, 5]],
        "x": [0.5, -1.0, 1.5], "y": [-0.5, 0.25, 0.75], "count": [2, 2, 2]});
    let j = formed(&p, &r);
    assert_eq!(differs(&j).0, Rule::BaseIds);
    assert_eq!(j.facts.base_members, Some(true));
    // Matched by id, the centres are equal.
    assert_eq!(j.maxima.get(Family::BaseXy), Some(0.0));
    // A count.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/base-clusters/count/2") = json!(3);
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::BaseCounts, "base-clusters.count".to_owned())
    );
    // A reference: the same participants through other base clusters cannot
    // be written with these members, so the reference alone changes.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/group-clusters/1/members") = json!([1]);
    let j = formed(&p, &r);
    assert_eq!(j.facts.base_references, Some(false));
    // A vote column.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/votes-base/11/S/2") = json!(2);
    let j = formed(&p, &r);
    assert_eq!(
        differs(&j),
        (Rule::VoteColumns, "votes-base.*.S.*".to_owned())
    );
    assert_eq!(j.facts.vote_columns, Some(false));
    assert_eq!(j.facts.base_members, Some(true));
}

#[test]
fn memberships_and_moderation_are_sets() {
    for pointer in [
        "/in-conv",
        "/mod-in",
        "/moderation/mod_in_tids",
        "/group_clusters/1/members",
        "/base-clusters/members/0",
        "/group-clusters/1/members",
    ] {
        let (p, mut r) = (doc(), doc());
        at(&mut r, pointer).as_array_mut().unwrap().reverse();
        assert_eq!(formed(&p, &r).verdict, Verdict::WithinBounds, "{pointer}");
    }
    let (p, mut r) = (doc(), doc());
    at(&mut r, "/in-conv").as_array_mut().unwrap().pop();
    assert_eq!(differs(&formed(&p, &r)), (Rule::Sets, "in-conv".to_owned()));
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/moderation/meta_tids") = json!([12]);
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Sets, "moderation.meta_tids".to_owned())
    );
    // The comments' order is not a set.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/repness_full/comment_ids") = json!([11, 10, 12]);
    assert_eq!(differs(&formed(&p, &r)).0, Rule::Exact);
}

#[test]
fn the_comments_are_matched_by_id_in_the_pca() {
    // The Rust's comments in another order, every PCA list in that order: the
    // order of tids differs, the PCA matched by comment does not.
    let (p, mut r) = (doc(), doc());
    let permute = |v: &mut Value| {
        let a = v.as_array_mut().unwrap();
        a.swap(0, 2);
    };
    permute(at(&mut r, "/tids"));
    permute(at(&mut r, "/pca/center"));
    permute(at(&mut r, "/pca/comment-extremity"));
    for k in 0..2 {
        permute(at(&mut r, &format!("/pca/comps/{k}")));
        permute(at(&mut r, &format!("/pca/comment-projection/{k}")));
    }
    let j = formed(&p, &r);
    assert_eq!(differs(&j), (Rule::Exact, "tids.*".to_owned()));
    assert!(
        j.failures.iter().all(|f| f.field == "tids.*"),
        "{:?}",
        j.failures
    );
    for f in [
        Family::PcaCenter,
        Family::Components,
        Family::CommentProjection,
        Family::CommentExtremity,
    ] {
        assert_eq!(j.maxima.get(f), Some(0.0), "{}", f.name());
    }
    // Another set of comments: nothing aligns.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/tids/2") = json!(13);
    let j = formed(&p, &r);
    assert_eq!(j.maxima.get(Family::Components), None);
}

#[test]
fn a_key_on_one_side_only_differs_first() {
    let (p, mut r) = (doc(), doc());
    r.as_object_mut().unwrap().remove("subgroup-votes");
    *at(&mut r, "/n") = json!(7);
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Keys, "subgroup-votes".to_owned())
    );
    let (p, mut r) = (doc(), doc());
    r.as_object_mut()
        .unwrap()
        .insert("an-extra-field".into(), json!(1));
    assert_eq!(
        differs(&formed(&p, &r)),
        // A name the fixed list does not have is written `*`.
        (Rule::Keys, "*".to_owned())
    );
    // Any other field is exact.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/lastVoteTimestamp") = json!(1_700_000_000_012_i64);
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Exact, "lastVoteTimestamp".to_owned())
    );
}

#[test]
fn what_is_given_is_not_compared() {
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/math_tick") = json!(8);
    *at(&mut r, "/moderation/mod_out_ptpts") = json!([3]);
    *at(&mut r, "/comment-priorities/10") = json!(9.5);
    r.as_object_mut().unwrap().remove("comment-priorities");
    let j = formed(&p, &r);
    assert_eq!(j.verdict, Verdict::Identical);
    assert_eq!(
        (j.priorities.name(), j.priorities.reason()),
        ("not_compared", "formula_inputs_not_proven")
    );
    // Whether moderation was applied is given: when the two disagree the pair
    // is not valid.
    let (mut p, r) = (doc(), doc());
    *at(&mut p, "/mod-out") = Value::Null;
    *at(&mut p, "/mod-in") = Value::Null;
    let j = formed(&p, &r);
    assert_eq!(
        j.verdict,
        Verdict::NotCompared {
            reason: NotCompared::ModerationApplied,
            field: Some("mod-out".into())
        }
    );
    assert_eq!(formed(&p, &p).verdict, Verdict::Identical);
}

#[test]
fn documents_that_cannot_be_read_are_not_compared() {
    let d = doc();
    let j = formed(&json!([1]), &d);
    assert_eq!(
        j.verdict,
        Verdict::NotCompared {
            reason: NotCompared::PythonRead,
            field: None
        }
    );
    assert_eq!(j.facts.groups, None);
    assert!(Family::ALL.iter().all(|f| j.maxima.0[f].is_none()));
    let j = formed(&d, &Value::Null);
    assert_eq!(
        j.verdict,
        Verdict::NotCompared {
            reason: NotCompared::RustRead,
            field: None
        }
    );
    // Python's own parts: an id twice, copies that disagree.
    let mut p = doc();
    *at(&mut p, "/base-clusters/id") = json!([0, 1, 1]);
    assert_eq!(
        formed(&p, &d).verdict,
        Verdict::NotCompared {
            reason: NotCompared::PythonRead,
            field: Some("base-clusters".into())
        }
    );
    let mut p = doc();
    *at(&mut p, "/group_clusters/0/members") = json!([0]);
    assert_eq!(
        formed(&p, &d).verdict,
        Verdict::NotCompared {
            reason: NotCompared::PythonRead,
            field: Some("group_clusters".into())
        }
    );
    // The Rust's: a difference, never a reason not to compare.
    let mut r = doc();
    *at(&mut r, "/base-clusters/id") = json!([0, 1, 1]);
    let j = formed(&d, &r);
    assert_eq!(differs(&j), (Rule::Shape, "base-clusters".to_owned()));
    assert_eq!(j.facts.base_ids, Some(false));
    assert_eq!(j.facts.groups, Some(false));
}

#[test]
fn the_line_carries_no_data() {
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/participant_info/3/group_correlations/1") = json!(0.75);
    let line = formed(&p, &r).to_value();
    let text = line.to_string();
    assert!(text.len() < 4096, "{text}");
    assert_eq!(line["verdict"], "differs");
    assert_eq!(line["rule"], "correlation_bound");
    assert_eq!(line["field"], "participant_info.*.group_correlations.*");
    assert_eq!(line["facts"]["groups"], true);
    assert_eq!(line["max_abs_error"]["correlations"], 0.25);
    assert_eq!(
        line["max_abs_error"].as_object().unwrap().len(),
        Family::ALL.len()
    );
    // A maximum is written at round-trip precision.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/proj/0/0") = json!(-1.0 + 1e-7);
    let line = formed(&p, &r).to_value();
    let written = line["max_abs_error"]["proj"].as_f64().unwrap();
    assert_eq!(
        written.to_bits(),
        ((-1.0_f64 + 1e-7) - -1.0).abs().to_bits()
    );
    // No digit of the data in any field name.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/votes-base/11/S/2") = json!(9);
    let j = formed(&p, &r);
    assert!(
        j.failures
            .iter()
            .all(|f| !f.field.bytes().any(|b| b.is_ascii_digit())),
        "{:?}",
        j.failures
    );
}

/// A stored document read back: a `json` column keeps the text Python
/// wrote; a `jsonb` column keeps a number as `numeric`, which has no
/// negative zero and writes no exponent, and keeps no key order.
#[test]
fn the_two_column_types_read_back_otherwise() {
    let n = |text: &str| -> Value { serde_json::from_str(text).unwrap() };
    // The exponent form and the positional form are the same bits.
    assert!(identical(&n("1e-07"), &n("0.0000001")));
    assert!(identical(&n("2.5e-05"), &n("0.000025")));
    // Negative zero is lost.
    assert!(!identical(&n("-0.0"), &n("0.0")));
    // A float with no fraction, written by Python in exponent form, is read
    // back from numeric's text as an integer.
    assert!(n("1e+16").is_f64() && n("10000000000000000").is_u64());
    let place = |p: &mut Value, a: Value, b: Value| {
        *at(p, "/pca/comment-projection/0/2") = a;
        *at(p, "/group-aware-consensus/11") = b;
    };
    let (mut json_column, mut jsonb_column) = (doc(), doc());
    place(&mut json_column, n("-0.0"), n("1e-07"));
    place(&mut jsonb_column, n("0.0"), n("0.0000001"));
    // The Rust's document as computed, Python's read back from each column.
    let rust = json_column.clone();
    assert_eq!(formed(&json_column, &rust).verdict, Verdict::Identical);
    assert_eq!(formed(&jsonb_column, &rust).verdict, Verdict::WithinBounds);
    // Such a float read back as an integer: within bounds where a bound is
    // read, a difference of type in an exact field (outside the bounded
    // families an integer equals only an integer).
    let (mut a, mut b) = (doc(), doc());
    *at(&mut a, "/pca/comment-projection/0/2") = n("1e+16");
    *at(&mut b, "/pca/comment-projection/0/2") = n("10000000000000000");
    assert_eq!(formed(&b, &a).verdict, Verdict::WithinBounds);
    let (mut a, mut b) = (doc(), doc());
    *at(&mut a, "/group-aware-consensus/11") = n("1e+16");
    *at(&mut b, "/group-aware-consensus/11") = n("10000000000000000");
    assert_eq!(differs(&formed(&b, &a)).0, Rule::Exact);
}

// ---- the 589 updates of the public replay recordings ----

/// The text of an xz file: `xz -dc`, or Python's lzma where there is no `xz`.
#[allow(clippy::disallowed_methods)]
fn xz_text(path: &std::path::Path) -> String {
    use std::process::Command;
    let out = match Command::new("xz").arg("-dc").arg(path).output() {
        Ok(out) => out,
        Err(_) => Command::new("python3")
            .arg("-I")
            .arg("-c")
            .arg("import lzma,sys;sys.stdout.buffer.write(lzma.open(sys.argv[1]).read())")
            .arg(path)
            .output()
            .expect("neither xz nor a Python with lzma could be run"),
    };
    assert!(
        out.status.success(),
        "{}: {}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// `value` as a `jsonb` column gives it back: every negative zero a zero.
fn jsonb_form(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.as_f64().is_some_and(|f| f == 0.0 && f.is_sign_negative()) => {
            json!(0.0)
        }
        Value::Array(a) => Value::Array(a.iter().map(jsonb_form).collect()),
        Value::Object(o) => {
            Value::Object(o.iter().map(|(k, v)| (k.clone(), jsonb_form(v))).collect())
        }
        other => other.clone(),
    }
}

/// Each recording: updates, those in a moderation window, those whose
/// Python document holds a negative zero.
const REPLAY: [(&str, usize, usize, usize); 4] = [
    ("vw-straight", 77, 12, NEGATIVE_ZERO[0]),
    ("vw-single", 206, 4, NEGATIVE_ZERO[1]),
    ("biodiversity-straight", 105, 26, NEGATIVE_ZERO[2]),
    ("biodiversity-single", 201, 0, NEGATIVE_ZERO[3]),
];
const NEGATIVE_ZERO: [usize; 4] = [76, 206, 105, 201];
/// The documents of each recording, in `REPLAY`'s order, where Python
/// wrote a group correlation of 1.0000000000000002 (one binary64 step past
/// one, by rounding): inside the family's range, which is widened by its
/// own tolerance, so compared, and identical to itself.
const CORRELATION_PAST_ONE: [usize; 4] = [0, 9, 0, 4];

/// The group correlations of a document.
fn correlations(doc: &Value) -> Vec<f64> {
    doc["participant_info"]
        .as_object()
        .into_iter()
        .flat_map(|info| info.values())
        .filter_map(|p| p["group_correlations"].as_object())
        .flat_map(|c| c.values().filter_map(Value::as_f64))
        .collect()
}

#[test]
fn every_replay_document_reads_is_identical_to_itself_and_to_its_jsonb_form_only_without_negative_zero()
 {
    let folder = support::fixtures::fixtures().join("math-document-replay");
    let mut total = (0, 0, 0);
    let mut found = Vec::new();
    let mut past_one = Vec::new();
    for (name, updates, windows, negative) in REPLAY {
        let file = format!("{name}.jsonl.xz");
        // The recording is the one SHA256SUMS lists.
        support::fixtures::text(&format!("math-document-replay/{name}.schedule"));
        let sums = std::str::from_utf8(support::fixtures::bytes("math-document-replay/SHA256SUMS"))
            .unwrap();
        let digest = polis_math_parity::sha256_hex(support::fixtures::bytes(&format!(
            "math-document-replay/{file}"
        )));
        assert!(
            sums.contains(&format!("{digest}  {file}")),
            "{file}: not the copy SHA256SUMS lists"
        );
        let text = xz_text(&folder.join(&file));
        let mut lines = text.lines();
        let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(header["updates"], updates);
        let (mut n, mut in_window, mut with_negative, mut outside) = (0, 0, 0, 0);
        let mut polled = 0;
        for (i, line) in lines.enumerate() {
            let u: Value = serde_json::from_str(line).unwrap();
            assert_eq!(u["update"], i);
            let python = &u["document"];
            // Python has polled the comments the database held at its first
            // update and at each moderation update; between them the
            // database can hold comments it has not polled.
            if i == 0 || u["kind"] == "m" {
                polled = u["db_comments"].as_i64().unwrap();
            }
            let window = u["db_comments"].as_i64().unwrap() != polled;
            let stored = jsonb_form(python);
            let negative_zero = !identical(&stored, python);
            if negative_zero {
                with_negative += 1;
            }
            // A correlation past one by rounding is still a correlation:
            // every one Python wrote is inside the family's range, and the
            // document is judged as every other.
            let written = correlations(python);
            assert!(
                written.iter().all(|x| Family::Correlations.can_hold(*x)),
                "{name} {i}"
            );
            if written.iter().any(|x| !(-1.0..=1.0).contains(x)) {
                outside += 1;
            }
            let j = judge(python, python, Pairing::Formed);
            assert_eq!(
                j.verdict,
                Verdict::Identical,
                "{name} {i}: {:?}",
                j.failures
            );
            assert!(all_true(&j), "{name} {i}");
            assert!(
                Family::ALL.iter().all(|f| j.maxima.get(*f) == Some(0.0)),
                "{name} {i}"
            );
            if window {
                in_window += 1;
                let j = judge(python, python, Pairing::Refused(NotCompared::Moderation));
                assert_eq!(j.verdict.name(), "not_compared");
            }
            // Python's document read back from jsonb, the Rust's equal in
            // every bit to Python's as written.
            let j = judge(&stored, python, Pairing::Formed);
            if negative_zero {
                assert_eq!(j.verdict, Verdict::WithinBounds, "{name} {i}");
            } else {
                assert_eq!(j.verdict, Verdict::Identical, "{name} {i}");
            }
            n += 1;
        }
        println!(
            "{name}: {n} updates, {in_window} in a moderation window, {with_negative} with a negative zero"
        );
        found.push((name, n, in_window, with_negative));
        past_one.push(outside);
        assert_eq!((n, in_window), (updates, windows), "{name}");
        total.0 += n;
        total.1 += in_window;
        total.2 += with_negative;
        let _ = negative;
    }
    println!(
        "replay: {} updates, {} in a moderation window, {} with a negative zero",
        total.0, total.1, total.2
    );
    assert_eq!((total.0, total.1), (589, 42));
    assert_eq!(
        found.iter().map(|f| f.3).collect::<Vec<_>>(),
        NEGATIVE_ZERO.to_vec(),
        "{found:?}"
    );
    assert_eq!(past_one, CORRELATION_PAST_ONE.to_vec());
}

// ---- pairs formed from files: the writer's chain against Python's documents ----

/// A fixture of the document writer's crate, read at run time and refused
/// unless its SHA-256 is the one its folder's `SHA256SUMS` lists.
#[allow(clippy::disallowed_methods)]
fn outputs_fixture(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("polis-math-outputs")
        .join("tests")
        .join("fixtures");
    let bytes = std::fs::read(root.join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"));
    let (folder, name) = relative.rsplit_once('/').unwrap();
    let sums = std::fs::read_to_string(root.join(folder).join("SHA256SUMS")).unwrap();
    let listed = sums
        .lines()
        .find_map(|l| {
            l.split_once("  ")
                .filter(|(_, n)| *n == name)
                .map(|(d, _)| d)
        })
        .unwrap_or_else(|| panic!("{relative}: not listed in SHA256SUMS"));
    assert_eq!(polis_math_parity::sha256_hex(&bytes), listed, "{relative}");
    String::from_utf8(bytes).unwrap()
}

/// The names of the document recordings in the writer's crate.
#[allow(clippy::disallowed_methods)]
fn recorded_documents() -> BTreeSet<String> {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("polis-math-outputs")
        .join("tests")
        .join("fixtures")
        .join("document");
    std::fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter_map(|n| n.strip_suffix(".json").map(str::to_owned))
        .collect()
}

/// A public export's rows as votes, in time order. Exports are agree = +1;
/// the contracts' decoder is given the export's declared agree value, so no
/// sign is converted by arithmetic here.
fn export_votes(csv: &str) -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, choice) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut votes: Vec<Vote> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            Vote {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                choice: export.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                created: cells[time].parse::<i64>().unwrap() * 1000,
            }
        })
        .collect();
    votes.sort_by_key(|v| v.created);
    votes
}

/// The recorder's form back to a value: `{"o": [[k, v], ...]}` an object,
/// `{"f": hex}` a float by its bits.
fn decode(v: &Value) -> Value {
    match v {
        Value::Object(o) if o.len() == 1 && o.contains_key("o") => Value::Object(
            o["o"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| (e[0].as_str().unwrap().to_owned(), decode(&e[1])))
                .collect(),
        ),
        Value::Object(o) if o.len() == 1 && o.contains_key("f") => {
            let bits = u64::from_str_radix(o["f"].as_str().unwrap(), 16).unwrap();
            Value::Number(serde_json::Number::from_f64(f64::from_bits(bits)).unwrap())
        }
        Value::Object(_) => panic!("an object the recorder does not write"),
        Value::Array(a) => Value::Array(a.iter().map(decode).collect()),
        other => other.clone(),
    }
}

fn tids(v: &Value) -> BTreeSet<Tid> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|t| Tid(i32::try_from(t.as_i64().unwrap()).unwrap()))
        .collect()
}

/// Python's update_moderation on the poll it was given: each set replaced
/// only by a poll that names some, applied from then on.
fn moderate(m: &mut Moderation, poll: &Value) {
    if poll.is_null() {
        return;
    }
    let kept = |previous: &BTreeSet<Tid>, polled: BTreeSet<Tid>| {
        if polled.is_empty() {
            previous.clone()
        } else {
            polled
        }
    };
    m.mod_out = kept(&m.mod_out, tids(&poll["mod_out_tids"]));
    m.mod_in = kept(&m.mod_in, tids(&poll["mod_in_tids"]));
    m.meta = kept(&m.meta, tids(&poll["meta_tids"]));
    let ptpts: BTreeSet<Pid> = poll["mod_out_ptpts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| Pid(i32::try_from(p.as_i64().unwrap()).unwrap()))
        .collect();
    if !ptpts.is_empty() {
        m.mod_out_ptpts = ptpts;
    }
    m.applied = true;
}

/// The document writer's chain over a recording's updates, as its own test
/// runs it: nothing of Python's enters but the votes, the moderation poll
/// each update was given and the wall-clock `math_tick`. Python's document
/// and the Rust's, update by update.
fn updates(csv: &str, recording: &str) -> Vec<(Value, Value)> {
    let rec: Value = serde_json::from_str(recording).unwrap();
    assert_eq!(
        polis_math_parity::sha256_hex(csv.as_bytes()),
        rec["votes_csv_sha256"].as_str().unwrap(),
        "the CSV is the one the recording was made from"
    );
    let votes = export_votes(csv);
    let zid = rec["zid"].as_i64().unwrap();
    let statement = outputs_fixture("empty-contract/pc-zerovote-01-empty.json");
    let contract = EmptyContract::from_statement(&statement).unwrap();
    let mut out = Vec::new();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut held: Option<Tallies> = None;
    let mut moderation = Moderation::default();
    for tick in rec["ticks"].as_array().unwrap() {
        assert!(
            tick.get("refused").is_none(),
            "the engine refused its document"
        );
        let python = decode(&tick["document"]);
        let prefix = &votes[..usize::try_from(tick["n_votes_so_far"].as_i64().unwrap()).unwrap()];
        moderate(&mut moderation, &tick["poll"]);
        let last_updated = prefix.iter().map(|v| v.created).max().unwrap_or(0);
        let matrix = fold(&order, prefix, &moderation.mod_out);
        let raw = fold_raw(&order, prefix);
        let this_pca: Pca;
        let kmeans: KmeansOutput;
        let rep: Option<Repness>;
        let t: Tallies;
        let geometry: CommentGeometry;
        let priorities: CommentPriorities;
        if prefix.is_empty() {
            this_pca = pca(&matrix, &[]);
            kmeans = KmeansOutput {
                state: state.clone(),
                silhouettes: Default::default(),
                chosen_k: None,
                group_clusters: Vec::new(),
            };
            rep = None;
            t = Tallies::default();
            geometry = CommentGeometry::default();
            priorities = CommentPriorities::default();
        } else {
            let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
            this_pca = pca(&matrix, start);
            let proj: Vec<(Pid, Point)> = matrix
                .rows()
                .iter()
                .copied()
                .zip(project(&matrix, &this_pca))
                .collect();
            let counts = vote_counts_before_moderation(matrix.rows(), prefix);
            kmeans = kmeans_update(
                &KmeansInput {
                    proj: &proj,
                    vote_counts: &counts,
                    n_comments: matrix.n_cols(),
                },
                &state,
            );
            let groups =
                unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters).unwrap();
            rep = Some(repness(&matrix, &groups, &moderation.mod_out).unwrap());
            t = tallies(&raw, &kmeans).unwrap();
            geometry = project_comments(&this_pca).unwrap();
            priorities = comment_priorities(held.as_ref(), &geometry, &moderation.meta, &matrix);
            if priorities.keeps_this_update_s_group_votes() {
                held = Some(t.clone());
            }
        }
        let written = document(&DocumentInputs {
            zid,
            raw: &raw,
            pca: &this_pca,
            geometry: &geometry,
            kmeans: &kmeans,
            repness: rep.as_ref(),
            tallies: &t,
            priorities: &priorities,
            moderation: &moderation,
            arrival_order: matrix.cols(),
            last_updated,
            math_tick: python["math_tick"].as_i64().unwrap(),
            empty_contract: &contract,
        })
        .unwrap();
        out.push((python, written.to_value()));
        if !prefix.is_empty() {
            order = matrix.into_order();
            previous_pca = Some(this_pca);
            state = kmeans.state;
        }
    }
    out
}

/// A verdict in one word, with the rule and field of a `differs`.
fn line(j: &Judged) -> String {
    match &j.verdict {
        Verdict::Differs { first } => format!("differs {} {}", first.rule.name(), first.field),
        Verdict::NotCompared { reason, .. } => format!("not_compared {}", reason.name()),
        v => v.name().to_owned(),
    }
}

const VW: &str = "vw/votes.csv";
const BIODIVERSITY: &str = "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv";

/// Every recording of Python's stored document in the writer's crate, with
/// the votes it was made from. The three others in that folder are not
/// documents of an update the Rust writes.
const RECORDED: [(&str, &str); 18] = [
    ("vw-10", VW),
    ("vw-moderation-5", VW),
    ("biodiversity-6", BIODIVERSITY),
    ("battery-vw-single-cut", VW),
    ("battery-vw-every-vote-56", VW),
    ("zero-votes", "degenerate/zero-votes.csv"),
    ("zero-votes-comments-moderated", "degenerate/zero-votes.csv"),
    (
        "zero-then-two-base-clusters",
        "degenerate/two-base-clusters.csv",
    ),
    ("one-participant", "degenerate/one-participant.csv"),
    ("one-comment", "degenerate/one-comment.csv"),
    ("one-base-cluster", "degenerate/one-base-cluster.csv"),
    ("two-base-clusters", "degenerate/two-base-clusters.csv"),
    ("float-group-id", "document-inputs/float-group-id.csv"),
    ("alldisagree-1", "document-inputs/alldisagree-1.csv"),
    ("alldisagree-22", "document-inputs/alldisagree-22.csv"),
    ("allpass-11", "document-inputs/allpass-11.csv"),
    ("zeromod-28", "document-inputs/zeromod-28.csv"),
    ("zerothen-10", "document-inputs/zerothen-10.csv"),
];
const NOT_AN_UPDATE: [&str; 3] = [
    "refused-id-past-i32",
    "refused-vote-not-a-choice",
    "set-orders",
];

/// The verdicts of the 112 updates of the writer's recordings, counted.
/// Three of the Rust's documents hold group correlations of
/// ±1.0000000000000002 (one binary64 step past one) where Python's hold
/// ±1.0: inside the family's range, widened by its own tolerance, so
/// compared, and within the bound.
const RECORDED_VERDICTS: [(&str, usize); 2] = [("identical", 61), ("within_bounds", 51)];

#[test]
fn every_recorded_document_of_the_writer_against_the_rust_s_own() {
    let named: BTreeSet<String> = RECORDED
        .iter()
        .map(|(n, _)| *n)
        .chain(NOT_AN_UPDATE)
        .map(str::to_owned)
        .collect();
    assert_eq!(named, recorded_documents(), "every recording is named here");
    let mut said: BTreeMap<String, usize> = BTreeMap::new();
    for (name, csv) in RECORDED {
        let all = updates(
            &outputs_fixture(csv),
            &outputs_fixture(&format!("document/{name}.json")),
        );
        for (i, (python, rust)) in all.iter().enumerate() {
            let j = formed(python, rust);
            println!(
                "{name} update {}: {} {:?}",
                i + 1,
                line(&j),
                j.maxima.get(Family::Correlations)
            );
            *said.entry(line(&j)).or_default() += 1;
        }
    }
    println!("{said:?}");
    let want: BTreeMap<String, usize> = RECORDED_VERDICTS
        .iter()
        .map(|(l, n)| ((*l).to_owned(), *n))
        .collect();
    assert_eq!(said, want);
}

/// The readers' cases, update by update (the folder's PROVENANCE.txt says
/// where each came from and how it was recorded).
/// Each tie the earlier rules exempted (base cluster ids exchanged) is a
/// difference here; the other differences are the ones those rules found.
const CASES: [(&str, &[&str]); 11] = [
    (
        "ids-exchanged",
        &[
            "within_bounds",
            "differs base_members base-clusters.members",
        ],
    ),
    ("nine-patterns", &["differs groups group-clusters.members"]),
    ("one-direction", &["within_bounds", "identical"]),
    (
        "slow-second-component",
        &[
            "within_bounds",
            "within_bounds",
            "within_bounds",
            "differs axis_bound pca.comps",
            "within_bounds",
        ],
    ),
    (
        "group-partition",
        &["differs groups group-clusters.members"],
    ),
    (
        "base-labels",
        &[
            "identical",
            "identical",
            "differs base_members base-clusters.members",
        ],
    ),
    (
        "two-member-split",
        &[
            "identical",
            "identical",
            "differs base_members base-clusters.members",
        ],
    ),
    (
        "base-labels-9-votes",
        &["identical", "differs base_members base-clusters.members"],
    ),
    ("second-component-zero", &["differs axis_bound pca.comps"]),
    (
        "slow-power-iteration",
        &["within_bounds", "differs axis_bound pca.comps"],
    ),
    (
        "components-swapped",
        &["identical", "within_bounds", "differs axis_bound pca.comps"],
    ),
];

#[test]
fn the_readers_cases_come_out_as_the_rules_say() {
    let listed = support::fixtures::text("document-verdict/cases.txt");
    let names: Vec<&str> = listed
        .lines()
        .map(|l| l.split(' ').next().unwrap())
        .collect();
    let mut got_all = Vec::new();
    for name in &names {
        let all = updates(
            support::fixtures::text(&format!("document-verdict/{name}.csv")),
            support::fixtures::text(&format!("document-verdict/{name}.json")),
        );
        let got: Vec<String> = all.iter().map(|(p, r)| line(&formed(p, r))).collect();
        println!("{name}: {got:?}");
        got_all.push((name.to_string(), got));
    }
    let want: Vec<(String, Vec<String>)> = CASES
        .iter()
        .map(|(n, l)| ((*n).to_owned(), l.iter().map(|s| (*s).to_owned()).collect()))
        .collect();
    assert_eq!(got_all, want);
}

// ---- the cases of the independent read ----

/// Ids and counts are exact: two integers of one value, or the same
/// integral float on both sides (Python's form of `repness_full`'s
/// `group_id`, which the Rust's writer copies). A float against an integer
/// is a difference, and neither is given a bound.
#[test]
fn ids_and_counts_are_exact() {
    // The reader's case: 10000.0 trials against 10001.
    let p = json!({"repness": {"0": [{"tid": 8, "n-trials": 10000.0}]}});
    let r = json!({"repness": {"0": [{"tid": 8, "n-trials": 10001}]}});
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Exact, "repness.*.*.n-trials".to_owned())
    );
    for (python, rust) in [
        (json!(10000.0), json!(10001)),
        (json!(2.0), json!(2)),
        (json!(2), json!(2.0)),
        (json!(2), json!(3)),
    ] {
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, "/repness/0/0/n-trials") = python.clone();
        *at(&mut r, "/repness/0/0/n-trials") = rust.clone();
        let j = formed(&p, &r);
        assert_eq!(
            differs(&j),
            (Rule::Exact, "repness.*.*.n-trials".to_owned()),
            "{python} {rust}"
        );
        assert_eq!(
            j.maxima.get(Family::ListStatistics),
            Some(0.0),
            "a count is not a statistic: {python} {rust}"
        );
    }
    // The reader's case: a group id of the full list shifted by 5e-7.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/repness_full/group_repness/0/0/group_id") = json!(0.0000005);
    assert_eq!(
        differs(&formed(&p, &r)),
        (
            Rule::Exact,
            "repness_full.group_repness.*.*.group_id".to_owned()
        )
    );
    // Python's float form of a group id on both sides is the same id;
    // against the integer it is a difference.
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/repness_full/group_repness/0/0/group_id") = json!(0.0);
    *at(&mut r, "/repness_full/group_repness/0/0/group_id") = json!(0.0);
    assert_eq!(formed(&p, &r).verdict, Verdict::Identical);
    assert_eq!(
        differs(&formed(&p, &doc())),
        (
            Rule::Exact,
            "repness_full.group_repness.*.*.group_id".to_owned()
        )
    );
    // Every other id and count, written as the float of its own value.
    for pointer in [
        "/n",
        "/n-cmts",
        "/zid",
        "/participant_count",
        "/comment_count",
        "/lastVoteTimestamp",
        "/last_updated",
        "/user-vote-counts/3",
        "/vote_stats/n_votes",
        "/vote_stats/comment_stats/10/n_agree",
        "/vote_stats/participant_stats/0/n_disagree",
        "/participant_info/2/n_votes",
        "/votes-base/10/A/0",
        "/group-votes/1/n-members",
        "/group-votes/0/votes/10/S",
        "/repness/1/0/n-agree",
        "/repness/1/0/n-success",
        "/consensus/agree/0/n-success",
        "/consensus/disagree/0/n-trials",
        "/repness_full/comment_ids/1",
        "/repness_full/comment_repness/0/gid",
        "/repness_full/comment_repness/0/tid",
        "/repness_full/group_repness/0/0/comment_id",
        "/repness_full/consensus_comments/agree/0/n-trials",
    ] {
        let (p, mut r) = (doc(), doc());
        let value = p.pointer(pointer).and_then(Value::as_i64).unwrap();
        *at(&mut r, pointer) = json!(value as f64);
        let j = formed(&p, &r);
        assert!(
            matches!(j.verdict, Verdict::Differs { .. }),
            "{pointer}: {:?}",
            j.verdict
        );
    }
}

/// Only the families the design names carry a bound: a float of a list
/// that is not one of the list's named statistics is exact.
#[test]
fn only_the_named_statistics_carry_a_bound() {
    let (mut p, mut r) = (doc(), doc());
    p["repness"]["0"][0]["an-unnamed-float"] = json!(0.5);
    r["repness"]["0"][0]["an-unnamed-float"] = json!(0.5000001);
    assert_eq!(differs(&formed(&p, &r)).0, Rule::Exact);
    // The same difference in a named statistic is within its bound.
    let (p, mut r) = (doc(), doc());
    *at(&mut r, "/repness/0/0/p-test") = json!(1.5000001);
    assert_eq!(formed(&p, &r).verdict, Verdict::WithinBounds);
}

/// The largest differences count coordinates written as integers, and a
/// failed groups fact names the copy that failed.
#[test]
fn integer_coordinates_count_and_the_failing_copy_is_named() {
    // The reader's case: a projection of 1 against 2, both integers.
    let j = formed(
        &json!({"proj": {"0": [1, 0]}}),
        &json!({"proj": {"0": [2, 0]}}),
    );
    assert_eq!(differs(&j), (Rule::AxisBound, "proj.*.*".to_owned()));
    assert_eq!(j.maxima.get(Family::Proj), Some(1.0));
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/proj/0/0") = json!(1);
    *at(&mut r, "/proj/0/0") = json!(2);
    let j = formed(&p, &r);
    assert_eq!(differs(&j), (Rule::AxisBound, "proj.*.*".to_owned()));
    assert_eq!(j.maxima.get(Family::Proj), Some(1.0));
    for (pointer, family) in [
        ("/pca/comps/0/0", Family::Components),
        ("/base-clusters/x/0", Family::BaseXy),
        ("/group_clusters/0/center/0", Family::GroupCenters),
    ] {
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, pointer) = json!(3);
        *at(&mut r, pointer) = json!(5);
        let j = formed(&p, &r);
        assert_eq!(j.maxima.get(family), Some(2.0), "{pointer}");
        assert!(matches!(j.verdict, Verdict::Differs { .. }), "{pointer}");
    }
    // A correlation is in [-1, 1]: integers 0 against 1 count; 3 against 5
    // are not compared (`a_bounded_number_is_compared_by_one_lossless_difference_or_not_at_all`).
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/participant_info/0/group_correlations/0") = json!(0);
    *at(&mut r, "/participant_info/0/group_correlations/0") = json!(1);
    let j = formed(&p, &r);
    assert_eq!(j.maxima.get(Family::Correlations), Some(1.0));
    assert!(matches!(j.verdict, Verdict::Differs { .. }));
    // The reader's case: one participant's group in participant_info.
    let p = json!({"user-vote-counts": {"0": 2}, "participant_info": {"0": {"group": 0}}});
    let r = json!({"user-vote-counts": {"0": 2}, "participant_info": {"0": {"group": 1}}});
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Groups, "participant_info.*.group".to_owned())
    );
    // Each copy of the whole document on its own.
    type Change<'a> = &'a dyn Fn(&mut Value);
    let cases: [(&str, Change); 4] = [
        ("participant_info.*.group", &|r: &mut Value| {
            *at(r, "/participant_info/1/group") = json!(1);
        }),
        ("group_clusters.members", &|r: &mut Value| {
            *at(r, "/group_clusters/0/members") = json!([0]);
            *at(r, "/group_clusters/1/members") = json!([1, 2, 3, 4, 5]);
        }),
        ("group-clusters.members", &|r: &mut Value| {
            *at(r, "/group-clusters/0/members") = json!([0, 1]);
            *at(r, "/group-clusters/1/members") = json!([2]);
        }),
        ("user-vote-counts", &|r: &mut Value| {
            r["user-vote-counts"]["6"] = json!(1);
        }),
    ];
    for (field, change) in cases {
        let (p, mut r) = (doc(), doc());
        change(&mut r);
        let j = formed(&p, &r);
        assert_eq!(j.facts.groups, Some(false), "{field}");
        assert_eq!(differs(&j), (Rule::Groups, field.to_owned()), "{field}");
    }
}

/// Base-26 letters of `n`: a key of letters only.
fn letters(mut n: usize) -> String {
    let mut s = String::new();
    loop {
        s.push(char::from(b'a' + (n % 26) as u8));
        n /= 26;
        if n == 0 {
            return s;
        }
    }
}

/// Every object of `v` given a key of its own on this side and one on both
/// sides with another value on each, every text changed: all of it
/// marked `Zq`. The two maps whose keys the rules read as ids are left as
/// they are, so that the document can still be read.
fn mark(v: &mut Value, side: &str, n: &mut usize, ids: bool) {
    match v {
        Value::Object(m) => {
            for (k, c) in m.iter_mut() {
                let keyed = matches!(
                    k.as_str(),
                    "user-vote-counts" | "participant_info" | "repness"
                );
                mark(c, side, n, keyed);
            }
            if !ids {
                *n += 1;
                m.insert(
                    format!("Zq{side}{}", letters(*n)),
                    json!(format!("Zq{side}")),
                );
                m.insert(format!("Zqboth{}", letters(*n)), json!({"Zqinner": side}));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|c| mark(c, side, n, false)),
        Value::String(s) => *s = format!("Zq{side}{s}"),
        _ => {}
    }
}

/// No key or text of either document reaches the result: the field of a
/// failure is written in the document's own fixed names, and every other
/// key is `*`.
#[test]
fn no_string_of_the_documents_reaches_the_result() {
    // The reader's two cases: a top-level name and a participant's key.
    let (p, mut r) = (doc(), doc());
    r["MadeUpName"] = json!(true);
    let j = formed(&p, &r);
    assert_eq!(differs(&j), (Rule::Keys, "*".to_owned()));
    assert!(!j.to_value().to_string().contains("MadeUpName"));
    let (p, mut r) = (doc(), doc());
    r["proj"]["MadeUpName"] = json!([0.0, 0.0]);
    let j = formed(&p, &r);
    assert_eq!(differs(&j), (Rule::Exact, "proj.*".to_owned()));
    assert!(!j.to_value().to_string().contains("MadeUpName"));
    // Marked everywhere.
    let (mut p, mut r) = (doc(), doc());
    mark(&mut p, "Py", &mut 0, false);
    mark(&mut r, "Ru", &mut 0, false);
    let j = formed(&doc(), &r);
    assert!(j.failures.len() > 20, "{:?}", j.failures);
    for (a, b) in [(&p, &r), (&r, &p), (&p, &doc()), (&doc(), &r), (&doc(), &p)] {
        for pairing in [Pairing::Formed, Pairing::Refused(NotCompared::Inputs)] {
            let j = judge(a, b, pairing);
            let text = j.to_value().to_string();
            assert!(!text.contains("Zq"), "{text}");
            assert!(
                j.failures.iter().all(|f| !f.field.contains("Zq")),
                "{:?}",
                j.failures
            );
        }
    }
}

/// Every name the 589 Python documents of the public replay use, at a place
/// whose keys are names, is in the fixed list; every field the verdict
/// writes is the fixed list's names and `*` alone.
#[test]
fn the_field_names_are_the_fixed_list_and_cover_the_replay_documents() {
    let names: BTreeSet<&str> = polis_math_parity::document_verdict::FIELD_NAMES
        .iter()
        .flat_map(|list| list.iter().copied())
        .collect();
    let fields_of =
        |j: &Judged| -> Vec<String> { j.failures.iter().map(|f| f.field.clone()).collect() };
    let (mut p, mut r) = (doc(), doc());
    mark(&mut p, "Py", &mut 0, false);
    mark(&mut r, "Ru", &mut 0, false);
    for j in [formed(&doc(), &r), formed(&p, &doc()), formed(&p, &r)] {
        for field in fields_of(&j) {
            assert!(
                field.split('.').all(|s| s == "*" || names.contains(s)),
                "{field}"
            );
        }
    }
    /// Every key of `v` that is not an integer: the document's own names.
    fn keys(v: &Value, out: &mut BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    if k.parse::<i64>().is_err() {
                        out.insert(k.clone());
                    }
                    keys(c, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| keys(c, out)),
            _ => {}
        }
    }
    let folder = support::fixtures::fixtures().join("math-document-replay");
    let mut used = BTreeSet::new();
    let mut documents = 0;
    for (name, ..) in REPLAY {
        let text = xz_text(&folder.join(format!("{name}.jsonl.xz")));
        for line in text.lines().skip(1) {
            let u: Value = serde_json::from_str(line).unwrap();
            keys(&u["document"], &mut used);
            documents += 1;
        }
    }
    assert_eq!(documents, 589);
    let missing: Vec<&String> = used
        .iter()
        .filter(|k| !names.contains(k.as_str()))
        .collect();
    assert!(missing.is_empty(), "{missing:?}");
}

/// A pair that is not compared carries its reason and nothing else: every
/// fact, every largest difference and the count of failures are null.
#[test]
fn a_pair_not_compared_carries_its_reason_and_nothing_else() {
    let nothing = |j: &Judged| {
        assert_eq!(j.verdict.name(), "not_compared", "{:?}", j.verdict);
        assert!(
            j.facts.named().iter().all(|(_, v, _)| v.is_none()),
            "{:?}",
            j.facts
        );
        assert!(
            Family::ALL.iter().all(|f| j.maxima.0[f].is_none()),
            "{:?}",
            j.maxima
        );
        assert!(j.failures.is_empty(), "{:?}", j.failures);
        let line = j.to_value();
        assert!(line["failures"].is_null(), "{line}");
        assert!(
            line["facts"]
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_null),
            "{line}"
        );
        assert!(
            line["max_abs_error"]
                .as_object()
                .unwrap()
                .values()
                .all(Value::is_null),
            "{line}"
        );
        assert!(line["reason"].is_string(), "{line}");
    };
    for reason in [
        NotCompared::Moderation,
        NotCompared::Inputs,
        NotCompared::Size,
    ] {
        // Two equal documents, and two that differ.
        let (p, mut r) = (doc(), doc());
        nothing(&judge(&p, &r, Pairing::Refused(reason)));
        *at(&mut r, "/participant_info/1/group") = json!(1);
        let j = judge(&p, &r, Pairing::Refused(reason));
        assert_eq!(
            j.verdict,
            Verdict::NotCompared {
                reason,
                field: None
            }
        );
        nothing(&j);
    }
    // The verdict's own reasons.
    let (mut p, r) = (doc(), doc());
    *at(&mut p, "/mod-out") = Value::Null;
    *at(&mut p, "/mod-in") = Value::Null;
    nothing(&formed(&p, &r));
    nothing(&formed(&json!([1]), &doc()));
    nothing(&formed(&doc(), &Value::Null));
}

// ---- the cases of the independent re-read ----

/// Outside the bounded families a value equals only a value of its own JSON
/// type: an integer only an integer, a float only a float, a list of ids only
/// a list of integers. The one exception is written in the code: Python
/// writes `repness_full.group_repness.*.*.group_id` as an integral float and
/// the Rust's writer copies it, so the same integral float on both sides is
/// the same id there, and nowhere else.
#[test]
fn outside_the_bounded_families_a_value_equals_only_its_own_type() {
    // The re-read's case: an integer against a float in a moderation set.
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/moderation/mod_in_tids") = json!([10.0, 11]);
    *at(&mut r, "/moderation/mod_in_tids") = json!([10, 11]);
    assert_eq!(
        differs(&formed(&p, &r)),
        (Rule::Sets, "moderation.mod_in_tids".to_owned())
    );
    // The same in a top-level set, in either direction, and floats on both
    // sides of a list of ids.
    for (pointer, python, rust) in [
        ("/mod-in", json!([10, 11]), json!([10.0, 11])),
        (
            "/in-conv",
            json!([0, 1, 2, 3, 4, 5.0]),
            json!([0, 1, 2, 3, 4, 5]),
        ),
        (
            "/moderation/mod_in_tids",
            json!([10.0, 11.0]),
            json!([10.0, 11.0]),
        ),
    ] {
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, pointer) = python.clone();
        *at(&mut r, pointer) = rust.clone();
        assert_eq!(
            differs(&formed(&p, &r)).0,
            Rule::Sets,
            "{pointer} {python} {rust}"
        );
    }
    // An exact number of no named family, and one of a key the schema does
    // not name: an integer against the same float differs.
    for (pointer, python, rust) in [
        ("/group-aware-consensus/10", json!(1), json!(1.0)),
        ("/group-aware-consensus/10", json!(0.0), json!(0)),
        (
            "/vote_stats/comment_stats/10/agree_ratio",
            json!(1),
            json!(1.0),
        ),
    ] {
        let (mut p, mut r) = (doc(), doc());
        *at(&mut p, pointer) = python.clone();
        *at(&mut r, pointer) = rust.clone();
        assert_eq!(
            differs(&formed(&p, &r)).0,
            Rule::Exact,
            "{pointer} {python} {rust}"
        );
    }
    let (mut p, mut r) = (doc(), doc());
    p["an-unnamed-number"] = json!(2);
    r["an-unnamed-number"] = json!(2.0);
    assert_eq!(differs(&formed(&p, &r)), (Rule::Exact, "*".to_owned()));
    // An id or a count written as the same integral float on both sides is
    // not an id or a count: it differs.
    for pointer in [
        "/repness/0/0/n-trials",
        "/comment_count",
        "/votes-base/10/A/0",
        "/repness_full/comment_repness/0/tid",
        "/group-votes/0/votes/10/S",
    ] {
        let (mut p, mut r) = (doc(), doc());
        let value = p.pointer(pointer).and_then(Value::as_i64).unwrap();
        *at(&mut p, pointer) = json!(value as f64);
        *at(&mut r, pointer) = json!(value as f64);
        assert!(
            matches!(formed(&p, &r).verdict, Verdict::Differs { .. }),
            "{pointer}"
        );
    }
    // The exception, and only there.
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/repness_full/group_repness/0/0/group_id") = json!(0.0);
    *at(&mut r, "/repness_full/group_repness/0/0/group_id") = json!(0.0);
    assert_eq!(formed(&p, &r).verdict, Verdict::Identical);
}

/// Every fact is the record of its own comparisons: a comparison that fails
/// under a fact's rule makes the fact false, whichever part of the judge
/// makes it, and a fact is false only with a failure of its rule. The
/// re-read's case: a vote column of 1 against 1.0 failed `vote_columns` and
/// the fact said true.
#[test]
fn every_fact_is_false_exactly_when_a_comparison_of_its_rule_fails() {
    type Change<'a> = &'a dyn Fn(&mut Value);
    let cases: [(&str, Change); 14] = [
        ("vote_columns", &|r: &mut Value| {
            *at(r, "/votes-base/10/A/0") = json!(1.0)
        }),
        ("vote_columns", &|r: &mut Value| {
            *at(r, "/votes-base/11/S/2") = json!(2)
        }),
        ("vote_columns", &|r: &mut Value| {
            r.as_object_mut().unwrap().remove("votes-base");
        }),
        ("groups", &|r: &mut Value| {
            *at(r, "/participant_info/1/group") = json!(1)
        }),
        ("groups", &|r: &mut Value| {
            *at(r, "/group_clusters/0/members") = json!([0]);
            *at(r, "/group_clusters/1/members") = json!([1, 2, 3, 4, 5]);
        }),
        ("repness", &|r: &mut Value| {
            *at(r, "/repness/0/1/tid") = json!(12)
        }),
        ("repness", &|r: &mut Value| {
            *at(r, "/repness/1/0/repful-for") = json!("agree")
        }),
        ("consensus_agree", &|r: &mut Value| {
            *at(r, "/consensus/agree/1/tid") = json!(11)
        }),
        ("consensus_disagree", &|r: &mut Value| {
            *at(r, "/consensus/disagree/0/tid") = json!(12);
        }),
        ("base_ids", &|r: &mut Value| {
            *at(r, "/base-clusters/id") = json!([0, 2, 1]);
            *at(r, "/base-clusters/members") = json!([[0, 1], [4, 5], [2, 3]]);
            *at(r, "/base-clusters/x") = json!([-1.0, 1.5, 0.5]);
            *at(r, "/base-clusters/y") = json!([0.25, 0.75, -0.5]);
        }),
        ("base_members", &|r: &mut Value| {
            *at(r, "/base-clusters/members") = json!([[0, 2], [1, 3], [4, 5]]);
        }),
        ("base_counts", &|r: &mut Value| {
            *at(r, "/base-clusters/count/0") = json!(3)
        }),
        ("base_references", &|r: &mut Value| {
            *at(r, "/group-clusters/0/members") = json!([0, 1]);
            *at(r, "/group-clusters/1/members") = json!([2]);
        }),
        ("base_references", &|r: &mut Value| {
            *at(r, "/group-clusters/1/members") = json!([1.0, 2]);
        }),
    ];
    let mut seen = BTreeSet::new();
    for (fact, change) in cases {
        let (p, mut r) = (doc(), doc());
        change(&mut r);
        let j = formed(&p, &r);
        let named = j.facts.named();
        let (_, holds, rule) = named.iter().find(|(n, _, _)| *n == fact).unwrap();
        assert_eq!(*holds, Some(false), "{fact}: {:?}", j.failures);
        assert!(
            j.failures.iter().any(|f| f.rule == *rule),
            "{fact}: {:?}",
            j.failures
        );
        // Every fact, in every case: false exactly when a failure of its
        // rule is listed.
        for (name, holds, rule) in named {
            assert_eq!(
                holds,
                Some(!j.failures.iter().any(|f| f.rule == rule)),
                "{fact}: {name} {:?}",
                j.failures
            );
        }
        seen.insert(fact);
    }
    // Every fact has a case.
    let all: BTreeSet<&str> = doc_facts().into_iter().collect();
    assert_eq!(seen, all);
}

fn doc_facts() -> Vec<&'static str> {
    let d = doc();
    formed(&d, &d)
        .facts
        .named()
        .iter()
        .map(|(n, _, _)| *n)
        .collect()
}

/// The largest differences are of every number compared, integers too. The
/// re-read's case: group-informed consensus scores of 0 against 1, both
/// integers, gave a largest difference of 0.
#[test]
fn the_largest_differences_count_integers() {
    let j = formed(
        &json!({"group-aware-consensus": {"10": 0}}),
        &json!({"group-aware-consensus": {"10": 1}}),
    );
    assert_eq!(
        differs(&j),
        (Rule::Exact, "group-aware-consensus.*".to_owned())
    );
    assert_eq!(j.maxima.get(Family::GroupAwareConsensus), Some(1.0));
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/group-aware-consensus/11") = json!(3);
    *at(&mut r, "/group-aware-consensus/11") = json!(5);
    assert_eq!(
        formed(&p, &r).maxima.get(Family::GroupAwareConsensus),
        Some(2.0)
    );
    // An integer against a float of a family with no bound is a difference
    // of type: no largest difference can be given for the family.
    let (mut p, mut r) = (doc(), doc());
    *at(&mut p, "/group-aware-consensus/11") = json!(1);
    *at(&mut r, "/group-aware-consensus/11") = json!(1.0);
    let j = formed(&p, &r);
    assert_eq!(differs(&j).0, Rule::Exact);
    assert_eq!(j.maxima.get(Family::GroupAwareConsensus), None);
}

// ---- the cases of the confirming read ----

/// The confirming read's case: group correlations of 2^53 and 2^53 + 1, in
/// either order, gave a largest difference of 0 and `within_bounds`: each
/// was rounded to binary64 before the difference was taken. One lossless
/// difference is both what the bound reads and what the family's largest
/// difference reports, and a bounded number that cannot be held without
/// loss, or that its family cannot hold, makes the pair not compared.
#[test]
fn a_bounded_number_is_compared_by_one_lossless_difference_or_not_at_all() {
    const CORRELATIONS: &str = "participant_info.*.group_correlations.*";
    const PROJ: &str = "proj.*.*";
    let n: u64 = 1 << 53;
    let refused = |j: &Judged, field: &str| {
        assert_eq!(
            j.verdict,
            Verdict::NotCompared {
                reason: NotCompared::OutOfRange,
                field: Some(field.to_owned())
            },
            "{:?}",
            j.failures
        );
        assert!(j.failures.is_empty(), "{:?}", j.failures);
        assert!(j.facts.named().iter().all(|(_, v, _)| v.is_none()));
        assert!(Family::ALL.iter().all(|f| j.maxima.0[f].is_none()));
        assert_eq!(j.to_value()["reason"], "out_of_range");
    };
    let correlation = |x: Value| {
        json!({"user-vote-counts": {"1": 1},
               "participant_info": {"1": {"group": null, "group_correlations": {"0": x}}}})
    };
    // The read's case, both orders.
    for (p, r) in [(n, n + 1), (n + 1, n)] {
        refused(
            &formed(&correlation(json!(p)), &correlation(json!(r))),
            CORRELATIONS,
        );
    }
    // Its control: 0 against 1 differs, by 1.
    let j = formed(&correlation(json!(0)), &correlation(json!(1)));
    assert_eq!(
        differs(&j),
        (Rule::CorrelationBound, CORRELATIONS.to_owned())
    );
    assert_eq!(j.maxima.get(Family::Correlations), Some(1.0));
    // A correlation outside [-1, 1] by more than the family's own tolerance
    // is not compared, equal or not, written as an integer or a float, on
    // either side; its ends are compared.
    for (p, r) in [
        (json!(2), json!(2)),
        (json!(1.5), json!(0.5)),
        (json!(1.0 + 2e-9), json!(1.0 + 2e-9)),
        (json!(1.0 + 2e-9), json!(1.0)),
        (json!(0.5), json!(-1.0 - 2e-9)),
    ] {
        refused(&formed(&correlation(p), &correlation(r)), CORRELATIONS);
    }
    let j = formed(&correlation(json!(1.0)), &correlation(json!(-1)));
    assert_eq!(j.maxima.get(Family::Correlations), Some(2.0));
    // One binary64 step past one is rounding, both engines write it, and
    // it is compared: against itself identical, against one within the
    // bound.
    let past = 1.000_000_000_000_000_2;
    assert_eq!(past, 1.0 + f64::EPSILON);
    let j = formed(&correlation(json!(past)), &correlation(json!(past)));
    assert_eq!(j.verdict, Verdict::Identical, "{:?}", j.failures);
    for (p, r) in [(past, 1.0), (1.0, past), (-past, -1.0), (-1.0, -past)] {
        let j = formed(&correlation(json!(p)), &correlation(json!(r)));
        assert_eq!(
            j.verdict,
            Verdict::WithinBounds,
            "{p} {r}: {:?}",
            j.failures
        );
        assert_eq!(j.maxima.get(Family::Correlations), Some(f64::EPSILON));
    }
    // The range is the tolerance past each end, and nothing that is not
    // finite. (A document cannot carry such a number: the reader refuses
    // 1e400, and `json!` writes NaN as null.)
    let (lo, hi) = Family::Correlations.range().unwrap();
    assert_eq!((lo, hi), (-1.0 - CORRELATION.abs, 1.0 + CORRELATION.abs));
    for x in [lo, hi, past, -past, 0.0] {
        assert!(Family::Correlations.can_hold(x), "{x}");
    }
    for x in [
        1.0 + 2e-9,
        -1.0 - 2e-9,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(!Family::Correlations.can_hold(x), "{x}");
        // A family with no range holds every finite value, and no other.
        assert_eq!(Family::Proj.can_hold(x), x.is_finite(), "{x}");
    }
    assert!(serde_json::from_str::<Value>("1e400").is_err());
    // An axis has no range, but an integer that is no binary64 value
    // (2^53 + 1) cannot be held exactly: not compared, either order, either
    // side, equal or not. Every integer up to 2^53 in magnitude is compared,
    // and so is a larger one that binary64 holds (2^53 + 2).
    let axis = |x: Value| json!({"proj": {"0": [x, 0]}});
    for (p, r) in [(n, n + 1), (n + 1, n), (n + 1, n + 1)] {
        refused(&formed(&axis(json!(p)), &axis(json!(r))), PROJ);
    }
    let below = -i64::try_from(n).unwrap() - 1;
    refused(&formed(&axis(json!(below)), &axis(json!(0))), PROJ);
    let j = formed(&axis(json!(n - 1)), &axis(json!(n)));
    assert_eq!(j.verdict, Verdict::WithinBounds, "{:?}", j.failures);
    assert_eq!(j.maxima.get(Family::Proj), Some(1.0));
    let j = formed(&axis(json!(n)), &axis(json!(n + 2)));
    assert_eq!(j.verdict, Verdict::WithinBounds, "{:?}", j.failures);
    assert_eq!(j.maxima.get(Family::Proj), Some(2.0));
    // A difference past what binary64 holds is not compared.
    refused(
        &formed(&axis(json!(f64::MAX)), &axis(json!(-f64::MAX))),
        PROJ,
    );
    // The bound reads the exact difference. Python's correlation -1e-30
    // against the Rust's 1e-9: the difference rounds to the bound's own value
    // but lies past it, so it fails; 1e-30 against 1e-9 lies inside it and
    // holds. The largest difference reported is the same difference, rounded.
    let tiny = 1e-30;
    assert_eq!(CORRELATION.abs + tiny, CORRELATION.abs);
    let j = formed(
        &correlation(json!(-tiny)),
        &correlation(json!(CORRELATION.abs)),
    );
    assert_eq!(
        differs(&j),
        (Rule::CorrelationBound, CORRELATIONS.to_owned())
    );
    assert_eq!(j.maxima.get(Family::Correlations), Some(CORRELATION.abs));
    let j = formed(
        &correlation(json!(tiny)),
        &correlation(json!(CORRELATION.abs)),
    );
    assert_eq!(j.verdict, Verdict::WithinBounds, "{:?}", j.failures);
    assert_eq!(j.maxima.get(Family::Correlations), Some(CORRELATION.abs));
    // The difference itself: exact, or none.
    let d = Difference::of(CORRELATION.abs, -tiny).unwrap();
    assert_eq!((d.rounded, d.error), (CORRELATION.abs, tiny));
    assert_eq!(Difference::of(f64::MAX, -f64::MAX), None);
    assert_eq!(Difference::of(f64::NAN, 0.0), None);
    assert!(!CORRELATION.holds(CORRELATION.abs, -tiny));
    assert!(CORRELATION.holds(CORRELATION.abs, tiny));
}

/// The confirming read's case: one malformed id in the Rust's
/// `consensus.disagree` (`11.0` for `11`) made `consensus_agree` false too,
/// with a `consensus.agree` failure listed, though that list was the same
/// on both sides. Each list is read and judged on its own.
#[test]
fn each_consensus_list_is_read_and_judged_on_its_own() {
    type Change<'a> = &'a dyn Fn(&mut Value);
    let cases: [(&str, Rule, Rule, Change); 4] = [
        (
            "the read's case",
            Rule::ConsensusDisagree,
            Rule::ConsensusAgree,
            &|r: &mut Value| *at(r, "/consensus/disagree/0/tid") = json!(11.0),
        ),
        (
            "an agree id as a float",
            Rule::ConsensusAgree,
            Rule::ConsensusDisagree,
            &|r: &mut Value| *at(r, "/consensus/agree/1/tid") = json!(12.0),
        ),
        (
            "a disagree list that is no list",
            Rule::ConsensusDisagree,
            Rule::ConsensusAgree,
            &|r: &mut Value| *at(r, "/consensus/disagree") = json!("none"),
        ),
        (
            "an agree entry with no id",
            Rule::ConsensusAgree,
            Rule::ConsensusDisagree,
            &|r: &mut Value| {
                at(r, "/consensus/agree/0")
                    .as_object_mut()
                    .unwrap()
                    .remove("tid");
            },
        ),
    ];
    for (name, broken, kept, change) in cases {
        let (p, mut r) = (doc(), doc());
        change(&mut r);
        let j = formed(&p, &r);
        let named = j.facts.named();
        let fact = |rule: Rule| named.iter().find(|(_, _, r)| *r == rule).unwrap().1;
        assert_eq!(fact(broken), Some(false), "{name}: {:?}", j.failures);
        assert_eq!(fact(kept), Some(true), "{name}: {:?}", j.failures);
        assert!(
            !j.failures.iter().any(|f| f.rule == kept),
            "{name}: {:?}",
            j.failures
        );
        assert!(matches!(j.verdict, Verdict::Differs { .. }), "{name}");
    }
}
