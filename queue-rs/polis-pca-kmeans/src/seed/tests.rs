#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;

use super::*;
use crate::axis::emit_axis;
use crate::kmeans::{KmeansInput, kmeans_update, vote_counts_before_moderation};
use crate::{Vote, VoteChoice, fold, pca, project};

/// A served document of a small conversation, written by hand in the
/// Python engine's shape: two comments, three participants in two base
/// clusters, one group per base cluster.
fn document() -> Value {
    json!({
        "tids": [5, 7],
        "pca": {
            "center": [emit_axis(0.75), emit_axis(-0.25)],
            "comps": [[0.6, 0.8], [0.8, -0.6]],
            "comment-projection": [[1.0, 2.0], [3.0, 4.0]],
        },
        "in-conv": [1, 2, 3],
        "base-clusters": {
            "id": [0, 4],
            "members": [[2, 1], [3]],
            "x": [emit_axis(1.5), emit_axis(-2.0)],
            "y": [emit_axis(0.5), emit_axis(0.0)],
            "count": [2, 1],
        },
        "group-clusters": [
            {"id": 0, "members": [0], "center": [emit_axis(1.5), emit_axis(0.5)]},
            {"id": 1, "members": [4], "center": [emit_axis(-2.0), emit_axis(0.0)]},
        ],
        "n": 3,
    })
}

#[test]
fn the_seed_restores_every_centre_and_keeps_the_components_as_stored() {
    let seed = seed_from_document(&document()).unwrap();
    assert_eq!(seed.pca.order.rows, vec![Pid(1), Pid(2), Pid(3)]);
    assert_eq!(seed.pca.order.cols, vec![Tid(5), Tid(7)]);
    assert_eq!(seed.pca.pca.center, vec![0.75, -0.25]);
    assert_eq!(seed.pca.pca.comps, vec![vec![0.6, 0.8], vec![0.8, -0.6]]);
    let s = &seed.kmeans.state;
    assert_eq!(s.in_conv, [Pid(1), Pid(2), Pid(3)].into_iter().collect());
    assert_eq!(s.base_clusters.len(), 2);
    assert_eq!(
        s.base_clusters[0].members,
        vec![Pid(2), Pid(1)],
        "member order kept"
    );
    assert_eq!(s.base_clusters[0].center, [1.5, 0.5]);
    assert_eq!(s.base_clusters[1].center, [-2.0, 0.0]);
    assert_eq!(s.base_clusters[1].center[1].to_bits(), 0.0_f64.to_bits());
    assert_eq!(seed.kmeans.chosen_k, Some(2));
    assert_eq!(
        s.group_clusterings.keys().copied().collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(seed.kmeans.group_clusters, s.group_clusterings[&2]);
    assert_eq!(seed.kmeans.group_clusters[1].center, [-2.0, 0.0]);
    assert_eq!(
        s.smoother,
        SmootherState {
            last_k: Some(2),
            last_k_count: 1,
            smoothed_k: Some(2)
        }
    );
    assert!(seed.kmeans.silhouettes.is_empty());
}

#[test]
fn the_seed_is_stored_and_read_back_as_itself() {
    let seed = seed_from_document(&document()).unwrap();
    let (p, k) = seed.to_bytes().unwrap();
    let back = Seed::from_bytes(&p, &k).unwrap();
    assert_eq!(back, seed);
    assert_eq!(back.to_bytes().unwrap(), (p, k));
}

#[test]
fn a_document_with_nothing_computed_seeds_a_cold_chain() {
    let doc =
        json!({"tids": [], "pca": null, "in-conv": [], "base-clusters": {}, "group-clusters": []});
    let seed = seed_from_document(&doc).unwrap();
    assert_eq!(seed.pca, PcaOutput::cold());
    assert_eq!(seed.kmeans, cold_kmeans());
    let absent = json!({"tids": [], "in-conv": []});
    assert_eq!(seed_from_document(&absent).unwrap(), seed);
}

#[test]
fn a_captured_document_with_no_pca_yet_seeds_a_cold_pca() {
    // The capture keeps `pca` as its two parts, so a document with no PCA
    // comes back with both null: the same seed as no `pca` at all.
    let captured = json!({"tids": [], "pca": {"center": null, "comps": null}, "in-conv": [],
        "base-clusters": {}, "group-clusters": []});
    let seed = seed_from_document(&captured).unwrap();
    assert_eq!(seed.pca, PcaOutput::cold());
    assert_eq!(seed.kmeans, cold_kmeans());
    let mut with_comments = document();
    with_comments["pca"] = json!({"center": null, "comps": null});
    let mut without = document();
    without.as_object_mut().unwrap().remove("pca");
    let seed = seed_from_document(&with_comments).unwrap();
    assert_eq!(seed, seed_from_document(&without).unwrap());
    assert!(seed.pca.pca.center.is_empty() && seed.pca.pca.comps.is_empty());
    assert_eq!(seed.pca.order.cols, vec![Tid(5), Tid(7)]);
    // Only one of the two null is not "nothing computed": refused.
    assert!(refused(|d| d["pca"]["center"] = Value::Null).contains("pca.center"));
    assert!(refused(|d| d["pca"]["comps"] = Value::Null).contains("pca.comps"));
}

fn refused(change: impl Fn(&mut Value)) -> String {
    let mut doc = document();
    change(&mut doc);
    seed_from_document(&doc).unwrap_err().0
}

#[test]
fn a_document_that_cannot_seed_is_refused_never_guessed() {
    assert!(seed_from_document(&json!([1])).is_err());
    assert!(
        refused(|d| {
            d.as_object_mut().unwrap().remove("tids");
        })
        .contains("tids")
    );
    assert!(
        refused(|d| {
            d.as_object_mut().unwrap().remove("in-conv");
        })
        .contains("in-conv")
    );
    assert!(refused(|d| d["pca"]["center"] = json!([0.5])).contains("2 comments"));
    assert!(refused(|d| d["pca"]["comps"] = json!([[0.6]])).contains("component"));
    assert!(
        refused(|d| d["pca"]["comps"] = json!([[0.6, 0.8], [0.8, 0.6], [1.0, 0.0]]))
            .contains("components")
    );
    assert!(refused(|d| d["base-clusters"]["count"] = json!([1, 1])).contains("counts"));
    assert!(refused(|d| d["base-clusters"]["id"] = json!([4, 0])).contains("ascending"));
    assert!(refused(|d| d["base-clusters"]["x"] = json!([1.0])).contains("length"));
    assert!(refused(|d| d["base-clusters"]["members"] = json!([[2, 1], [1]])).contains("twice"));
    assert!(
        refused(|d| d["group-clusters"][0]["members"] = json!([2]))
            .contains("not a base cluster id")
    );
    assert!(refused(|d| d["group-clusters"][0]["center"] = json!([1.0])).contains("two numbers"));
    assert!(refused(|d| d["group-clusters"][0]["id"] = json!(3)).contains("ascending"));
    assert!(refused(|d| d["tids"] = json!(["5", 7])).contains("tids"));
}

#[test]
fn non_contiguous_lineage_group_ids_seed_the_distinct_group_count() {
    // Group lineage ids climb as max(id) + 1 whenever a group vanishes and a
    // replacement splits out, so ids [1, 2], [0, 2], and [5, 6] each have two
    // distinct groups (k = 2), never max(id) + 1.
    for ids in [[1_i64, 2], [0, 2], [5, 6]] {
        let mut doc = document();
        doc["group-clusters"][0]["id"] = json!(ids[0]);
        doc["group-clusters"][1]["id"] = json!(ids[1]);
        let seed = seed_from_document(&doc).unwrap();
        assert_eq!(seed.kmeans.chosen_k, Some(2), "ids={ids:?}");
        let s = &seed.kmeans.state;
        assert_eq!(
            s.group_clusterings.keys().copied().collect::<Vec<_>>(),
            vec![2],
            "ids={ids:?}"
        );
        assert_eq!(
            s.group_clusterings[&2]
                .iter()
                .map(|g| g.id)
                .collect::<Vec<_>>(),
            ids.to_vec(),
            "ids={ids:?}"
        );
        assert_eq!(seed.kmeans.group_clusters, s.group_clusterings[&2]);
        assert_eq!(
            s.smoother,
            SmootherState {
                last_k: Some(2),
                last_k_count: 1,
                smoothed_k: Some(2)
            },
            "ids={ids:?}"
        );
    }
    // Duplicate group ids are still refused by seed_from_document.
    assert!(
        refused(|d| {
            d["group-clusters"][0]["id"] = json!(1);
            d["group-clusters"][1]["id"] = json!(1);
        })
        .contains("ascending")
    );
}

#[test]
fn a_single_high_lineage_group_id_seeds_k_one_and_clamps_on_update() {
    // A single surviving group with lineage id 5 has 1 distinct group (k = 1),
    // not 6 (> MAX_GROUP_K = 5); the next kmeans_update clamps smoothly into 2..=5.
    let mut doc = document();
    doc["group-clusters"] = json!([
        {"id": 5, "members": [0], "center": [emit_axis(1.5), emit_axis(0.5)]},
    ]);
    let seed = seed_from_document(&doc).unwrap();
    assert_eq!(seed.kmeans.chosen_k, Some(1));
    let s = &seed.kmeans.state;
    assert_eq!(
        s.group_clusterings.keys().copied().collect::<Vec<_>>(),
        vec![1]
    );
    assert_eq!(
        s.smoother,
        SmootherState {
            last_k: Some(1),
            last_k_count: 1,
            smoothed_k: Some(1),
        }
    );
    let (_, next_km_bytes) = next_update(&seed);
    let next_km = read_kmeans(&next_km_bytes).unwrap();
    assert!(
        next_km
            .chosen_k
            .is_some_and(|k| (2..=crate::kmeans::MAX_GROUP_K).contains(&k)),
        "chosen_k={:?}",
        next_km.chosen_k
    );
}

/// `document()` with one value the Python engine writes in exponent
/// notation (`-1e-05`).
fn written() -> Value {
    let mut doc = document();
    doc["pca"]["center"][0] = json!(emit_axis(1e-5));
    doc
}

/// `written()` as Postgres gives back a jsonb column: the keys reordered
/// (shorter keys first), the exponent written out, and the served -0.0 of
/// base cluster 4 and group 1 written as 0.0 (jsonb keeps no negative zero).
const WRITTEN_AS_JSONB: &str = r#"{"n": 3, "pca": {"comps": [[0.6, 0.8], [0.8, -0.6]], "center": [-0.00001, 0.25], "comment-projection": [[1.0, 2.0], [3.0, 4.0]]}, "tids": [5, 7], "in-conv": [1, 2, 3], "base-clusters": {"x": [-1.5, 2.0], "y": [-0.5, 0.0], "id": [0, 4], "count": [2, 1], "members": [[2, 1], [3]]}, "group-clusters": [{"id": 0, "center": [-1.5, -0.5], "members": [0]}, {"id": 1, "center": [2.0, 0.0], "members": [4]}]}"#;

/// The next update from a seed, on twelve participants' votes on the two
/// comments: the stored bytes of the PCA and k-means outputs.
fn next_update(seed: &Seed) -> (Vec<u8>, Vec<u8>) {
    let choices = [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass];
    let mut votes = Vec::new();
    for p in 1..=12 {
        for (i, tid) in [5, 7].into_iter().enumerate() {
            votes.push(Vote {
                pid: Pid(p),
                tid: Tid(tid),
                choice: choices[((p as usize) * (i + 1)) % 3],
                created: i64::from(p) * 2 + i as i64,
            });
        }
    }
    let matrix = fold(&seed.pca.order, &votes, &BTreeSet::new());
    let this = pca(&matrix, &seed.pca.pca.comps);
    let proj: Vec<(Pid, [f64; 2])> = matrix
        .rows()
        .iter()
        .copied()
        .zip(project(&matrix, &this))
        .collect();
    let counts = vote_counts_before_moderation(matrix.rows(), &votes);
    let k = kmeans_update(
        &KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        },
        &seed.kmeans.state,
    );
    let p = PcaOutput {
        pca: this,
        order: matrix.into_order(),
    };
    (write_pca(&p).unwrap(), write_kmeans(&k).unwrap())
}

#[test]
fn a_document_as_jsonb_returns_it_gives_the_same_next_update() {
    let as_written = seed_from_document(&written()).unwrap();
    let as_jsonb = seed_from_document(&serde_json::from_str(WRITTEN_AS_JSONB).unwrap()).unwrap();
    // Equal by value, and not in their bits: the sign of a zero centre.
    assert_eq!(as_jsonb, as_written);
    assert_ne!(as_jsonb.to_bytes().unwrap(), as_written.to_bytes().unwrap());
    assert_eq!(
        as_written.kmeans.state.base_clusters[1].center[1].to_bits(),
        0.0_f64.to_bits()
    );
    assert_eq!(
        as_jsonb.kmeans.state.base_clusters[1].center[1].to_bits(),
        (-0.0_f64).to_bits()
    );
    // The next update is the same to the bit.
    assert_eq!(next_update(&as_jsonb), next_update(&as_written));
}

#[test]
fn the_seeds_rows_are_the_in_conv_list_in_the_order_python_wrote_it() {
    let mut doc = document();
    doc["in-conv"] = json!([3, 1, 2]);
    let seed = seed_from_document(&doc).unwrap();
    assert_eq!(seed.pca.order.rows, vec![Pid(3), Pid(1), Pid(2)]);
    // The first fold appends the participants outside in-conv after them.
    let vote = |p, t| Vote {
        pid: Pid(p),
        tid: Tid(t),
        choice: VoteChoice::Agree,
        created: 1,
    };
    let votes = [vote(9, 5), vote(1, 5), vote(2, 7), vote(3, 7)];
    let m = fold(&seed.pca.order, &votes, &BTreeSet::new());
    assert_eq!(m.rows(), &[Pid(3), Pid(1), Pid(2), Pid(9)]);
    assert!(row_order_agrees(m.rows(), &[Pid(3), Pid(1), Pid(2)]));
}

#[test]
fn the_first_fold_takes_the_read_order_whole_when_the_list_follows_it() {
    let vote = |p| Vote {
        pid: Pid(p),
        tid: Tid(5),
        choice: VoteChoice::Agree,
        created: 1,
    };
    let votes: Vec<Vote> = [4, 9, 1, 4, 7].into_iter().map(vote).collect();
    let p = |v: &[i32]| v.iter().copied().map(Pid).collect::<Vec<_>>();
    // The list follows the read order: the fold reads every row in it.
    assert_eq!(first_fold_rows(&p(&[4, 1, 7]), &votes), Vec::<Pid>::new());
    assert_eq!(first_fold_rows(&[], &votes), Vec::<Pid>::new());
    // Another order: the listed participants first.
    assert_eq!(first_fold_rows(&p(&[1, 4, 7]), &votes), p(&[1, 4, 7]));
}

#[test]
fn an_in_conv_list_that_names_a_participant_twice_is_refused() {
    let mut doc = document();
    doc["in-conv"] = json!([1, 2, 1, 3]);
    assert!(seed_from_document(&doc).is_err());
}

#[test]
fn a_carried_order_agrees_with_pythons_list_only_while_python_appends() {
    let p = |v: &[i32]| v.iter().copied().map(Pid).collect::<Vec<_>>();
    let carried = p(&[11, 21, 6, 8, 22, 2]);
    // The same order, some participants not in in-conv, new ones after.
    assert_eq!(
        carried_order_agrees(&carried, &p(&[11, 6, 22, 2, 40, 31])),
        Ok(())
    );
    assert_eq!(carried_order_agrees(&carried, &[]), Ok(()));
    assert_eq!(carried_order_agrees(&[], &p(&[5, 1])), Ok(()));
    // A restart rebuilds the rows from the whole history: another order.
    let e = carried_order_agrees(&carried, &p(&[2, 6, 8, 11, 21, 22])).unwrap_err();
    assert!(e.contains("participant 6 comes after 2"), "{e}");
    // A participant the chain holds after one it does not hold yet.
    let e = carried_order_agrees(&carried, &p(&[11, 40, 21])).unwrap_err();
    assert!(e.contains("participant 21 follows 40"), "{e}");
}

#[test]
fn a_folds_rows_agree_with_pythons_list_only_when_restricted_they_are_it() {
    let p = |v: &[i32]| v.iter().copied().map(Pid).collect::<Vec<_>>();
    let rows = p(&[4, 9, 1, 7]);
    assert!(row_order_agrees(&rows, &p(&[4, 1, 7])));
    assert!(row_order_agrees(&rows, &[]));
    assert!(!row_order_agrees(&rows, &p(&[1, 4, 7])));
    // A listed participant the rows do not hold.
    assert!(!row_order_agrees(&rows, &p(&[4, 1, 7, 8])));
}

#[test]
fn an_in_conv_list_that_lost_a_participant_names_the_first_one_lost() {
    let p = |v: &[i32]| v.iter().copied().map(Pid).collect::<Vec<_>>();
    // The set grew, in any order: nothing lost.
    assert_eq!(in_conv_lost(&p(&[3, 1, 2]), &p(&[1, 2, 3, 9])), None);
    assert_eq!(in_conv_lost(&[], &p(&[4])), None);
    // A rebuild dropped 1 and 2 while the order of the rest still agrees.
    assert_eq!(in_conv_lost(&p(&[3, 1, 2]), &p(&[3, 9])), Some(Pid(1)));
    assert_eq!(in_conv_lost(&p(&[3]), &[]), Some(Pid(3)));
}

#[test]
fn a_seed_after_a_rebuild_counts_the_stored_choice_as_the_cold_smoother_does() {
    let seed = seed_from_document(&document()).unwrap();
    let k = seed.kmeans.chosen_k;
    assert!(k.is_some());
    assert_eq!(seed.kmeans.state.smoother.last_k_count, 1);
    let rebuilt = seed.clone().after_rebuild();
    assert_eq!(
        rebuilt.kmeans.state.smoother,
        SmootherState {
            last_k: k,
            last_k_count: 0,
            smoothed_k: k,
        }
    );
    // Re-running the update with the same best k gives the engine's count.
    let scores: BTreeMap<usize, f64> = [(k.unwrap(), 0.9)].into_iter().collect();
    let (state, chosen) =
        crate::smoother::advance(&rebuilt.kmeans.state.smoother, &scores).unwrap();
    assert_eq!((state.last_k_count, chosen), (1, k.unwrap()));
    // A seed with no chosen k is unchanged.
    let mut cold = document();
    cold["group-clusters"] = json!([]);
    let cold = seed_from_document(&cold).unwrap();
    assert_eq!(cold.clone().after_rebuild(), cold);
}
