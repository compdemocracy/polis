#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use polis_pca_kmeans::axis::{emit_axis, emit_point};
use polis_pca_kmeans::kmeans::{KmeansInput, kmeans_update, vote_counts_before_moderation};
use polis_pca_kmeans::repness::repness;
use polis_pca_kmeans::state::cold_kmeans;
use polis_pca_kmeans::{Order, Vote, VoteChoice, fold, pca, project};
use serde_json::json;

/// Ids no other number in a line can be taken for.
pub const FIRST_PID: i32 = 700_001;
pub const FIRST_TID: i32 = 800_001;
pub const ZID: i32 = 900_001;
pub const PARTICIPANTS: i32 = 24;
pub const COMMENTS: i32 = 12;

/// Twenty-four participants in two camps voting on twelve comments: the
/// first half of the comments divide the camps, the rest most agree with.
fn votes() -> Vec<Vote> {
    let mut out = Vec::new();
    for c in 0..COMMENTS {
        for p in 0..PARTICIPANTS {
            if (p * 5 + c * 3) % 7 == 0 {
                continue;
            }
            let one_camp = p % 2 == 0;
            let choice = if (p + c) % 11 == 0 {
                VoteChoice::Pass
            } else if c >= COMMENTS / 2 || one_camp == (c % 2 == 0) {
                VoteChoice::Agree
            } else {
                VoteChoice::Disagree
            };
            out.push(Vote {
                pid: Pid(FIRST_PID + p),
                tid: Tid(FIRST_TID + c),
                choice,
                created: 1_000 + i64::from(c * PARTICIPANTS + p),
            });
        }
    }
    out
}

/// One update the library computed from those votes.
pub fn outputs() -> (PcaOutput, KmeansOutput, Repness) {
    let (votes, held) = (votes(), BTreeSet::new());
    let matrix = fold(&Order::default(), &votes, &held);
    let p = pca(&matrix, &[]);
    let proj: Vec<(Pid, Point)> = matrix
        .rows()
        .iter()
        .copied()
        .zip(project(&matrix, &p))
        .collect();
    let counts = vote_counts_before_moderation(matrix.rows(), &votes);
    let km = kmeans_update(
        &KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        },
        &cold_kmeans().state,
    );
    let groups = unfold_groups(&km.group_clusters, &km.state.base_clusters).unwrap();
    let rep = repness(&matrix, &groups, &held).unwrap();
    let pca = PcaOutput {
        pca: p,
        order: matrix.into_order(),
    };
    (pca, km, rep)
}

/// The document the Python engine writes for that update: the served shape,
/// its centres through the library's axis function.
pub fn document() -> Value {
    let (pca, km, rep) = outputs();
    let base = &km.state.base_clusters;
    let served = rep.to_document();
    json!({
        "mod-out": null,
        "meta-tids": [],
        "tids": pca.order.cols.iter().map(|t| t.0).collect::<Vec<_>>(),
        "in-conv": pca.order.rows.iter().filter(|p| km.state.in_conv.contains(p))
            .map(|p| p.0).collect::<Vec<_>>(),
        "pca": {
            "center": pca.pca.center.iter().map(|x| emit_axis(*x)).collect::<Vec<_>>(),
            "comps": pca.pca.comps,
        },
        "base-clusters": {
            "id": base.iter().map(|c| c.id).collect::<Vec<_>>(),
            "members": base.iter()
                .map(|c| c.members.iter().map(|p| p.0).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "x": base.iter().map(|c| emit_axis(c.center[0])).collect::<Vec<_>>(),
            "y": base.iter().map(|c| emit_axis(c.center[1])).collect::<Vec<_>>(),
            "count": base.iter().map(|c| c.members.len()).collect::<Vec<_>>(),
        },
        "group-clusters": km.group_clusters.iter().map(|g| json!({
            "id": g.id, "members": g.members, "center": emit_point(g.center),
        })).collect::<Vec<_>>(),
        "repness": served["repness"],
        "consensus": served["consensus"],
    })
}

pub fn capture(document: &Value) -> Capture {
    Capture::from_row(
        ZID,
        "prod",
        41,
        1_700_000_000_000,
        1,
        None,
        &document.to_string(),
    )
    .unwrap()
}

fn compared(document: &Value) -> Compared {
    let (pca, km, rep) = outputs();
    let rust = RustUpdate::new(pca, km, rep).unwrap();
    let python = PythonUpdate::of(&capture(document)).unwrap();
    compare(&rust, &python)
}

fn differing(document: &Value) -> Vec<&'static str> {
    compared(document)
        .differing()
        .iter()
        .map(|f| f.name())
        .collect()
}

/// Moves the last base cluster of the document's first group into its
/// second, the centres as they were.
pub fn move_a_base_cluster(document: &mut Value) {
    let moved = document["group-clusters"][0]["members"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    document["group-clusters"][1]["members"]
        .as_array_mut()
        .unwrap()
        .push(moved);
}

#[test]
fn the_engines_own_document_of_the_same_update_agrees() {
    let c = compared(&document());
    assert!(c.differing().is_empty(), "{:?}", c.differing());
    assert_eq!(c.outcomes.len(), Field::ALL.len());
    assert!(c.k_rust.is_some_and(|k| k >= 2));
    assert_eq!(c.k_rust, c.k_python);
    assert_eq!(
        (
            c.in_another_group,
            c.in_another_base_cluster,
            c.in_one_in_conv_only
        ),
        (0, 0, 0)
    );
    // Every float field had something to compare, and it was exact.
    for f in Field::ALL {
        let o = c.outcomes[&f];
        assert_eq!(o.max_diff, f.is_float().then_some(0.0), "{}", f.name());
    }
}

#[test]
fn clusters_are_matched_by_their_participants_never_by_id() {
    let mut d = document();
    // Every base cluster under another id.
    for id in d["base-clusters"]["id"].as_array_mut().unwrap() {
        *id = json!(id.as_i64().unwrap() + 50);
    }
    for g in d["group-clusters"].as_array_mut().unwrap() {
        for m in g["members"].as_array_mut().unwrap() {
            *m = json!(m.as_i64().unwrap() + 50);
        }
    }
    // The first two groups' ids, and the lists under them, exchanged.
    let groups = d["group-clusters"].as_array_mut().unwrap();
    groups.swap(0, 1);
    groups[0]["id"] = json!(0);
    groups[1]["id"] = json!(1);
    let lists = d["repness"].as_object_mut().unwrap();
    let (zero, one) = (lists["0"].clone(), lists["1"].clone());
    assert_ne!(zero, one);
    lists.insert("0".into(), one);
    lists.insert("1".into(), zero);
    assert_eq!(differing(&d), Vec::<&str>::new());
}

#[test]
fn the_pca_is_matched_by_comment_so_another_column_order_differs_in_the_order_alone() {
    let mut d = document();
    d["tids"].as_array_mut().unwrap().swap(0, 3);
    d["pca"]["center"].as_array_mut().unwrap().swap(0, 3);
    for comp in d["pca"]["comps"].as_array_mut().unwrap() {
        comp.as_array_mut().unwrap().swap(0, 3);
    }
    assert_eq!(differing(&d), ["column_order"]);
    // The order alone, the arrays as they were, is a wrong centre too.
    let mut d = document();
    d["tids"].as_array_mut().unwrap().swap(0, 1);
    assert_eq!(differing(&d), ["column_order", "pca_center", "pca_comps"]);
}

#[test]
fn each_changed_part_of_a_document_names_its_field() {
    let change = |f: fn(&mut Value)| {
        let mut d = document();
        f(&mut d);
        differing(&d)
    };
    fn add(v: &mut Value, by: f64) {
        *v = json!(v.as_f64().unwrap() + by);
    }
    assert_eq!(
        change(|d| add(&mut d["pca"]["center"][2], 0.3)),
        ["pca_center"]
    );
    assert_eq!(
        change(|d| add(&mut d["pca"]["comps"][1][2], 0.3)),
        ["pca_comps"]
    );
    assert_eq!(
        change(|d| add(&mut d["base-clusters"]["y"][0], 0.3)),
        ["base_centers"]
    );
    assert_eq!(
        change(|d| add(&mut d["group-clusters"][0]["center"][1], 0.3)),
        ["group_centers"]
    );
    assert_eq!(
        change(|d| d["in-conv"].as_array_mut().unwrap().swap(0, 1)),
        ["row_order"]
    );
    assert_eq!(
        change(|d| {
            d["repness"]["0"][0]["repful-for"] =
                json!(if d["repness"]["0"][0]["repful-for"] == "agree" {
                    "disagree"
                } else {
                    "agree"
                })
        }),
        ["repness"]
    );
    assert_eq!(
        change(|d| add(&mut d["repness"]["0"][0]["p-test"], 1.0)),
        ["repness_stats"]
    );
    // A count is discrete: one more vote is a difference, however small.
    assert_eq!(
        change(|d| {
            let n = d["repness"]["0"][0]["n-trials"].as_u64().unwrap();
            d["repness"]["0"][0]["n-trials"] = json!(n + 1);
        }),
        ["repness"]
    );
    assert_eq!(
        change(|d| {
            d["consensus"]["agree"]
                .as_array_mut()
                .unwrap()
                .pop()
                .unwrap();
        }),
        ["consensus"]
    );
    assert_eq!(
        change(|d| add(&mut d["consensus"]["agree"][0]["p-success"], 0.2)),
        ["consensus_stats"]
    );
    // A participant in one more group: the groups, and the lists that belong
    // to groups with no counterpart.
    assert_eq!(change(move_a_base_cluster), ["groups", "repness"]);
    let mut d = document();
    move_a_base_cluster(&mut d);
    let c = compared(&d);
    assert_eq!((c.in_another_group, c.in_another_base_cluster), (1, 0));
    // A document with one group fewer.
    let mut d = document();
    let gone = d["group-clusters"].as_array_mut().unwrap().pop().unwrap();
    let key = gone["id"].to_string();
    d["repness"].as_object_mut().unwrap().remove(&key);
    let c = compared(&d);
    assert_eq!(c.k_python.map(|k| k + 1), c.k_rust);
    assert!(c.differing().contains(&Field::K));
}

#[test]
fn a_difference_is_held_to_the_retirement_comparers_tolerance() {
    let take = |rust: f64, python: f64| {
        let mut f = Floats::new();
        f.take(rust, python);
        f.0
    };
    assert!(take(1.0099, 1.0).equal);
    assert!(!take(1.0101, 1.0).equal);
    assert!(take(9e-7, 0.0).equal);
    assert!(!take(2e-6, 0.0).equal);
    // Of the Python value, on either side of it.
    assert!(take(99.01, 100.0).equal);
    assert!(!take(98.9, 100.0).equal);
    // By value, never by bits: jsonb keeps no negative zero.
    assert_eq!(
        take(-0.0, 0.0),
        Outcome {
            equal: true,
            max_diff: Some(0.0)
        }
    );
    // No value that is not a number is let through.
    assert!(!take(f64::NAN, 0.5).equal);
    assert!(!take(f64::INFINITY, 0.5).equal);
    // The opposite sign is a difference, not an allowance.
    assert!(!take(-0.5, 0.5).equal);
}

#[test]
fn participants_placed_differently_are_counted_over_the_best_pairs() {
    let c = |sets: &[&[i32]]| -> Clusters {
        sets.iter()
            .map(|s| (s.iter().copied().map(Pid).collect(), [0.0, 0.0]))
            .collect()
    };
    let one = c(&[&[1, 2, 3], &[4, 5, 6]]);
    assert_eq!(placed_differently(&one, &one), 0);
    assert_eq!(placed_differently(&one, &c(&[&[1, 2], &[3, 4, 5, 6]])), 1);
    // A cluster split in two: the smaller half is placed differently.
    assert_eq!(
        placed_differently(&one, &c(&[&[1, 2, 3], &[4], &[5, 6]])),
        1
    );
    // Someone only one engine clustered, and nothing on one side.
    assert_eq!(
        placed_differently(&one, &c(&[&[1, 2, 3], &[4, 5, 6, 7]])),
        1
    );
    assert_eq!(placed_differently(&one, &c(&[])), 6);
}

#[test]
fn consensus_entries_of_exactly_equal_rank_in_another_order_are_a_named_tie() {
    let entry = |tid: i32, n: u64| ConsensusEntry {
        tid: Tid(tid),
        n_success: n,
        n_trials: 10,
        p_success: n as f64 / 10.0,
        p_test: 2.0,
    };
    let list = |agree: Vec<ConsensusEntry>| Consensus {
        agree,
        disagree: vec![],
    };
    let mine = list(vec![entry(1, 9), entry(2, 8), entry(3, 8)]);
    let (equal, tie, stats) = compare_consensus(&mine, &mine);
    assert!(equal && !tie && stats.equal);
    let swapped = list(vec![entry(1, 9), entry(3, 8), entry(2, 8)]);
    let (equal, tie, _) = compare_consensus(&mine, &swapped);
    assert!(!equal && tie);
    let wrong = list(vec![entry(2, 8), entry(1, 9), entry(3, 8)]);
    let (equal, tie, _) = compare_consensus(&mine, &wrong);
    assert!(!equal && !tie);
    let short = list(vec![entry(1, 9), entry(2, 8)]);
    let (equal, tie, _) = compare_consensus(&mine, &short);
    assert!(!equal && !tie);
}

#[test]
fn a_document_of_another_shape_is_unreadable() {
    let refused = |f: fn(&mut Value)| {
        let mut d = document();
        f(&mut d);
        assert!(PythonUpdate::of(&capture(&d)).is_err(), "{d}");
    };
    refused(|d| d["repness"] = json!(7));
    refused(|d| d["repness"] = json!({"not a group": []}));
    refused(|d| d["repness"]["0"][0]["repful-for"] = json!("pass"));
    refused(|d| d["repness"]["0"][0]["p-test"] = json!(null));
    refused(|d| d["consensus"] = json!([]));
    refused(|d| d["consensus"]["agree"] = json!(3));
    refused(|d| d["pca"]["center"] = json!([1.0]));
    refused(|d| d["tids"] = json!(null));
    refused(|d| d["group-clusters"][0]["members"] = json!([12_345]));
    // Nothing computed yet is readable: no lists.
    let mut d = document();
    d["repness"] = json!(null);
    d["consensus"] = json!(null);
    assert!(PythonUpdate::of(&capture(&d)).is_ok());
}

/// The module's table, written out: which fields each reason covers by
/// itself. A field in no row is never excused by a reason alone.
#[test]
fn each_reason_covers_the_fields_of_the_table_and_no_other() {
    let seed = vec![
        "pca_comps",
        "base_clusters",
        "base_centers",
        "k",
        "groups",
        "group_centers",
    ];
    let table: [(Reason, Vec<&str>); 8] = [
        (Reason::Seeded, seed.clone()),
        (Reason::ReseededRebuilt, seed.clone()),
        (Reason::ReseededParted, seed),
        (
            Reason::RowOrder,
            vec!["row_order", "base_clusters", "k", "groups"],
        ),
        (
            Reason::SkippedUpdates,
            vec![
                "column_order",
                "row_order",
                "in_conv",
                "pca_comps",
                "base_clusters",
                "base_centers",
                "k",
                "groups",
                "group_centers",
            ],
        ),
        (Reason::SkippedSinceSeed, vec!["column_order", "in_conv"]),
        (
            Reason::RestartSmallConversation,
            vec!["in_conv", "base_clusters"],
        ),
        (Reason::ConsensusTie, vec!["consensus"]),
    ];
    assert_eq!(table.len(), Reason::ALL.len());
    for (reason, covered) in table {
        for field in Field::ALL {
            let left = unexplained(&BTreeSet::from([field]), &BTreeSet::from([reason]));
            assert_eq!(
                left.is_empty(),
                covered.contains(&field.name()),
                "{} and {}",
                reason.name(),
                field.name()
            );
        }
    }
}

#[test]
fn a_difference_is_explained_through_the_fields_it_is_computed_from() {
    let left = |differing: &[Field], reasons: &[Reason]| -> Vec<Field> {
        unexplained(
            &differing.iter().copied().collect(),
            &reasons.iter().copied().collect(),
        )
        .into_iter()
        .collect()
    };
    use Field::{BaseClusters, ColumnOrder, Groups, InConv, K, Repness, RepnessStats};
    // The representativeness follows the groups it is computed from, and is
    // never excused when they are equal.
    assert_eq!(left(&[Groups, Repness], &[Reason::Seeded]), []);
    assert_eq!(left(&[Repness], &[Reason::Seeded]), [Repness]);
    assert_eq!(left(&[Groups, Repness], &[]), [Groups, Repness]);
    // A lasting effect of an update passed over carries down the whole path;
    // without it the groups are held to Python's.
    let after_a_skip = [InConv, BaseClusters, K, Groups, Repness, RepnessStats];
    assert_eq!(left(&after_a_skip, &[Reason::SkippedSinceSeed]), []);
    assert_eq!(left(&[Groups], &[Reason::SkippedSinceSeed]), [Groups]);
    assert_eq!(
        left(&[ColumnOrder, Repness], &[Reason::SkippedSinceSeed]),
        []
    );
    // What no reason explains, with every reason but the tie holding.
    let all: Vec<Reason> = Reason::ALL
        .into_iter()
        .filter(|r| *r != Reason::ConsensusTie)
        .collect();
    let never = [
        Field::Comments,
        Field::PcaCenter,
        Field::Consensus,
        Field::ConsensusStats,
    ];
    assert_eq!(left(&Field::ALL, &all), never);
}
