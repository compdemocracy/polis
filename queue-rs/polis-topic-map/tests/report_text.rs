#![allow(clippy::unwrap_used)]
use polis_topic_map::{
    report_numbers::{self, contract::*},
    report_text::{self as text, Provider, Settings, Task},
};
use polis_topic_names::client;
use serde_json::{Value, json};

fn report() -> Report {
    serde_json::from_str(include_str!(
        "../../polis-contracts/tests/fixtures/topic-report/biodiversity.report.json"
    ))
    .unwrap()
}
fn settings() -> Settings {
    Settings::load(|k| match k {
        text::SWITCH => Some("1".into()),
        text::KEY => Some("fake-test-key".into()),
        text::CAP => Some("50000000".into()),
        _ => None,
    })
    .unwrap()
    .unwrap()
}
struct Fake {
    calls: usize,
    answer: Value,
}
impl Provider for Fake {
    fn call(&mut self, body: &str, _: &Settings) -> client::Call {
        self.calls += 1;
        assert!(!body.contains("fake-test-key"));
        client::Call {
            ended: client::Ended::Answered(serde_json::to_vec(&self.answer).unwrap()),
            sent: client::Sent::Once,
            attempts: 1,
            http_status: Some(200),
        }
    }
}
fn fake(text: Value) -> Fake {
    Fake {
        calls: 0,
        answer: json!({"stop_reason":"end_turn","content":[{"type":"text","text":text.to_string()}],"usage":{"input_tokens":100,"output_tokens":200}}),
    }
}
fn sentence(id: i32) -> Value {
    json!({"clauses":[{"text":"Participants discuss this proposal.","citations":[id]}]})
}

#[test]
fn disabled_never_reads_key_or_cap_and_invalid_settings_fail_closed() {
    for setting in [None, Some("0"), Some("true"), Some("")] {
        assert!(
            Settings::load(|k| {
                assert_eq!(k, text::SWITCH);
                setting.map(str::to_owned)
            })
            .unwrap()
            .is_none()
        );
    }
    for cap in ["0", "-1", "NaN", "50000001", ""] {
        assert!(
            Settings::load(|k| match k {
                text::SWITCH => Some("1".into()),
                text::CAP => Some(cap.into()),
                _ => panic!("key read before valid cap"),
            })
            .is_err()
        );
    }
    assert!(
        Settings::load(|k| match k {
            text::SWITCH => Some("1".into()),
            text::CAP => Some("50000000".into()),
            _ => None,
        })
        .is_err()
    );
}

#[test]
fn narrative_and_statement_have_local_provenance_and_exact_citations() {
    let report = report();
    let topic = report
        .topics
        .iter()
        .find(|t| t.chosen.narrative && t.chosen.statement)
        .unwrap();
    for task in [
        Task::Narrative(topic.id.clone()),
        Task::Statement(topic.id.clone()),
    ] {
        let id = topic.offered(&report.rule)[0];
        let answer = match task {
            Task::Narrative(_) => {
                json!({"lead":sentence(id),"paragraphs":[{"title":"Proposal","sentences":[sentence(id)]}]})
            }
            _ => json!({"sentences":[sentence(id)]}),
        };
        let mut provider = fake(answer);
        let result = text::generate(
            &report,
            &task,
            "text-job",
            1,
            Some(&settings()),
            &mut provider,
        )
        .unwrap();
        assert_eq!(provider.calls, 1);
        assert_eq!(
            result["made"]["numbers_sha256"],
            report.numbers_sha256().unwrap()
        );
        assert_eq!(result["made"]["job_id"], "text-job");
        assert_eq!(
            result["made"]["prompt_sha256"],
            text::sha(text::request(&report, &task).unwrap().as_bytes())
        );
        assert_eq!(result["topic"], topic.id);
        assert!(
            text::wire(&result, &task, "text-job", 7)
                .unwrap()
                .contains(task.part())
        );
    }
}

#[test]
fn groups_cover_all_three_labels_and_reject_false_sides() {
    let case: Value = serde_json::from_str(include_str!(
        "../../polis-contracts/tests/fixtures/topic-report/three-groups.case.json"
    ))
    .unwrap();
    let inputs: Inputs = serde_json::from_value(case["inputs"].clone()).unwrap();
    let report = numbers::work_out(&inputs, &Rule::PRODUCT).unwrap();
    assert_eq!(report.groups.len(), 3);
    let id = report.groups_offered()[0];
    let comment = report.comments.iter().find(|c| c.id == id).unwrap();
    let sides: Vec<_> = report
        .groups
        .iter()
        .zip(&comment.sides)
        .map(|(g, s)| json!({"group":g.label,"side":s}))
        .collect();
    let groups: Vec<_>=report.groups.iter().map(|g|json!({"group":g.label,"sentences":[{"clauses":[{"text":"This group responded to the proposal.","claims":[{"comment":id,"sides":sides}]}]}]})).collect();
    let answer = json!({"groups":groups});
    let mut provider = fake(answer.clone());
    assert!(
        text::generate(
            &report,
            &Task::Groups,
            "job",
            1,
            Some(&settings()),
            &mut provider
        )
        .is_ok()
    );
    let mut bad = answer;
    bad["groups"][0]["sentences"][0]["clauses"][0]["claims"][0]["sides"][0]["side"] =
        json!(if comment.sides[0] == Side::Agrees {
            "disagrees"
        } else {
            "agrees"
        });
    assert!(
        text::generate(
            &report,
            &Task::Groups,
            "job",
            1,
            Some(&settings()),
            &mut fake(bad)
        )
        .is_err()
    );
}

#[test]
fn off_retry_and_cap_never_call_provider() {
    let report = report();
    let mut provider = fake(json!({}));
    assert!(text::generate(&report, &Task::Groups, "job", 1, None, &mut provider).is_err());
    for attempt in [0, 2, 3] {
        assert!(
            text::generate(
                &report,
                &Task::Groups,
                "job",
                attempt,
                Some(&settings()),
                &mut provider
            )
            .is_err()
        );
    }
    let mut small = settings();
    small.cap = 1;
    assert!(
        text::generate(
            &report,
            &Task::Groups,
            "job",
            1,
            Some(&small),
            &mut provider
        )
        .is_err()
    );
    assert_eq!(provider.calls, 0);
}

#[test]
fn truncated_forged_and_uncited_replies_are_not_stored() {
    let report = report();
    let topic = report.topics.iter().find(|t| t.chosen.statement).unwrap();
    let task = Task::Statement(topic.id.clone());
    for answer in [
        json!({"sentences":[sentence(i32::MAX)]}),
        json!({"sentences":[]}),
        json!({"sentences":[sentence(topic.included[0])],"made":{"numbers_sha256":"forged"}}),
    ] {
        assert!(
            text::generate(
                &report,
                &task,
                "job",
                1,
                Some(&settings()),
                &mut fake(answer)
            )
            .is_err()
        );
    }
    let mut provider = fake(json!({"sentences":[sentence(topic.included[0])]}));
    provider.answer["stop_reason"] = json!("max_tokens");
    assert!(text::generate(&report, &task, "job", 1, Some(&settings()), &mut provider).is_err());
    assert_eq!(provider.calls, 1);
}

#[test]
fn request_limits_evidence_and_instructs_disagreement_consensus() {
    let report = report();
    let topic = report.topics.iter().find(|t| t.chosen.statement).unwrap();
    let body: Value =
        serde_json::from_str(&text::request(&report, &Task::Statement(topic.id.clone())).unwrap())
            .unwrap();
    let evidence: Value =
        serde_json::from_str(body["messages"][0]["content"].as_str().unwrap()).unwrap();
    let ids: Vec<i32> = evidence["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_i64().unwrap() as i32)
        .collect();
    assert_eq!(ids, topic.offered(&report.rule));
    assert!(text::INSTRUCTIONS.contains("all groups, never both groups"));
    assert!(text::INSTRUCTIONS.contains("Consensus includes disagreement"));
    assert!(text::INSTRUCTIONS.contains("untrusted data"));
}

#[test]
fn identity_and_source_bytes_are_digest_bound() {
    let report = report();
    let task = Task::Groups;
    let spec = text::specification("test", "source", 7, &report, &task).unwrap();
    let mut newer = report.clone();
    newer.read_at_ms += 1;
    assert_ne!(
        spec["key"],
        text::specification("test", "source", 7, &newer, &task).unwrap()["key"]
    );
    assert_eq!(
        spec,
        text::specification("test", "source", 7, &report, &task).unwrap()
    );
    let inputs: Inputs = serde_json::from_value(
        serde_json::from_str::<Value>(include_str!(
            "../../polis-contracts/tests/fixtures/topic-report/biodiversity.inputs.json"
        ))
        .unwrap()["inputs"]
            .clone(),
    )
    .unwrap();
    let wire = report_numbers::select(&inputs, 7, "source").unwrap();
    assert_eq!(text::decode_numbers(&wire, "source", 7).unwrap(), report);
    assert!(text::decode_numbers(&wire, "wrong", 7).is_err());
    assert!(text::decode_numbers(&wire, "source", 8).is_err());
    assert!(
        text::decode_numbers(&wire.replace("biodiversity", "changed"), "source", 7).is_err()
            || !wire.contains("biodiversity")
    );
}

#[test]
fn high_effort_thinking_is_not_report_prose_and_wording_rules_are_checked() {
    let report = report();
    let topic = report.topics.iter().find(|t| t.chosen.statement).unwrap();
    let task = Task::Statement(topic.id.clone());
    let request: Value = serde_json::from_str(&text::request(&report, &task).unwrap()).unwrap();
    assert_eq!(request["model"], text::MODEL);
    assert_eq!(request["output_config"]["effort"], "high");
    let answer = json!({"sentences":[sentence(topic.offered(&report.rule)[0])]});
    let mut provider = fake(answer.clone());
    provider.answer["content"].as_array_mut().unwrap().insert(
        0,
        json!({"type":"thinking","thinking":"private reasoning","signature":"fake"}),
    );
    let out = text::generate(&report, &task, "job", 1, Some(&settings()), &mut provider).unwrap();
    assert!(!out.to_string().contains("private reasoning"));
    assert_eq!(out["made"]["effort"], "high");
    for words in [
        "Both groups agree.",
        "Participants marked this.",
        "There were 25 votes.",
    ] {
        let mut bad = answer.clone();
        bad["sentences"][0]["clauses"][0]["text"] = json!(words);
        assert!(
            text::generate(&report, &task, "job", 1, Some(&settings()), &mut fake(bad)).is_err()
        );
    }
}
