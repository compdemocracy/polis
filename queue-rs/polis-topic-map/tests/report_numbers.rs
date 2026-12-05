#![allow(clippy::unwrap_used)]
use polis_topic_map::report_numbers::{
    self as job,
    contract::{Inputs, Report, Rule, numbers},
};
use serde_json::{Value, json};

fn inputs() -> Inputs {
    serde_json::from_value(
        serde_json::from_str::<Value>(include_str!(
            "../../polis-contracts/tests/fixtures/topic-report/biodiversity.inputs.json"
        ))
        .unwrap()["inputs"]
            .clone(),
    )
    .unwrap()
}

#[test]
fn selector_matches_recorded_public_report_without_texts() {
    let inputs = inputs();
    let wire = job::select(&inputs, 7, "00000000-0000-4000-8000-000000000001").unwrap();
    let rows: Vec<Value> = wire
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["family"], job::FAMILY);
    let report: Report = serde_json::from_str(rows[1]["body"]["S"].as_str().unwrap()).unwrap();
    let expected: Report = serde_json::from_str(include_str!(
        "../../polis-contracts/tests/fixtures/topic-report/biodiversity.report.json"
    ))
    .unwrap();
    assert_eq!(
        serde_json::to_value(report).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    assert_eq!(
        rows[1]["job_id"]["S"],
        "00000000-0000-4000-8000-000000000001"
    );
    assert_eq!(rows[1]["conversation_id"]["S"], "7");
}

#[test]
fn three_groups_use_the_product_rule_and_never_generate_text() {
    let case: Value = serde_json::from_str(include_str!(
        "../../polis-contracts/tests/fixtures/topic-report/three-groups.case.json"
    ))
    .unwrap();
    let inputs: Inputs = serde_json::from_value(case["inputs"].clone()).unwrap();
    let wire = job::select(&inputs, 7, "job").unwrap();
    let row: Value = serde_json::from_str(wire.lines().nth(1).unwrap()).unwrap();
    let doc: Value = serde_json::from_str(row["body"]["S"].as_str().unwrap()).unwrap();
    assert_eq!(
        doc,
        serde_json::to_value(numbers::work_out(&inputs, &Rule::PRODUCT).unwrap()).unwrap()
    );
    assert!(doc["how_groups_differ"].is_null());
    assert_eq!(doc["groups"].as_array().unwrap().len(), 3);
}

#[test]
fn atom_is_bound_to_environment_conversation_source_and_bytes() {
    let inputs = inputs();
    let spec = job::specification("test", 7, &inputs).unwrap();
    assert_eq!(job::atom(&spec, "test", 7).unwrap(), inputs);
    assert!(job::atom(&spec, "other", 7).is_err());
    assert!(job::atom(&spec, "test", 8).is_err());
    for key in ["key", "operation", "schema"] {
        let mut changed = spec.clone();
        changed[key] = json!("changed");
        assert!(job::atom(&changed, "test", 7).is_err());
    }
    let mut changed = spec.clone();
    changed["atom"]["wire"] = json!("{}");
    assert!(job::atom(&changed, "test", 7).is_err());
    let mut later = inputs.clone();
    later.read_at_ms += 1;
    assert_ne!(
        spec["key"],
        job::specification("test", 7, &later).unwrap()["key"]
    );
}

#[test]
fn atom_and_document_size_are_bounded() {
    let mut inputs = inputs();
    inputs.comments[0].text = "x".repeat(job::MAX_ATOM_BYTES);
    assert!(job::specification("test", 7, &inputs).is_err());
    inputs.comments[0].text = "x".repeat(1_048_577);
    assert!(job::select(&inputs, 7, "job").is_err());
}

#[test]
fn freshness_is_bound_to_the_atom_without_changing_the_numbers_document() {
    let original = inputs();
    let old_spec = job::specification("test", 7, &original).unwrap();
    assert!(original.freshness.is_none());
    assert!(
        !old_spec["atom"]["wire"]
            .as_str()
            .unwrap()
            .contains("freshness")
    );
    let mut captured = original.clone();
    captured.freshness = Some(job::contract::Freshness {
        vote_count: 100,
        comment_count: 10,
        newest_vote_created_ms: Some(123),
    });
    let spec = job::specification("test", 7, &captured).unwrap();
    assert_ne!(spec["key"], old_spec["key"]);
    assert_eq!(job::atom(&spec, "test", 7).unwrap(), captured);
    let wire: Value = serde_json::from_str(spec["atom"]["wire"].as_str().unwrap()).unwrap();
    assert_eq!(
        wire["inputs"]["freshness"],
        json!({
            "vote_count":100,"comment_count":10,"newest_vote_created_ms":123,
        })
    );
    assert_eq!(
        job::select(&captured, 7, "job").unwrap(),
        job::select(&original, 7, "job").unwrap()
    );
}

#[test]
fn default_off_requires_no_database_or_credentials() {
    for value in [None, Some("0"), Some("true"), Some("")] {
        assert_eq!(
            job::command(
                |k| if k == job::SWITCH {
                    value.map(str::to_owned)
                } else {
                    panic!("read settings while off")
                },
                "test",
                "job",
                7,
                "math"
            )
            .unwrap(),
            json!({"outcome":"switched_off"})
        );
    }
}

#[test]
fn membership_uses_base_ids_not_positions_or_old_group_counts() {
    let main = json!({"base-clusters":{"id":[42,9]},"group-clusters":[{"id":3,"members":[9]},{"id":1,"members":[42]}],"repness":{"1":[{"tid":5,"repful-for":"agree"}],"3":[]},"group-votes":{"1":{"n-members":999}}});
    let mapping = json!({"bidToPid":[[10,11],[12]]});
    let (groups, members) = job::groups(&main, &mapping).unwrap();
    assert_eq!(
        groups.iter().map(|g| (g.id, g.members)).collect::<Vec<_>>(),
        vec![(1, 2), (3, 1)]
    );
    assert_eq!(members[&10], 0);
    assert_eq!(members[&12], 1);
    assert_eq!(groups[0].representative[0].comment, 5);
    let duplicate = json!({"bidToPid":[[10,11],[10]]});
    assert!(job::groups(&main, &duplicate).is_err());
    let mut missing = main.clone();
    missing["group-clusters"][0]["members"] = json!([99]);
    assert!(job::groups(&missing, &mapping).is_err());
}
