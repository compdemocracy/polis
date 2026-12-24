#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The document writer's own rules, on small inputs. Its comparison with the
//! Python engine's documents is `tests/document_witness.rs`.

use std::collections::BTreeSet;

use super::*;
use crate::comment_geometry::project_comments;
use crate::priorities::comment_priorities;
use crate::raw::fold_raw;
use crate::tallies::tallies;
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansState, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{repness, unfold_groups};
use polis_pca_kmeans::{Order, Vote, VoteChoice, fold, pca, project};

fn vote(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

struct Chain {
    raw: RawMatrix,
    pca: Pca,
    geometry: CommentGeometry,
    kmeans: KmeansOutput,
    repness: Repness,
    tallies: Tallies,
    priorities: CommentPriorities,
    contract: EmptyContract,
}

fn chain(votes: &[Vote]) -> Chain {
    let none = BTreeSet::new();
    let order = Order::default();
    let matrix = fold(&order, votes, &none);
    let raw = fold_raw(&order, votes);
    let this_pca = pca(&matrix, &[]);
    let proj: Vec<(Pid, Point)> = matrix
        .rows()
        .iter()
        .copied()
        .zip(project(&matrix, &this_pca))
        .collect();
    let counts = vote_counts_before_moderation(matrix.rows(), votes);
    let kmeans = kmeans_update(
        &KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        },
        &KmeansState::default(),
    );
    let groups = unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters).unwrap();
    let rep = repness(&matrix, &groups, &none).unwrap();
    let t = tallies(&raw, &kmeans).unwrap();
    let geometry = project_comments(&this_pca).unwrap();
    let priorities = comment_priorities(None, &geometry, &none, &matrix);
    Chain {
        raw,
        pca: this_pca,
        geometry,
        kmeans,
        repness: rep,
        tallies: t,
        priorities,
        contract: contract(),
    }
}

/// The engine's empty contract, read from its one statement by the test (the
/// writer itself reads no file).
fn contract() -> EmptyContract {
    EmptyContract::from_statement(&crate::test_fixtures::text(
        "empty-contract/pc-zerovote-01-empty.json",
    ))
    .unwrap()
}

fn three_by_two() -> Vec<Vote> {
    use VoteChoice::{Agree, Disagree, Pass};
    vec![
        vote(1, 7, Agree, 1000),
        vote(2, 7, Disagree, 2000),
        vote(1, 3, Pass, 3000),
        vote(3, 3, Agree, 4000),
        vote(3, 7, Agree, 5000),
    ]
}

fn inputs<'a>(c: &'a Chain, m: &'a Moderation, arrival: &'a [Tid]) -> DocumentInputs<'a> {
    DocumentInputs {
        zid: 77,
        raw: &c.raw,
        pca: &c.pca,
        geometry: &c.geometry,
        kmeans: &c.kmeans,
        repness: Some(&c.repness),
        tallies: &c.tallies,
        priorities: &c.priorities,
        moderation: m,
        arrival_order: arrival,
        last_updated: 5000,
        math_tick: 31234,
        empty_contract: &c.contract,
    }
}

fn keys(o: &Object) -> Vec<&str> {
    o.keys().collect()
}

#[test]
fn a_key_set_again_keeps_its_place_and_a_new_one_goes_last() {
    let mut o = Object::new();
    o.set("b", Json::Int(1));
    o.set("a", Json::Int(2));
    o.set("b", Json::Null);
    o.set("c", Json::Bool(true));
    assert_eq!(keys(&o), ["b", "a", "c"]);
    assert_eq!(o.get("b"), Some(&Json::Null));
}

#[test]
fn floats_are_written_as_python_s_repr() {
    for (x, s) in [
        (1.0, "1.0"),
        (0.1, "0.1"),
        (-0.0, "-0.0"),
        (0.0001, "0.0001"),
        (0.00001, "1e-05"),
        (1.5e-5, "1.5e-05"),
        (1e-7, "1e-07"),
        (123_456_789.0, "123456789.0"),
        (9_999_999_999_999_998.0, "9999999999999998.0"),
        (1e16, "1e+16"),
        (1.2345e22, "1.2345e+22"),
        (f64::MAX, "1.7976931348623157e+308"),
        (5e-324, "5e-324"),
        (2.0f64.sqrt(), "1.4142135623730951"),
    ] {
        assert_eq!(python_float_repr(x), s, "{x:e}");
    }
}

#[test]
fn the_text_is_python_s_json_dumps_with_its_defaults() {
    let text = r#"{"b": [1, 2.5, -0.0], "a": {"x": null, "y": true}, "s": "\u00e9\n\"\\"}"#;
    let v: Json = serde_json::from_str(text).unwrap();
    assert_eq!(v.to_python_json().unwrap(), text);
    assert_eq!(Json::Float(f64::NAN).to_python_json(), None);
    assert_eq!(
        Json::Array(vec![Json::Float(f64::INFINITY)]).to_python_json(),
        None
    );
}

#[test]
fn json_text_is_read_in_its_key_order_with_integers_and_floats_apart() {
    let v: Json =
        serde_json::from_str(r#"{"z": 1, "a": 2.0, "m": [3, {"q": 4, "b": 5}]}"#).unwrap();
    let Json::Object(o) = &v else {
        panic!("not an object")
    };
    assert_eq!(keys(o), ["z", "a", "m"]);
    assert_eq!(o.get("z"), Some(&Json::Int(1)));
    assert_eq!(o.get("a"), Some(&Json::Float(2.0)));
    let Some(Json::Array(m)) = o.get("m") else {
        panic!("not an array")
    };
    let Json::Object(inner) = &m[1] else {
        panic!("not an object")
    };
    assert_eq!(keys(inner), ["q", "b"]);
}

#[test]
fn a_set_of_ids_is_written_in_cpython_s_order() {
    // 19 and 5 share no slot of eight: 19 is in slot 3, 5 in slot 5.
    assert_eq!(python_set_order(&[5, 19]), [19, 5]);
    // 5 and 13 share slot 5 of eight; the first added keeps it, and the
    // second, with no room for linear probes at slot 5 of a table of eight,
    // takes the perturbed step to slot (5 * 5 + 1) & 7 = 2, before it.
    assert_eq!(python_set_order(&[5, 13]), [13, 5]);
    assert_eq!(python_set_order(&[13, 5]), [5, 13]);
    assert_eq!(python_set_order(&[3, 1, 2, 1]), [1, 2, 3]);
    assert_eq!(python_set_order(&[]), Vec::<i64>::new());
}

#[test]
fn the_contract_is_read_in_the_statement_s_order() {
    let contract = contract();
    let fields = contract.fields();
    assert_eq!(
        keys(fields),
        [
            "n",
            "n-cmts",
            "tids",
            "in-conv",
            "consensus",
            "group-aware-consensus",
            "group-clusters",
            "group-votes",
            "user-vote-counts",
            "votes-base",
            "pca.center",
            "pca.comment-projection",
            "pca.comment-extremity",
            "lastVoteTimestamp",
        ]
    );
}

#[test]
fn no_vote_gives_the_complete_empty_structure_in_the_engine_s_order() {
    let c = chain(&[]);
    let m = Moderation {
        meta: BTreeSet::from([Tid(9), Tid(2)]),
        ..Moderation::default()
    };
    let mut i = inputs(&c, &m, &[]);
    i.last_updated = 0;
    let d = document(&i).unwrap();
    // No vote and no moderation applied: the engine has not computed its
    // counts, and holds its constructor's {}.
    assert_eq!(
        d.value.get("vote_stats"),
        Some(&Json::Object(Object::new()))
    );
    assert_eq!(
        keys(&d.value),
        [
            "last_updated",
            "participant_count",
            "comment_count",
            "vote_stats",
            "moderation",
            "base-clusters",
            "group-clusters",
            "group_clusters",
            "zid",
            "lastVoteTimestamp",
            "lastModTimestamp",
            "tids",
            "n",
            "n-cmts",
            "user-vote-counts",
            "votes-base",
            "group-votes",
            "subgroup-votes",
            "subgroup-repness",
            "group-aware-consensus",
            "in-conv",
            "mod-out",
            "mod-in",
            "meta-tids",
            "consensus",
            "math_tick",
            "pca",
            "comment-priorities",
            "repness",
        ]
    );
    let Some(Json::Object(p)) = d.value.get("pca") else {
        panic!("no pca")
    };
    assert_eq!(
        keys(p),
        ["center", "comment-projection", "comment-extremity", "comps"]
    );
    let empty = || Json::Array(Vec::new());
    assert_eq!(p.get("center"), Some(&empty()));
    assert_eq!(p.get("comps"), Some(&Json::Array(vec![empty(), empty()])));
    // The contract writes the moderation lists, sorted, applied or not.
    assert_eq!(d.value.get("mod-out"), Some(&empty()));
    assert_eq!(
        d.value.get("meta-tids"),
        Some(&Json::Array(vec![Json::Int(2), Json::Int(9)]))
    );
    assert_eq!(d.value.get("lastVoteTimestamp"), Some(&Json::Int(0)));
    assert_eq!(d.value.get("lastModTimestamp"), Some(&Json::Null));
}

#[test]
fn the_empty_document_is_the_contract_it_is_given() {
    let c = chain(&[]);
    let m = Moderation::default();
    let given =
        EmptyContract::from_statement(r#"{"empty_output": {"n": 7, "pca.center": [1]}}"#).unwrap();
    let mut i = inputs(&c, &m, &[]);
    i.empty_contract = &given;
    let d = document(&i).unwrap();
    assert_eq!(d.value.get("n"), Some(&Json::Int(7)));
    let Some(Json::Object(p)) = d.value.get("pca") else {
        panic!("no pca")
    };
    assert_eq!(p.get("center"), Some(&Json::Array(vec![Json::Int(1)])));
    // A statement with no contract in it is refused, not taken as empty.
    assert!(matches!(
        EmptyContract::from_statement(r#"{"schedule": []}"#),
        Err(DocumentError::Contract(_))
    ));
    assert!(matches!(
        EmptyContract::from_statement("[]"),
        Err(DocumentError::Contract(_))
    ));
}

#[test]
fn with_votes_the_moderation_lists_are_null_until_moderation_is_applied() {
    let c = chain(&three_by_two());
    let arrival = [Tid(7), Tid(3)];
    let mut m = Moderation {
        mod_out: BTreeSet::from([Tid(19), Tid(5)]),
        last_mod_timestamp: Some(99),
        ..Moderation::default()
    };
    let d = document(&inputs(&c, &m, &arrival)).unwrap();
    assert_eq!(d.value.get("mod-out"), Some(&Json::Null));
    assert_eq!(d.value.get("mod-in"), Some(&Json::Null));
    assert_eq!(d.value.get("meta-tids"), Some(&Json::Array(Vec::new())));
    // A recompute drops the last moderation timestamp.
    assert_eq!(d.value.get("lastModTimestamp"), Some(&Json::Null));
    m.applied = true;
    let d = document(&inputs(&c, &m, &arrival)).unwrap();
    assert_eq!(
        d.value.get("mod-out"),
        Some(&Json::Array(vec![Json::Int(19), Json::Int(5)]))
    );
    assert_eq!(d.value.get("mod-in"), Some(&Json::Array(Vec::new())));
    assert_eq!(
        d.value.get("participant_info"),
        Some(&crate::participant_info::to_json(
            &crate::participant_info::participant_info(
                &c.raw.moderated(&m.mod_out),
                &c.kmeans.group_clusters,
                &c.kmeans.state.base_clusters,
            )
            .unwrap()
        ))
    );
    let Some(Json::Object(p)) = d.value.get("pca") else {
        panic!("no pca")
    };
    assert_eq!(
        keys(p),
        ["center", "comps", "comment-projection", "comment-extremity"]
    );
    assert_eq!(
        d.value.get("tids"),
        Some(&Json::Array(vec![Json::Int(7), Json::Int(3)]))
    );
    assert_eq!(keys(&d.value).last(), Some(&"repness_full"));
}

#[test]
fn a_nan_anywhere_is_refused_with_its_place() {
    let mut c = chain(&three_by_two());
    c.geometry.extremity[1] = f64::NAN;
    let m = Moderation::default();
    let arrival = [Tid(7), Tid(3)];
    assert_eq!(
        document(&inputs(&c, &m, &arrival)),
        Err(DocumentError::NotFinite {
            at: ".pca.comment-extremity[1]".into()
        })
    );
}

#[test]
fn geometry_of_another_width_is_refused() {
    let mut c = chain(&three_by_two());
    c.geometry.extremity.pop();
    let m = Moderation::default();
    assert!(matches!(
        document(&inputs(&c, &m, &[])),
        Err(DocumentError::Geometry { .. })
    ));
}

#[test]
fn vote_stats_are_the_counts_once_the_engine_has_computed_them() {
    // With votes: the counts of the matrix before moderation.
    let c = chain(&three_by_two());
    let m = Moderation::default();
    let arrival = [Tid(7), Tid(3)];
    let d = document(&inputs(&c, &m, &arrival)).unwrap();
    assert_eq!(
        d.value.get("vote_stats"),
        Some(&crate::vote_stats::vote_stats(&c.raw).to_json())
    );
    // No vote, but a moderation poll applied: update_moderation computed the
    // counts of an empty matrix.
    let c = chain(&[]);
    let m = Moderation {
        applied: true,
        ..Moderation::default()
    };
    let d = document(&inputs(&c, &m, &[])).unwrap();
    assert_eq!(
        d.value.get("vote_stats"),
        Some(
            &serde_json::from_str::<Json>(
                r#"{"n_votes": 0, "n_agree": 0, "n_disagree": 0, "n_pass": 0, "comment_stats": {}, "participant_stats": {}}"#
            )
            .unwrap()
        )
    );
}

#[test]
fn proj_is_each_participant_of_the_moderated_matrix_on_the_engine_s_axis() {
    let c = chain(&three_by_two());
    let m = Moderation {
        mod_out: BTreeSet::from([Tid(3)]),
        applied: true,
        ..Moderation::default()
    };
    let arrival = [Tid(7), Tid(3)];
    let d = document(&inputs(&c, &m, &arrival)).unwrap();
    let moderated = c.raw.moderated(&m.mod_out);
    let mut expected = Object::new();
    for (p, xy) in crate::projection::participant_projections(&moderated, &c.pca) {
        expected.set(
            &p.0.to_string(),
            Json::Array(vec![Json::Float(xy[0]), Json::Float(xy[1])]),
        );
    }
    assert_eq!(keys(&expected), ["1", "2", "3"]);
    assert_eq!(d.value.get("proj"), Some(&Json::Object(expected)));
    // Its place: after the PCA, before the base clusters.
    let k = keys(&d.value);
    let at = |key: &str| k.iter().position(|x| *x == key).unwrap();
    assert_eq!(at("proj"), at("pca") + 1);
    assert_eq!(at("base-clusters"), at("proj") + 1);
}

#[test]
fn a_pca_of_another_width_than_the_matrix_is_refused() {
    let mut c = chain(&three_by_two());
    c.pca.center.push(0.0);
    for comp in &mut c.pca.comps {
        comp.push(0.0);
    }
    c.geometry.projection.push([0.0, 0.0]);
    c.geometry.extremity.push(0.0);
    let m = Moderation::default();
    assert_eq!(
        document(&inputs(&c, &m, &[])),
        Err(DocumentError::Matrix {
            columns: 2,
            center: 3
        })
    );
}
