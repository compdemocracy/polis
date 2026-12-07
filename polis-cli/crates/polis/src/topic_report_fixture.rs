//! A topic report worked out by the contract itself, from made-up counts:
//! the unit tests of `topic_report.rs` and the tests of `polis topic report`
//! against a fixture server share it.
use polis_contracts::delphi_topic_report::{Freshness, Version};
use polis_contracts::topic_report::{
    numbers, Clause, CommentCounts, CommentInput, Conversation, GroupInput, Inputs, Instructions,
    Made, MathResult, Narrative, Paragraph, Report, Rule, Run, Sentence, Statement, Texts,
    TopicInput, Votes,
};
use serde_json::Value;
use std::collections::BTreeSet;

pub const READ_AT: u64 = 1_764_968_040_000;

fn votes(agree: u32, disagree: u32, pass: u32) -> Votes {
    Votes {
        agree,
        disagree,
        pass,
    }
}

fn comment(id: i32, text: &str, important: u32, groups: [Votes; 2]) -> CommentInput {
    let sum = |f: fn(&Votes) -> u32| groups.iter().map(f).sum();
    CommentInput {
        id,
        text: text.into(),
        votes: votes(sum(|v| v.agree), sum(|v| v.disagree), sum(|v| v.pass)),
        important,
        groups: groups.to_vec(),
    }
}

fn topic(level: u32, cluster: u32, name: &str, comments: &[i32]) -> TopicInput {
    TopicInput {
        level,
        cluster,
        name: name.into(),
        comments: comments.to_vec(),
    }
}

pub fn inputs() -> Inputs {
    Inputs {
        run: Run {
            job_id: "job-example-0001".into(),
            created_at: Some("2025-12-05T20:00:00Z".into()),
            selection: Some("participant_visible/1".into()),
            topic_model: None,
        },
        read_at_ms: READ_AT,
        math: Some(MathResult {
            env: "example".into(),
            tick: 42,
        }),
        freshness: None,
        conversation: Conversation {
            title: "An example conversation".into(),
            participants: 20,
            comments: CommentCounts {
                submitted: 6,
                moderated_out: 0,
                waiting: 0,
            },
            first_vote_ms: Some(READ_AT - 86_400_000),
            last_vote_ms: Some(READ_AT - 60_000),
        },
        groups: vec![
            GroupInput {
                id: 0,
                members: 10,
                representative: vec![],
            },
            GroupInput {
                id: 1,
                members: 8,
                representative: vec![],
            },
        ],
        comments: vec![
            comment(
                0,
                "Parks should stay open late",
                6,
                [votes(9, 0, 1), votes(7, 1, 0)],
            ),
            comment(
                1,
                "Close the main road to cars",
                9,
                [votes(8, 1, 0), votes(1, 6, 0)],
            ),
            comment(
                2,
                "More benches by the river",
                2,
                [votes(7, 0, 0), votes(6, 0, 0)],
            ),
            comment(
                3,
                "Sell the old library",
                4,
                [votes(0, 8, 0), votes(0, 7, 0)],
            ),
            comment(
                4,
                "Charge for parking downtown",
                1,
                [votes(5, 4, 0), votes(3, 3, 0)],
            ),
            comment(
                5,
                "Paint the fountain blue",
                0,
                [votes(1, 0, 0), votes(0, 0, 0)],
            ),
        ],
        topics: vec![
            topic(0, 0, "Parks and benches", &[0, 2]),
            topic(0, 1, "Roads and parking", &[1, 4]),
            topic(0, 2, "The fountain", &[5]),
            topic(0, 3, "The library", &[3]),
            topic(1, 0, "Public spaces", &[0, 1, 2, 3, 4]),
            topic(1, 1, "Fountain colours", &[5]),
        ],
    }
}

fn made(sha: &str) -> Made {
    Made {
        job_id: "job-example-text".into(),
        provider: "example".into(),
        model: "example-model".into(),
        effort: "low".into(),
        instructions: Instructions {
            version: "1".into(),
            sha256: "a".repeat(64),
        },
        prompt_sha256: "b".repeat(64),
        numbers_sha256: sha.into(),
        input_tokens: 10,
        output_tokens: 5,
        thinking_tokens: None,
        started_at_ms: READ_AT + 1,
        finished_at_ms: READ_AT + 2,
    }
}

/// The document, with a narrative and a statement for the first topic the
/// rule gives a statement.
pub fn report() -> Report {
    let numbers = numbers::work_out(&inputs(), &Rule::PRODUCT).unwrap();
    let sha = numbers.numbers_sha256().unwrap();
    let topic = numbers
        .topics
        .iter()
        .find(|t| t.chosen.statement)
        .expect("a topic the rule gives a statement");
    let offered = topic.offered(&numbers.rule).to_vec();
    let sentence = |cite: i32| Sentence {
        clauses: vec![Clause {
            text: "Most people agree.".into(),
            citations: vec![cite],
        }],
    };
    let texts = Texts {
        how_groups_differ: None,
        narratives: vec![Narrative {
            topic: topic.id.clone(),
            lead: Some(sentence(topic.comments[0])),
            paragraphs: vec![Paragraph {
                title: "Where they meet".into(),
                sentences: vec![sentence(topic.comments[0])],
            }],
            made: made(&sha),
        }],
        statements: vec![Statement {
            topic: topic.id.clone(),
            sentences: vec![sentence(offered[0])],
            offered,
            made: made(&sha),
        }],
    };
    numbers.with_texts(texts).unwrap()
}

/// The route's answer for the fixture: the document and the route's own
/// fields, as the route writes them.
pub fn route_body() -> Value {
    let report = report();
    let sha = report.numbers_sha256().unwrap();
    body(&report, sha)
}

/// The route's answer when the comments `held` are held back now, made as
/// the route makes it: the stored document without its texts (the route
/// serves no text from a capture once any of its comments is held back), in
/// the contract's reader form (`Report::for_reader`), named by the stored
/// document's digest.
pub fn served_body(held: &[i32]) -> Value {
    let stored = report();
    let held: BTreeSet<i32> = held.iter().copied().collect();
    let reader = stored.without_texts().for_reader(&held);
    body(&reader, stored.numbers_sha256().unwrap())
}

fn body(report: &Report, sha: String) -> Value {
    let mut value = serde_json::to_value(report).unwrap();
    let object = value.as_object_mut().unwrap();
    object.insert("version".into(), Value::String(sha.clone()));
    object.insert(
        "versions".into(),
        serde_json::to_value(vec![Version {
            numbers_sha256: sha,
            read_at_ms: READ_AT,
        }])
        .unwrap(),
    );
    object.insert(
        "freshness".into(),
        serde_json::to_value(Freshness::Stale {
            captured_at_ms: READ_AT,
            checked_at_ms: READ_AT + 86_400_000,
            new_votes: 12,
            new_comments: 0,
        })
        .unwrap(),
    );
    value
}
