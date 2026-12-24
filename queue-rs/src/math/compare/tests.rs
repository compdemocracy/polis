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
    document_of(&pca, &km, &rep)
}

fn document_of(pca: &PcaOutput, km: &KmeansOutput, rep: &Repness) -> Value {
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

/// The document as if its first base cluster's participants were not in
/// conversation: out of the list, the base clusters and the groups.
pub fn leave_a_participant_out(document: &mut Value) {
    let base = &mut document["base-clusters"];
    let gone = base["members"][0].as_array().unwrap().clone();
    let id = base["id"][0].clone();
    for key in ["id", "members", "x", "y", "count"] {
        base[key].as_array_mut().unwrap().remove(0);
    }
    let keep = |list: &mut Value, gone: &[Value]| {
        list.as_array_mut().unwrap().retain(|p| !gone.contains(p));
    };
    keep(&mut document["in-conv"], &gone);
    for g in document["group-clusters"].as_array_mut().unwrap() {
        keep(&mut g["members"], std::slice::from_ref(&id));
    }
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
        assert_eq!(o.max_diff, f.tolerance().map(|_| 0.0), "{}", f.name());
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

/// A relative error of every value of one float field, through the whole
/// comparison: the geometry is held to 1%, what is counted to 0.01%.
#[test]
fn what_is_counted_is_held_to_a_hundredth_of_a_percent_and_the_geometry_to_one() {
    fn scale(v: &mut Value, by: f64) {
        match v {
            Value::Array(list) => list.iter_mut().for_each(|x| scale(x, by)),
            _ => *v = json!(v.as_f64().unwrap() * by),
        }
    }
    fn entries(v: &mut Value, by: f64, names: &[&str]) {
        for list in v.as_object_mut().unwrap().values_mut() {
            for entry in list.as_array_mut().unwrap() {
                names.iter().for_each(|n| scale(&mut entry[*n], by));
            }
        }
    }
    type Change = fn(&mut Value, f64);
    let fields: [(&str, Change, f64); 6] = [
        (
            "pca_center",
            |d, by| scale(&mut d["pca"]["center"], by),
            1e-4,
        ),
        (
            "repness_stats",
            |d, by| {
                let stats = ["p-success", "p-test", "repness", "repness-test"];
                entries(&mut d["repness"], by, &stats);
            },
            1e-4,
        ),
        (
            "consensus_stats",
            |d, by| entries(&mut d["consensus"], by, &["p-success", "p-test"]),
            1e-4,
        ),
        ("pca_comps", |d, by| scale(&mut d["pca"]["comps"], by), 1e-2),
        (
            "base_centers",
            |d, by| {
                scale(&mut d["base-clusters"]["x"], by);
                scale(&mut d["base-clusters"]["y"], by);
            },
            1e-2,
        ),
        (
            "group_centers",
            |d, by| {
                for g in d["group-clusters"].as_array_mut().unwrap() {
                    scale(&mut g["center"], by);
                }
            },
            1e-2,
        ),
    ];
    for (name, change, rel) in fields {
        for (error, expected) in [(0.9 * rel, vec![]), (1.2 * rel, vec![name])] {
            let mut d = document();
            change(&mut d, 1.0 + error);
            assert_eq!(differing(&d), expected, "{name} {error}");
        }
        let field = Field::ALL.into_iter().find(|f| f.name() == name).unwrap();
        assert_eq!(field.tolerance().map(|t| (t.abs, t.rel)), Some((1e-6, rel)));
    }
}

#[test]
fn a_difference_is_held_to_the_retirement_comparers_tolerance() {
    let take = |rust: f64, python: f64| {
        let mut f = Floats::new(GEOMETRY);
        f.take(rust, python);
        f.outcome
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
fn another_comment_or_other_counts_in_the_consensus_is_never_a_tie() {
    let entry = |tid: i32, n: u64| ConsensusEntry {
        tid: Tid(tid),
        n_success: n,
        n_trials: 10,
        p_success: n as f64 / 10.0,
        p_test: 2.0,
    };
    let tie = |mine: Vec<ConsensusEntry>, theirs: Vec<ConsensusEntry>| {
        let of = |agree| Consensus {
            agree,
            disagree: vec![],
        };
        let (equal, tie, _) = compare_consensus(&of(mine), &of(theirs));
        assert!(!equal);
        tie
    };
    let mine = || vec![entry(1, 9), entry(2, 8), entry(3, 8)];
    assert!(tie(mine(), vec![entry(1, 9), entry(3, 8), entry(2, 8)]));
    // The last one is a comment Rust does not list, with the same numbers.
    assert!(!tie(mine(), vec![entry(1, 9), entry(2, 8), entry(4, 8)]));
    // The same comments and the same ranks in the same places, but each has
    // the other's counts.
    assert!(!tie(mine(), vec![entry(2, 9), entry(1, 8), entry(3, 8)]));
    // One comment twice.
    assert!(!tie(mine(), vec![entry(1, 9), entry(2, 8), entry(2, 8)]));
}

/// A column order changes a representativeness list only among comments of
/// exactly equal rank: the fixture's first group is given such a pair, and the
/// document then has one of them in the other's place, or something else.
#[test]
fn another_column_order_explains_the_representativeness_only_among_equal_ranks() {
    let (pca, km, mut rep) = outputs();
    let (gid, list) = {
        let (gid, list) = &mut rep.group_repness[0];
        assert!(list.len() >= 3, "{list:?}");
        // The second and third entries: equal in everything but the comment.
        // A further comment no list has is their equal too.
        let mut twin = list[1];
        twin.stats.tid = list[2].stats.tid;
        list[2] = twin;
        (*gid, list.clone())
    };
    let outside = pca
        .order
        .cols
        .iter()
        .copied()
        .filter(|t| list.iter().all(|e| e.stats.tid != *t))
        .collect::<Vec<_>>();
    let metric = list[1].stats.metric();
    for row in rep.comment_repness.as_mut().unwrap() {
        if row.gid == gid && [list[2].stats.tid, outside[0]].contains(&row.tid) {
            row.repness = metric;
        }
    }
    let order = |d: &mut Value| {
        d["tids"].as_array_mut().unwrap().swap(0, 3);
        d["pca"]["center"].as_array_mut().unwrap().swap(0, 3);
        for comp in d["pca"]["comps"].as_array_mut().unwrap() {
            comp.as_array_mut().unwrap().swap(0, 3);
        }
    };
    let key = gid.to_string();
    let left = |change: &dyn Fn(&mut Value)| -> (bool, Vec<Field>) {
        let mut d = document_of(&pca, &km, &rep);
        order(&mut d);
        change(&mut d["repness"][&key]);
        let rust = RustUpdate::new(pca.clone(), km.clone(), rep.clone()).unwrap();
        let c = compare(&rust, &PythonUpdate::of(&capture(&d)).unwrap());
        assert!(c.differing().contains(&Field::ColumnOrder));
        let skip = Reason::SkippedSinceSeed;
        let held = Held::from([(skip, skip.covers(Chain::Pca, false))]);
        let left = unexplained(&c.differing(), &held, c.repness_tie);
        (c.repness_tie, left.into_iter().collect())
    };
    assert_eq!(left(&|_| {}), (false, vec![]), "equal lists are no tie");
    // The two exchanged, and the last of them another comment of their rank.
    let swap = |l: &mut Value| l.as_array_mut().unwrap().swap(1, 2);
    assert_eq!(left(&swap), (true, vec![]));
    let other = |l: &mut Value| l[2]["tid"] = json!(outside[0].0);
    assert_eq!(left(&other), (true, vec![]));

    let never = (false, vec![Field::Repness]);
    // A comment Rust ranks otherwise, with the numbers of the one it replaces.
    assert_eq!(left(&|l| l[2]["tid"] = json!(outside[1].0)), never);
    // An entry on the wrong side, with four votes too many.
    let wrong = |l: &mut Value| {
        let side = if l[1]["repful-for"] == "agree" {
            "disagree"
        } else {
            "agree"
        };
        l[1]["repful-for"] = json!(side);
        l[1]["n-trials"] = json!(l[1]["n-trials"].as_u64().unwrap() + 4);
    };
    assert_eq!(left(&wrong), never);
    // A true tie does not hide it.
    let both = |l: &mut Value| {
        swap(l);
        l[0]["n-success"] = json!(l[0]["n-success"].as_u64().unwrap() + 1);
    };
    assert_eq!(left(&both), never);
    // A shorter list.
    assert_eq!(left(&|l| drop(l.as_array_mut().unwrap().pop())), never);
}

#[test]
fn nothing_to_compare_is_neither_equal_nor_not() {
    let of = |equal, max_diff| Outcome { equal, max_diff };
    assert_eq!(of(true, None).said(Field::BaseCenters), None);
    assert_eq!(of(true, Some(0.0)).said(Field::BaseCenters), Some(true));
    // One engine alone has a value: that was seen.
    assert_eq!(of(false, None).said(Field::BaseCenters), Some(false));
    assert_eq!(of(true, None).said(Field::Groups), Some(true));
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
/// itself, by the chain whose facts give it, with the in-conversation set able
/// to move and not. A field in no row is never excused by a reason alone.
#[test]
fn each_reason_covers_the_fields_of_the_table_and_no_other() {
    use Field::{
        BaseCenters, BaseClusters, ColumnOrder, Consensus, GroupCenters, Groups, InConv, K,
        PcaComps, RowOrder,
    };
    let kmeans = [BaseClusters, BaseCenters, K, Groups, GroupCenters];
    let and = |more: &[Field]| -> Vec<Field> { kmeans.iter().chain(more).copied().collect() };
    let seed = (and(&[PcaComps]), and(&[]));
    // The reason; by the PCA chain; by the k-means chain; and what each adds
    // while the in-conversation set can move.
    type Row = (Reason, (Vec<Field>, Vec<Field>), bool);
    let table: [Row; 12] = [
        (Reason::Seeded, seed.clone(), false),
        (Reason::ReseededRebuilt, seed.clone(), false),
        (Reason::ReseededParted, seed, false),
        (
            Reason::RowOrder,
            (vec![RowOrder, BaseClusters, K, Groups], vec![]),
            false,
        ),
        (
            Reason::SkippedUpdates,
            (and(&[ColumnOrder, RowOrder, PcaComps]), and(&[])),
            true,
        ),
        (Reason::SkippedSinceSeed, (vec![ColumnOrder], vec![]), true),
        (
            Reason::RestartSmallConversation,
            (vec![], vec![InConv, BaseClusters]),
            false,
        ),
        (
            Reason::ConsensusTie,
            (vec![Consensus], vec![Consensus]),
            false,
        ),
        (
            Reason::HistoryIncomplete,
            (
                and(&[ColumnOrder, RowOrder, PcaComps, InConv]),
                and(&[InConv]),
            ),
            false,
        ),
        (
            Reason::AlternativesUnseeded,
            (vec![], vec![K, Groups, GroupCenters]),
            false,
        ),
        (
            Reason::GapNotFound,
            (vec![], vec![K, Groups, GroupCenters]),
            false,
        ),
        (
            Reason::OtherCode,
            (vec![], vec![K, Groups, GroupCenters]),
            false,
        ),
    ];
    assert_eq!(table.len(), Reason::ALL.len());
    for (reason, (by_pca, by_kmeans), moves) in table {
        for (chain, fields) in [(Chain::Pca, by_pca), (Chain::Kmeans, by_kmeans)] {
            for can_move in [false, true] {
                let mut expected: BTreeSet<Field> = fields.iter().copied().collect();
                if moves && can_move {
                    expected.insert(InConv);
                }
                let covered = reason.covers(chain, can_move);
                assert_eq!(covered, expected, "{} {chain:?} {can_move}", reason.name());
                let held = Held::from([(reason, covered)]);
                for field in Field::ALL {
                    let left = unexplained(&BTreeSet::from([field]), &held, true);
                    assert_eq!(left.is_empty(), expected.contains(&field));
                }
            }
        }
    }
}

#[test]
fn the_in_conversation_set_can_move_only_while_the_conversation_is_small() {
    // Fewer than 7 comments or fewer than 15 in conversation at the chain's
    // first update.
    assert!(in_conv_can_move(Some(6), Some(400)));
    assert!(in_conv_can_move(Some(700), Some(14)));
    assert!(!in_conv_can_move(Some(7), Some(15)));
    // A fact that is not there excuses nothing.
    assert!(!in_conv_can_move(None, None));
    assert!(in_conv_can_move(None, Some(3)));
}

#[test]
fn a_difference_is_explained_through_the_fields_it_is_computed_from() {
    let left = |differing: &[Field], reasons: &[Reason], can_move: bool| -> Vec<Field> {
        let held: Held = reasons
            .iter()
            .map(|r| {
                let mut fields = r.covers(Chain::Pca, can_move);
                fields.extend(r.covers(Chain::Kmeans, can_move));
                (*r, fields)
            })
            .collect();
        unexplained(&differing.iter().copied().collect(), &held, false)
            .into_iter()
            .collect()
    };
    use Field::{BaseClusters, ColumnOrder, Groups, InConv, K, Repness, RepnessStats};
    // The representativeness follows the groups it is computed from, and is
    // never excused when they are equal.
    assert_eq!(left(&[Groups, Repness], &[Reason::Seeded], false), []);
    assert_eq!(left(&[Repness], &[Reason::Seeded], false), [Repness]);
    assert_eq!(left(&[Groups, Repness], &[], false), [Groups, Repness]);
    // A lasting effect of an update passed over carries down the whole path
    // in a small conversation; without it the groups are held to Python's,
    // and in a larger one the set itself is.
    let after_a_skip = [InConv, BaseClusters, K, Groups, Repness, RepnessStats];
    let skip = [Reason::SkippedSinceSeed];
    assert_eq!(left(&after_a_skip, &skip, true), []);
    assert_eq!(left(&after_a_skip, &skip, false), after_a_skip);
    assert_eq!(left(&[Groups], &skip, true), [Groups]);
    // The column order explains itself and no list that is more than a tie.
    assert_eq!(left(&[ColumnOrder, Repness], &skip, true), [Repness]);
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
    assert_eq!(left(&Field::ALL, &all, true), never);
}

#[test]
fn document_k_counts_distinct_groups_not_max_id_plus_one() {
    let group = |id: i64| GroupCluster {
        id,
        members: vec![0],
        center: [0.0, 0.0],
    };
    assert_eq!(document_k(&[]), None);
    assert_eq!(document_k(&[group(0), group(1)]), Some(2));
    assert_eq!(document_k(&[group(1), group(2)]), Some(2));
    assert_eq!(document_k(&[group(5)]), Some(1));
    assert_eq!(document_k(&[group(5), group(6)]), Some(2));
    assert_eq!(document_k(&[group(1), group(1), group(2)]), Some(2));
}

#[test]
fn lineage_group_ids_in_python_document_do_not_cause_a_k_difference() {
    let base = document();
    let n = base["group-clusters"].as_array().unwrap().len();
    assert!(n >= 2);
    for shift in [1_i64, 5] {
        let mut d = base.clone();
        let mut shifted_repness = Map::new();
        let old_repness = d["repness"].as_object().unwrap().clone();
        for g in d["group-clusters"].as_array_mut().unwrap() {
            let old_id = g["id"].as_i64().unwrap();
            let new_id = old_id + shift;
            g["id"] = json!(new_id);
            if let Some(entries) = old_repness.get(&old_id.to_string()) {
                shifted_repness.insert(new_id.to_string(), entries.clone());
            }
        }
        d["repness"] = Value::Object(shifted_repness);
        let c = compared(&d);
        assert_eq!(c.k_rust, Some(n), "shift={shift}");
        assert_eq!(c.k_python, Some(n), "shift={shift}");
        assert_eq!(differing(&d), Vec::<&str>::new(), "shift={shift}");
    }
}
