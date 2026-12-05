#![allow(clippy::unwrap_used)]
use polis_topic_map::blocs_storage as job;
use serde_json::{Value, json};

fn inputs() -> job::Inputs {
    serde_json::from_value(json!({
        "run":{"job_id":"00000000-0000-4000-8000-000000000001","created_at":null,"topic_model":null,"selection":"participant-visible-v1"},
        "read_at_ms":1,"math":{"env":"test","tick":1},
        "freshness":{"vote_count":0,"comment_count":0,"newest_vote_created_ms":null},
        "conversation":{"title":"Generated test","participants":0,"comments":{"submitted":0,"moderated_out":0,"waiting":0},"first_vote_ms":null,"last_vote_ms":null},
        "groups":[],"comments":[],"topics":[],
        "source":{"env":"test","conversation_id":7,"artifact_id":"00000000-0000-4000-8000-000000000002","batch_id":"00000000-0000-4000-8000-000000000003","scope":"delphi","selection":"participant-visible-v1","map_sha256":"a".repeat(64),"map":{"run":{"jobId":"00000000-0000-4000-8000-000000000001"},"points":{"id":[],"x":[],"y":[]}},"embedding_receipt":{"sha256":"b".repeat(64)}},
        "embeddings":[],"votes":[],"people":[],"membership":{},"math_geometry":{},"rule_version":"1"
    })).unwrap()
}

#[test]
fn exact_atom_retry_new_capture_and_all_identity_boundaries() {
    let captured = inputs();
    let spec = job::specification("test", 7, &captured).unwrap();
    assert_eq!(job::atom(&spec, "test", 7).unwrap(), captured);
    assert!(job::atom(&spec, "other", 7).is_err());
    assert!(job::atom(&spec, "test", 8).is_err());
    for k in ["operation", "version", "key", "schema", "source"] {
        let mut tampered = spec.clone();
        tampered[k] = json!("changed");
        assert!(job::atom(&tampered, "test", 7).is_err(), "{k}");
    }
    let mut later = captured.clone();
    later.report.read_at_ms += 1;
    assert_ne!(
        spec["key"],
        job::specification("test", 7, &later).unwrap()["key"]
    );
    let mut tampered = spec;
    tampered["atom"]["wire"] = json!("{}");
    assert!(job::atom(&tampered, "test", 7).is_err());
}

#[test]
fn invalid_source_never_publishes_a_zero() {
    let mut captured = inputs();
    captured.source.map_sha256 = "invalid".into();
    let refusal = job::select(&captured, 7, "job").unwrap_err();
    assert_eq!(refusal.reason, "source binding");
    assert_eq!(
        refusal.kind,
        polis_topic_map::blocs_numbers::FailureKind::MissingPrerequisite
    );
    assert_eq!(
        job::refusal_code(&refusal),
        "blocs_missing_prerequisite_source_binding"
    );
}

#[test]
fn atom_limit_is_separate_and_codec_bound_includes_escaping() {
    let mut captured = inputs();
    captured.report.conversation.title = "x".repeat(600_000);
    assert!(job::specification("test", 7, &captured).is_ok());
    captured.report.conversation.title = "x".repeat(job::MAX_ATOM_BYTES);
    assert!(job::specification("test", 7, &captured).is_err());
    assert!(job::encode_document(&json!({"text":"\"".repeat(600_000)}), 7, "job").is_err());
    let wire =
        job::encode_document(&json!({"schema":"polis-blocs/1","sets":[]}), 7, "job").unwrap();
    let rows: Vec<Value> = wire
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["family"], "Delphi_Blocs");
    assert_eq!(rows[1]["job_id"]["S"], "job");
    assert_eq!(rows[1]["conversation_id"]["S"], "7");
}

#[test]
fn default_off_reads_no_settings_or_database() {
    for value in [None, Some("0"), Some("true")] {
        assert_eq!(
            job::command(
                |k| if k == job::SWITCH {
                    value.map(str::to_owned)
                } else {
                    panic!("unexpected setting")
                },
                "test",
                "job",
                7,
                "test"
            )
            .unwrap(),
            json!({"outcome":"switched_off"})
        );
    }
}
