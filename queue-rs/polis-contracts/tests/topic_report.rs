//! The topic report's contract and numbers (src/topic_report/), on a public
//! conversation and on a small made-up one with three groups and texts.
use polis_contracts::topic_report::{
    numbers::{consensus, consensus_either_way, inclusion, same_side, work_out},
    CommentInput, Conversation, GroupInput, Inclusion, Inputs, Order, Report, Rule, Run,
    TopicInput, Votes,
};
use serde_json::Value;

#[path = "support/topic_report_case.rs"]
mod case;

const BIODIVERSITY: &str = include_str!("fixtures/topic-report/biodiversity.inputs.json");
const PRODUCT: &str = include_str!("fixtures/topic-report/biodiversity.product.json");
const THREE: &str = include_str!("fixtures/topic-report/three-groups.case.json");

fn report(case: &str) -> Report {
    let case: case::Case = serde_json::from_str(case).unwrap();
    case.report().unwrap()
}

fn votes(agree: u32, disagree: u32, pass: u32) -> Votes {
    Votes {
        agree,
        disagree,
        pass,
    }
}

/// One group of 100 for each entry's votes; everyone's votes are the groups'.
fn comment(id: i32, important: u32, groups: &[Votes]) -> CommentInput {
    let sum = |f: fn(&Votes) -> u32| groups.iter().map(f).sum();
    CommentInput {
        id,
        text: format!("comment {id}"),
        votes: votes(sum(|v| v.agree), sum(|v| v.disagree), sum(|v| v.pass)),
        important,
        groups: groups.to_vec(),
    }
}

fn inputs(groups: usize, comments: Vec<CommentInput>, topics: Vec<TopicInput>) -> Inputs {
    Inputs {
        run: Run {
            job_id: "run".into(),
            created_at: None,
            selection: None,
            topic_model: None,
        },
        read_at_ms: 2,
        conversation: Conversation {
            title: "t".into(),
            participants: 1000,
            first_vote_ms: Some(1),
            last_vote_ms: Some(2),
        },
        groups: (0..groups as u32)
            .map(|id| GroupInput { id, members: 100 })
            .collect(),
        comments,
        topics,
    }
}

fn topic(level: u32, cluster: u32, comments: &[i32]) -> TopicInput {
    TopicInput {
        level,
        cluster,
        name: format!("{level}_{cluster} name"),
        comments: comments.to_vec(),
    }
}

/// The number is the one the report's topic pages show, to the last bit, for
/// every comment of a public conversation.
#[test]
fn consensus_is_the_reports_own_number() {
    let product: Value = serde_json::from_str(PRODUCT).unwrap();
    let product = product["consensus"].as_object().unwrap();
    let report = report(BIODIVERSITY);
    assert_eq!(report.comments.len(), product.len());
    for c in &report.comments {
        let browser = product[&c.id.to_string()].as_f64().unwrap();
        assert_eq!(
            c.consensus.unwrap().to_bits(),
            browser.to_bits(),
            "{}",
            c.id
        );
    }
    // Agreement reads as agreement: were the votes flipped, the same comments
    // would be included for disagreeing.
    let included = |what| {
        report
            .comments
            .iter()
            .filter(|c| c.inclusion == what)
            .count()
    };
    assert!(included(Inclusion::Agree) > 10 * included(Inclusion::Disagree));
    assert_eq!(report.order, Order::Consensus);
    assert!(report.topics.iter().all(|t| t.importance.is_none()));
    report.check().unwrap();
}

/// Both documents are as recorded, read back equal, and write back the same.
#[test]
fn the_documents_are_as_recorded() {
    for (case, recorded) in [
        (
            BIODIVERSITY,
            include_str!("fixtures/topic-report/biodiversity.report.json"),
        ),
        (
            THREE,
            include_str!("fixtures/topic-report/three-groups.report.json"),
        ),
    ] {
        let report = report(case);
        let written = serde_json::to_string_pretty(&report).unwrap() + "\n";
        assert!(written == recorded, "a document is not as recorded");
        let back: Report = serde_json::from_str(recorded).unwrap();
        assert_eq!(back, report);
        back.check().unwrap();
        let sha = back.numbers_sha256().unwrap();
        assert_eq!(back.without_texts().numbers_sha256().unwrap(), sha);
    }
}

#[test]
fn consensus_by_hand() {
    // (8 + 1) / (8 + 0 + 2) = 0.9 and (2 + 1) / (2 + 6 + 2) = 0.3: each group
    // counts the same whatever its size, and a pass does not count.
    let groups = [votes(8, 0, 0), votes(2, 6, 50)];
    assert!((consensus(&groups).unwrap() - 0.6).abs() < 1e-15);
    assert_eq!(consensus(&[votes(0, 0, 9)]), Some(0.5));
    assert_eq!(consensus(&[]), None);
    assert_eq!(consensus_either_way(&[]), None);
}

/// Swapping agree and disagree everywhere swaps which way a comment is
/// included and changes nothing else.
#[test]
fn agreeing_and_disagreeing_are_one_rule() {
    let members = [100, 100, 100];
    let mut seen = std::collections::HashSet::new();
    for a in (0..=40).step_by(4) {
        for b in (0..=40).step_by(5) {
            for c in (0..=40).step_by(8) {
                let one = [
                    votes(a, 40 - a, 1),
                    votes(b, 40 - b, 0),
                    votes(c, 40 - c, 2),
                ];
                let other = one.map(|v| votes(v.disagree, v.agree, v.pass));
                let swapped = match inclusion(&one, &members, &Rule::PRODUCT) {
                    Inclusion::Agree => Inclusion::Disagree,
                    Inclusion::Disagree => Inclusion::Agree,
                    same => same,
                };
                assert_eq!(inclusion(&other, &members, &Rule::PRODUCT), swapped);
                assert_eq!(consensus_either_way(&one), consensus_either_way(&other));
                assert_eq!(same_side(&one), same_side(&other));
                seen.insert(swapped);
            }
        }
    }
    assert_eq!(seen.len(), 3);
}

#[test]
fn the_threshold_and_the_votes_it_needs() {
    let rule = Rule::PRODUCT;
    let at = |v: Votes, members| inclusion(&[v], &[members], &rule);
    // (7 + 1) / (8 + 2) is 0.8 exactly; 1 of 10 is 0.2.
    assert_eq!(at(votes(7, 1, 0), 10), Inclusion::Agree);
    assert_eq!(at(votes(1, 7, 0), 10), Inclusion::Disagree);
    assert_eq!(at(votes(6, 1, 0), 10), Inclusion::NotEnough);
    // 5 of 100 voted is enough, a pass is a vote, and each voter is one.
    assert_eq!(at(votes(5, 0, 0), 100), Inclusion::Agree);
    assert_eq!(at(votes(4, 0, 1), 100), Inclusion::Agree);
    assert_eq!(at(votes(4, 0, 0), 100), Inclusion::TooFewVotes);
    assert_eq!(at(votes(4, 0, 0), 81), Inclusion::TooFewVotes);
    assert_eq!(at(votes(0, 0, 0), 0), Inclusion::TooFewVotes);
    // Every group: one that did not vote is enough to stop it.
    let two = [votes(90, 0, 0), votes(0, 0, 0)];
    assert_eq!(inclusion(&two, &[100, 100], &rule), Inclusion::TooFewVotes);
    assert_eq!(inclusion(&[], &[], &rule), Inclusion::TooFewVotes);
}

/// With three groups a comment can have enough consensus while one group
/// leans the other way, and the document says so.
#[test]
fn enough_consensus_is_not_always_every_group() {
    let report = report(THREE);
    let c = report.comments.iter().find(|c| c.id == 5).unwrap();
    assert_eq!(c.inclusion, Inclusion::Agree);
    assert!(c.groups[1].disagree > c.groups[1].agree);
    assert!(!c.same_side);
    let all = report.comments.iter().find(|c| c.id == 1).unwrap();
    assert_eq!(all.inclusion, Inclusion::Disagree);
    assert!(all.same_side);
}

#[test]
fn topics_are_in_order_of_importance_and_each_is_there_once() {
    let report = report(THREE);
    assert_eq!(report.order, Order::Importance);
    let labels: Vec<&str> = report.groups.iter().map(|g| g.label.as_str()).collect();
    assert_eq!(labels, ["A", "B", "C"]);
    let shares: Vec<f64> = report
        .topics
        .iter()
        .map(|t| t.importance.unwrap())
        .collect();
    assert!(shares.windows(2).all(|s| s[0] >= s[1]), "{shares:?}");
    for t in &report.topics {
        assert_eq!(t.importance, Some(t.important as f64 / t.votes as f64));
    }
    // 1_0 holds the comments of 0_0: one topic, with the finer one's name.
    assert!(report.topics.iter().all(|t| t.id != "1_0"));
    let path = report.topics.iter().find(|t| t.id == "0_0").unwrap();
    assert_eq!((path.name.as_str(), path.also.len()), ("The path", 1));
    assert_eq!(path.also[0].id, "1_0");
    assert_eq!(path.inside, None);
    let water = report.topics.iter().find(|t| t.id == "0_1").unwrap();
    assert_eq!(water.inside.as_deref(), Some("1_1"));
}

/// Topics with the same importance: the one with more consensus first.
/// Without any, every topic by consensus, disagreeing counted too.
#[test]
fn ties_and_conversations_without_importance() {
    let agree = [votes(40, 10, 0)];
    let against = [votes(2, 48, 0)];
    let split = [votes(25, 25, 0)];
    let topics = || vec![topic(0, 0, &[0]), topic(0, 1, &[1]), topic(0, 2, &[2])];
    for (important, order) in [(5, Order::Importance), (0, Order::Consensus)] {
        let comments = vec![
            comment(0, important, &split),
            comment(1, important, &agree),
            comment(2, important, &against),
        ];
        let report = work_out(&inputs(1, comments, topics()), &Rule::PRODUCT).unwrap();
        let ids: Vec<&str> = report.topics.iter().map(|t| t.id.as_str()).collect();
        assert_eq!((ids, report.order), (vec!["0_2", "0_1", "0_0"], order));
        assert_eq!(report.totals.importance.is_some(), important > 0);
        assert_eq!(report.comments[0].importance.is_some(), important > 0);
    }
}

/// More comments with enough consensus than fit: the most important are
/// offered, not the most agreed.
#[test]
fn importance_chooses_when_more_are_in_than_fit() {
    let n = 14;
    let comments = (0..n)
        // The later the comment, the more important and the less agreed.
        .map(|i| comment(i, i as u32, &[votes(80 - i as u32, 1 + i as u32 / 2, 0)]))
        .collect();
    let ids: Vec<i32> = (0..n).collect();
    let report = work_out(
        &inputs(1, comments, vec![topic(0, 0, &ids)]),
        &Rule::PRODUCT,
    )
    .unwrap();
    let t = &report.topics[0];
    let most_important_first: Vec<i32> = (0..n).rev().collect();
    assert_eq!(t.included, most_important_first);
    assert_eq!(t.offered(&report.rule), &most_important_first[..10]);
    assert!(t.chosen.narrative && t.chosen.statement);
}

#[test]
fn how_many_topics_get_a_narrative() {
    for (topics, narratives) in [
        (0, 0),
        (1, 1),
        (3, 3),
        (4, 3),
        (8, 3),
        (9, 3),
        (10, 4),
        (15, 5),
        (19, 7),
        (25, 9),
        (30, 10),
        (163, 10),
    ] {
        assert_eq!(Rule::PRODUCT.narratives(topics), narratives, "{topics}");
    }
}

#[test]
fn an_empty_conversation_and_one_without_groups_are_documents() {
    let mut empty = inputs(0, vec![], vec![]);
    empty.conversation.participants = 0;
    empty.conversation.first_vote_ms = None;
    empty.conversation.last_vote_ms = None;
    let report = work_out(&empty, &Rule::PRODUCT).unwrap();
    assert_eq!(report.totals.consensus, None);
    report.check().unwrap();

    let mut one = comment(0, 1, &[]);
    one.votes = votes(3, 0, 0);
    let report = work_out(
        &inputs(0, vec![one], vec![topic(0, 0, &[0])]),
        &Rule::PRODUCT,
    )
    .unwrap();
    assert_eq!(report.comments[0].consensus, None);
    assert_eq!(report.comments[0].inclusion, Inclusion::TooFewVotes);
    assert_eq!(report.topics[0].importance, Some(1.0 / 3.0));
    assert!(!report.topics[0].chosen.statement);
    report.check().unwrap();
}

#[test]
fn inputs_that_do_not_hold_together_are_refused() {
    let good = || {
        let comments = vec![
            comment(0, 1, &[votes(9, 1, 0)]),
            comment(1, 0, &[votes(1, 9, 0)]),
        ];
        inputs(1, comments, vec![topic(0, 0, &[0, 1])])
    };
    work_out(&good(), &Rule::PRODUCT).unwrap();
    type Change = (&'static str, fn(&mut Inputs));
    let changes: [Change; 12] = [
        ("more important than voters", |i| {
            i.comments[0].important = 11
        }),
        ("more group votes than members", |i| i.groups[0].members = 9),
        ("groups and everyone disagree on the sign", |i| {
            i.comments[0].votes = votes(1, 9, 0)
        }),
        ("a group's votes are missing", |i| {
            i.comments[0].groups.clear()
        }),
        ("more voters than participants", |i| {
            i.conversation.participants = 9
        }),
        ("comments out of order", |i| i.comments.swap(0, 1)),
        ("a comment without text", |i| {
            i.comments[0].text = " ".into()
        }),
        ("a topic's comment that is not there", |i| {
            i.topics[0].comments.push(7)
        }),
        ("a comment twice in a topic", |i| {
            i.topics[0].comments = vec![1, 1]
        }),
        ("a topic twice", |i| i.topics.push(topic(0, 0, &[1]))),
        ("a vote after the read", |i| i.read_at_ms = 1),
        ("no run", |i| i.run.job_id.clear()),
    ];
    for (what, change) in changes {
        let mut bad = good();
        change(&mut bad);
        assert!(work_out(&bad, &Rule::PRODUCT).is_err(), "{what}");
    }
    let both_ways = Rule {
        consensus: 0.5,
        ..Rule::PRODUCT
    };
    assert!(work_out(&good(), &both_ways).is_err());
}

/// A document whose numbers are not its counts', or with a field it does not
/// know, is refused.
#[test]
fn a_changed_document_is_refused() {
    let good = serde_json::to_value(report(THREE)).unwrap();
    let check = |v: Value| {
        serde_json::from_value::<Report>(v)
            .map_err(|e| e.to_string())
            .and_then(|r| r.check().map_err(|e| e.to_string()))
    };
    check(good.clone()).unwrap();
    for (pointer, value) in [
        ("/schema", Value::from("polis-topic-report/2")),
        ("/topics/0/importance", Value::from(0.9)),
        ("/topics/0/included", serde_json::json!([])),
        ("/comments/1/inclusion", Value::from("agree")),
        ("/comments/1/groups/0/agree", Value::from(2)),
        ("/comments/0/text", Value::from("Other words.")),
        ("/totals/votes", Value::from(1)),
        ("/groups/0/label", Value::from("B")),
        ("/rule/consensus", Value::from(0.7)),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(pointer).unwrap() = value;
        assert!(check(bad).is_err(), "{pointer}");
    }
    for object in [
        "",
        "/run",
        "/topics/0",
        "/comments/0",
        "/comments/0/votes",
        "/rule",
    ] {
        let mut bad = good.clone();
        bad.pointer_mut(object).unwrap()["more"] = Value::from(1);
        assert!(check(bad).is_err(), "{object}");
    }
}

/// A text goes only into the document it was written from, and rests only on
/// comments it may cite.
#[test]
fn texts_are_checked_against_their_document() {
    let whole = report(THREE);
    let at = whole
        .topics
        .iter()
        .position(|t| t.statement.is_some())
        .unwrap();
    let narrative = whole.topics[at].narrative.clone().unwrap();
    let statement = whole.topics[at].statement.clone().unwrap();
    let with = |n, s| whole.with_texts(n, s);
    let again = with(vec![narrative.clone()], vec![statement.clone()]).unwrap();
    assert_eq!(again, whole);
    // Without the texts it is still a whole document.
    let bare = with(vec![], vec![]).unwrap();
    assert_eq!(bare, whole.without_texts());
    bare.check().unwrap();

    assert!(with(vec![narrative.clone(), narrative.clone()], vec![]).is_err());
    let mut other = narrative.clone();
    other.made.numbers_sha256 = "1".repeat(64);
    assert!(with(vec![other], vec![]).is_err());
    let mut other = narrative.clone();
    other.topic = "9_9".into();
    assert!(with(vec![other], vec![]).is_err());
    // Comment 0 is of another topic.
    let mut other = narrative;
    other.lead.clauses[0].citations = vec![0];
    assert!(with(vec![other], vec![]).is_err());

    let mut other = statement.clone();
    other.sentences[0].clauses[0].citations.clear();
    assert!(with(vec![], vec![other]).is_err());
    // Comment 6 is of the topic and has too few votes to include.
    let mut other = statement.clone();
    other.sentences[0].clauses[0].citations = vec![6];
    assert!(with(vec![], vec![other]).is_err());
    let mut other = statement;
    other.offered.reverse();
    assert!(with(vec![], vec![other]).is_err());
}

#[test]
fn a_sentence_reads_as_one() {
    let whole = report(THREE);
    let narrative = whole
        .topics
        .iter()
        .find_map(|t| t.narrative.as_ref())
        .unwrap();
    assert_eq!(
        narrative.lead.text(),
        "All groups want the water tested, and all groups are against a car park on the bank."
    );
    let statement = whole
        .topics
        .iter()
        .find_map(|t| t.statement.as_ref())
        .unwrap();
    assert_eq!(
        statement.sentences[0].text(),
        "We want the water tested every week and more trees along the river."
    );
}
