#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;

use super::*;
use crate::axis::emit_axis;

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
    assert_eq!(seed.pca.order.rows, Vec::<Pid>::new());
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
