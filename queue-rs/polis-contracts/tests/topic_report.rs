//! The topic report's contract and numbers (src/topic_report/), on a public
//! conversation and on a small made-up one with three groups and texts.
use polis_contracts::topic_report::{
    numbers::{consensus, consensus_either_way, distance, inclusion, same_side, side, work_out},
    Answer, CommentCounts, CommentInput, Conversation, GroupInput, GroupsText, Inclusion, Inputs,
    Made, MathResult, Narrative, Order, Report, Representative, Rule, Run, Sentence, Side,
    Statement, TextName, Texts, TopicInput, Votes,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

#[path = "support/topic_report_case.rs"]
mod case;

const BIODIVERSITY: &str = include_str!("fixtures/topic-report/biodiversity.inputs.json");
const PRODUCT: &str = include_str!("fixtures/topic-report/biodiversity.product.json");
const THREE: &str = include_str!("fixtures/topic-report/three-groups.case.json");
const READER: &str = include_str!("fixtures/topic-report/three-groups.reader.json");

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
        math: None,
        freshness: None,
        conversation: Conversation {
            title: "t".into(),
            participants: 1000,
            comments: CommentCounts {
                submitted: comments.len() as u32,
                ..CommentCounts::default()
            },
            first_vote_ms: Some(1),
            last_vote_ms: Some(2),
        },
        groups: (0..groups as u32)
            .map(|id| GroupInput {
                id,
                members: 100,
                representative: vec![],
            })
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

fn represents(comment: i32) -> Representative {
    Representative {
        comment,
        by: Answer::Agree,
    }
}

fn numbers(groups: usize, comments: Vec<CommentInput>, topics: Vec<TopicInput>) -> Report {
    work_out(&inputs(groups, comments, topics), &Rule::PRODUCT).unwrap()
}

/// How a text of this document was generated: placeholders.
fn made(of: &Report) -> Made {
    serde_json::from_value(case::made(0, &of.numbers_sha256().unwrap())).unwrap()
}

fn sentence(citations: &[i32]) -> Sentence {
    serde_json::from_value(json!({"clauses": [{"text": "Words.", "citations": citations}]}))
        .unwrap()
}

fn narrative(of: &Report, topic: &str, citations: &[i32]) -> Narrative {
    serde_json::from_value(json!({
        "topic": topic,
        "lead": sentence(citations),
        "paragraphs": [{"title": "Title", "sentences": [sentence(citations)]}],
        "made": made(of),
    }))
    .unwrap()
}

fn statement(of: &Report, topic: &str, citations: &[i32]) -> Statement {
    let offered = of.topics.iter().find(|t| t.id == topic).unwrap();
    serde_json::from_value(json!({
        "topic": topic,
        "sentences": [sentence(citations)],
        "offered": offered.offered(&of.rule),
        "made": made(of),
    }))
    .unwrap()
}

/// One sentence about each group that says these sides of one comment.
fn groups_text(of: &Report, comment: i32, sides: &[Side]) -> GroupsText {
    let labels = of.groups.iter().map(|g| &g.label);
    let sides: Vec<Value> = labels
        .clone()
        .zip(sides)
        .map(|(group, side)| json!({"group": group, "side": side}))
        .collect();
    let clause = json!({"text": "Words.", "claims": [{"comment": comment, "sides": sides}]});
    let groups: Vec<Value> = labels
        .map(|group| json!({"group": group, "sentences": [{"clauses": [clause]}]}))
        .collect();
    serde_json::from_value(json!({
        "groups": groups,
        "offered": of.groups_offered(),
        "made": made(of),
    }))
    .unwrap()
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
    let reader = report(THREE).for_reader(&BTreeSet::from([2]));
    let written = serde_json::to_string_pretty(&reader).unwrap() + "\n";
    assert!(written == READER, "the reader's form is not as recorded");
    assert_eq!(serde_json::from_str::<Report>(READER).unwrap(), reader);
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
    // Nor where a group is even or only passed: nobody can say it agrees.
    let most = votes(99, 0, 0);
    for (third, same) in [
        (votes(0, 0, 60), false),
        (votes(20, 20, 0), false),
        (votes(21, 20, 0), true),
    ] {
        let groups = [most, most, third];
        let included = inclusion(&groups, &[100; 3], &Rule::PRODUCT);
        assert_eq!((included, same_side(&groups)), (Inclusion::Agree, same));
        let flipped = groups.map(|v| votes(v.disagree, v.agree, v.pass));
        assert_eq!(same_side(&flipped), same);
    }
    // One group is not all groups, nor is none.
    assert!(same_side(&[most; 2]));
    assert!(!same_side(&[most]) && !same_side(&[]));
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

/// The rule says how many must have said important before anything is ordered
/// by it. Under that the marks order nothing, and no importance is given.
#[test]
fn importance_orders_from_as_many_marks_as_the_rule_says() {
    let comments = || {
        vec![
            comment(0, 0, &[votes(45, 5, 0)]),
            comment(1, 2, &[votes(44, 6, 0)]),
            comment(2, 1, &[votes(43, 7, 0)]),
        ]
    };
    let topics = || {
        vec![
            topic(0, 0, &[0, 1, 2]),
            topic(0, 1, &[0]),
            topic(0, 2, &[1]),
        ]
    };
    for (least, order, first, included, importance) in [
        (3, Order::Importance, "0_2", [1, 2, 0], Some(2.0 / 50.0)),
        (4, Order::Consensus, "0_1", [0, 1, 2], None),
    ] {
        let rule = Rule {
            importance_least: least,
            ..Rule::PRODUCT
        };
        let report = work_out(&inputs(1, comments(), topics()), &rule).unwrap();
        assert_eq!((report.order, report.topics[0].id.as_str()), (order, first));
        let all = report.topics.iter().find(|t| t.id == "0_0").unwrap();
        assert_eq!(all.included, included);
        assert_eq!(report.comments[1].importance, importance);
        assert_eq!(report.totals.importance.is_some(), importance.is_some());
        assert_eq!(
            (report.totals.important, report.comments[1].important),
            (3, 2)
        );
        report.check().unwrap();
    }
    assert_eq!(Rule::PRODUCT.importance_least, 1);
}

/// After importance: consensus either way, then votes, then the lower id for a
/// comment and the finer topic, then the lower cluster, for a topic.
#[test]
fn what_decides_between_equals() {
    let comments = || {
        vec![
            // Nobody said important. Comment 2 is 47 of 52 against, the others
            // are 46 of 52 for, and comment 1 has ten passes more.
            comment(0, 0, &[votes(45, 5, 0)]),
            comment(1, 0, &[votes(45, 5, 10)]),
            comment(2, 0, &[votes(4, 46, 0)]),
            comment(3, 0, &[votes(45, 5, 0)]),
        ]
    };
    let report = numbers(1, comments(), vec![topic(0, 0, &[0, 1, 2, 3])]);
    assert_eq!(report.topics[0].included, [2, 1, 0, 3]);
    let report = numbers(
        1,
        comments(),
        vec![
            topic(1, 0, &[0]),
            topic(0, 5, &[3]),
            topic(0, 1, &[1]),
            topic(1, 7, &[2]),
            topic(0, 4, &[0, 3]),
        ],
    );
    let ids: Vec<&str> = report.topics.iter().map(|t| t.id.as_str()).collect();
    // 0_4 has two comments' votes; 0_5 is finer than 1_0.
    assert_eq!(ids, ["1_7", "0_4", "0_1", "0_5", "1_0"]);
    let report = numbers(1, comments(), vec![topic(0, 5, &[0]), topic(0, 4, &[3])]);
    assert_eq!(report.topics[0].id, "0_4");
}

/// The smallest topic that holds it and more; of two as small, the finer, then
/// the lower cluster.
#[test]
fn the_topic_a_topic_is_inside() {
    let comments = (0..6).map(|i| comment(i, 0, &[votes(9, 1, 0)])).collect();
    let report = numbers(
        1,
        comments,
        vec![
            topic(0, 0, &[0]),
            topic(1, 0, &[0, 1, 2, 3, 4]),
            topic(2, 0, &[0, 1, 2]),
            topic(1, 3, &[0, 1, 3]),
            topic(1, 2, &[0, 1, 4]),
            topic(3, 0, &[1, 5]),
        ],
    );
    let inside = |id: &str| {
        let topic = report.topics.iter().find(|t| t.id == id).unwrap();
        topic.inside.clone()
    };
    assert_eq!(inside("0_0").as_deref(), Some("1_2"));
    assert_eq!(inside("2_0").as_deref(), Some("1_0"));
    assert_eq!((inside("1_0"), inside("3_0")), (None, None));
}

/// A statement is for a topic that gets a narrative and has three comments to
/// include: four topics, three narratives.
#[test]
fn which_texts_a_topic_gets() {
    let comments = (0..12)
        // The lower the comment, the more important.
        .map(|i| comment(i, 30 - i as u32, &[votes(48, 2, 0)]))
        .collect();
    let topics = (0..4u32)
        .map(|k| topic(0, k, &[k as i32 * 3, k as i32 * 3 + 1, k as i32 * 3 + 2]))
        .collect();
    let mut inputs = inputs(1, comments, topics);
    inputs.comments[4] = comment(4, 26, &[votes(25, 25, 0)]);
    let report = work_out(&inputs, &Rule::PRODUCT).unwrap();
    let chosen: Vec<(&str, usize, bool, bool)> = report
        .topics
        .iter()
        .map(|t| {
            let c = t.chosen;
            (t.id.as_str(), t.included.len(), c.narrative, c.statement)
        })
        .collect();
    assert_eq!(
        chosen,
        [
            ("0_0", 3, true, true),
            ("0_1", 2, true, false),
            ("0_2", 3, true, true),
            ("0_3", 3, false, false),
        ]
    );
    // A text the rule does not give is refused.
    let put = |narratives, statements| {
        let texts = Texts {
            how_groups_differ: None,
            narratives,
            statements,
        };
        report.with_texts(texts).map_err(|e| e.0)
    };
    let refused = |topic: &str| Err(format!("{topic}: the rule gives this topic none"));
    put(vec![narrative(&report, "0_1", &[3])], vec![]).unwrap();
    put(vec![], vec![statement(&report, "0_2", &[6])]).unwrap();
    let fourth = put(vec![narrative(&report, "0_3", &[9])], vec![]);
    assert_eq!(fourth, refused("0_3 narrative"));
    let fourth = put(vec![], vec![statement(&report, "0_3", &[9])]);
    assert_eq!(fourth, refused("0_3 statement"));
    let too_few = put(vec![], vec![statement(&report, "0_1", &[3])]);
    assert_eq!(too_few, refused("0_1 statement"));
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
    let changes: &[Change] = &[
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
        ("a representative comment that is not there", |i| {
            i.groups[0].representative = vec![represents(7)]
        }),
        ("a representative comment twice", |i| {
            i.groups[0].representative = vec![represents(0), represents(0)]
        }),
        ("no run", |i| i.run.job_id.clear()),
        ("more passes in the groups than in all", |i| {
            i.comments[0].groups[0].pass = 1
        }),
        ("votes, and no times of votes", |i| {
            i.conversation.first_vote_ms = None;
            i.conversation.last_vote_ms = None;
        }),
        ("more members than participants", |i| {
            i.conversation.participants = 99
        }),
        ("more comments than were submitted", |i| {
            i.conversation.comments.submitted = 1
        }),
        ("one moderated out that was not submitted", |i| {
            i.conversation.comments.moderated_out = 1
        }),
        ("one waiting that was not submitted", |i| {
            i.conversation.comments.waiting = 1
        }),
        ("a math result of no environment", |i| {
            i.math = Some(MathResult {
                env: " ".into(),
                tick: 1,
            })
        }),
    ];
    for (what, change) in changes {
        let mut bad = good();
        change(&mut bad);
        assert!(work_out(&bad, &Rule::PRODUCT).is_err(), "{what}");
    }
    // Fewer than were submitted is as it should be: one can be muted, say.
    let mut more = good();
    more.conversation.comments = CommentCounts {
        submitted: 9,
        moderated_out: 4,
        waiting: 2,
    };
    let report = work_out(&more, &Rule::PRODUCT).unwrap();
    assert_eq!(report.conversation.comments, more.conversation.comments);
    for bad in [
        Rule {
            consensus: 0.5,
            ..Rule::PRODUCT
        },
        Rule {
            importance_least: 0,
            ..Rule::PRODUCT
        },
        Rule {
            split_within: 0.5,
            ..Rule::PRODUCT
        },
    ] {
        assert!(work_out(&good(), &bad).is_err(), "{bad:?}");
    }
    // As many groups as there are letters, ascending by id.
    let groups = |n: usize| {
        let mut inputs = inputs(n, vec![], vec![]);
        inputs.conversation.participants = 100 * n as u32;
        inputs
    };
    let report = work_out(&groups(26), &Rule::PRODUCT).unwrap();
    assert_eq!(report.groups[25].label, "Z");
    assert!(work_out(&groups(27), &Rule::PRODUCT).is_err());
    let mut swapped = groups(2);
    swapped.groups.swap(0, 1);
    assert!(work_out(&swapped, &Rule::PRODUCT).is_err());
}

/// Votes read with the wrong sign say the opposite of the math, which read
/// them by itself, about the comments that represent the groups.
#[test]
fn votes_read_with_a_flipped_sign_are_refused() {
    fn flip(v: &mut Votes) {
        std::mem::swap(&mut v.agree, &mut v.disagree);
    }
    for (case, all) in [(BIODIVERSITY, 10), (THREE, 5)] {
        let good = report(case).inputs().unwrap();
        let mut flipped = good.clone();
        for c in &mut flipped.comments {
            flip(&mut c.votes);
            c.groups.iter_mut().for_each(flip);
        }
        let why = work_out(&flipped, &Rule::PRODUCT).unwrap_err().0;
        assert!(why.starts_with(&format!("{all} of {all} rep")), "{why}");
        // Only the groups' votes: they are more than everyone's.
        let mut groups = good;
        for c in &mut groups.comments {
            c.groups.iter_mut().for_each(flip);
        }
        let why = work_out(&groups, &Rule::PRODUCT).unwrap_err().0;
        assert!(why.ends_with("more than everyone's"), "{why}");
    }
    // Two of four may go against it, the math being older than the votes, and
    // three may not.
    let comments = (0..4)
        .map(|i| comment(i, 0, &[votes(30, 10, 0), votes(10, 30, 0)]))
        .collect();
    let mut inputs = inputs(2, comments, vec![]);
    let by = |against: i32| {
        (0..4)
            .map(|comment| Representative {
                comment,
                by: if comment < against {
                    Answer::Disagree
                } else {
                    Answer::Agree
                },
            })
            .collect()
    };
    for (against, holds) in [(0, true), (2, true), (3, false)] {
        inputs.groups[0].representative = by(against);
        let report = work_out(&inputs, &Rule::PRODUCT);
        assert_eq!(report.is_ok(), holds, "{against}");
    }
    // Those whose votes say neither do not count, for or against: 2 and 3.
    for neither in [2, 3] {
        let votes = [votes(20, 20, 0), votes(7, 7, 1)];
        inputs.comments[neither] = comment(neither as i32, 0, &votes);
    }
    for (against, holds) in [(0, true), (1, true), (2, false)] {
        inputs.groups[0].representative = by(against);
        let report = work_out(&inputs, &Rule::PRODUCT);
        assert_eq!(report.is_ok(), holds, "{against} of two that count");
    }
    inputs.groups[0].representative = by(4).split_off(2);
    work_out(&inputs, &Rule::PRODUCT).unwrap();
    // With one group there is nobody to stand out from.
    inputs.groups.truncate(1);
    inputs
        .comments
        .iter_mut()
        .for_each(|c| c.groups.truncate(1));
    work_out(&inputs, &Rule::PRODUCT).unwrap();
}

/// The math says "disagree" of a small group in which all four agree, where
/// 50 of 52 others do: its test adds one to every count. That is not a flip.
#[test]
fn the_maths_own_answer_is_not_taken_for_a_flipped_sign() {
    let mut inputs = inputs(
        2,
        vec![comment(0, 0, &[votes(4, 0, 0), votes(50, 2, 0)])],
        vec![],
    );
    let by = |by| vec![Representative { comment: 0, by }];
    inputs.groups[0].representative = by(Answer::Disagree);
    work_out(&inputs, &Rule::PRODUCT).unwrap();
    inputs.groups[0].representative = by(Answer::Agree);
    assert!(work_out(&inputs, &Rule::PRODUCT).is_err());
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
        ("/apart", serde_json::json!([])),
        ("/comments/3/distance", Value::from(0.1)),
        ("/comments/3/sides/1", Value::from("agrees")),
        ("/rule/consensus", Value::from(0.7)),
        ("/held_back", Value::from(1)),
        ("/math/tick", Value::from(1)),
        ("/topics/1/narrative/lead", Value::Null),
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
        "/math",
        "/how_groups_differ/made/instructions",
    ] {
        let mut bad = good.clone();
        bad.pointer_mut(object).unwrap()["more"] = Value::from(1);
        assert!(check(bad).is_err(), "{object}");
    }
}

/// A text goes only into the document it was written from, rests only on
/// comments it may cite, and is whole.
#[test]
fn texts_are_checked_against_their_document() {
    let whole = report(THREE);
    let topic = whole.topics.iter().find(|t| t.id == "1_1").unwrap();
    let narrative = topic.narrative.clone().unwrap();
    let statement = topic.statement.clone().unwrap();
    let with = |narratives, statements| {
        whole.with_texts(Texts {
            how_groups_differ: whole.how_groups_differ.clone(),
            narratives,
            statements,
        })
    };
    let again = with(vec![narrative.clone()], vec![statement.clone()]).unwrap();
    assert_eq!(again, whole);
    // Without the texts it is still a whole document.
    let bare = whole.with_texts(Texts::default()).unwrap();
    assert_eq!(bare, whole.without_texts());
    bare.check().unwrap();

    assert!(with(vec![narrative.clone(), narrative.clone()], vec![]).is_err());
    assert!(with(vec![], vec![statement.clone(), statement.clone()]).is_err());
    type Change<T> = (&'static str, fn(&mut T));
    let changes: &[Change<Narrative>] = &[
        ("another document", |n| {
            n.made.numbers_sha256 = "1".repeat(64)
        }),
        ("no such topic", |n| n.topic = "9_9".into()),
        ("no lead", |n| n.lead = None),
        ("a lead that cites another topic's comment", |n| {
            n.lead = Some(sentence(&[0]))
        }),
        ("a paragraph that cites another topic's comment", |n| {
            n.paragraphs[0].sentences[1] = sentence(&[0])
        }),
        ("a comment twice in a clause", |n| {
            n.lead = Some(sentence(&[2, 2]))
        }),
        ("a clause that cites nothing", |n| {
            n.lead = Some(sentence(&[]))
        }),
        ("a sentence with no clause", |n| {
            n.paragraphs[0].sentences[0].clauses.clear()
        }),
        ("a clause with no text", |n| {
            n.paragraphs[0].sentences[0].clauses[0].text = " ".into()
        }),
        ("no paragraph", |n| n.paragraphs.clear()),
        ("a paragraph with no title", |n| {
            n.paragraphs[0].title = " ".into()
        }),
        ("a paragraph with no sentence", |n| {
            n.paragraphs[0].sentences.clear()
        }),
    ];
    for (what, change) in changes {
        let mut bad = narrative.clone();
        change(&mut bad);
        assert!(with(vec![bad], vec![]).is_err(), "{what}");
    }
    let changes: &[Change<Statement>] = &[
        ("another document", |s| {
            s.made.numbers_sha256 = "1".repeat(64)
        }),
        ("no such topic", |s| s.topic = "9_9".into()),
        ("a clause that cites nothing", |s| {
            s.sentences[0].clauses[0].citations.clear()
        }),
        // Comment 6 is of the topic and has too few votes to include.
        ("a comment of the topic it was not given", |s| {
            s.sentences[0].clauses[0].citations = vec![6]
        }),
        ("a comment twice in a clause", |s| {
            s.sentences[0].clauses[0].citations = vec![2, 2]
        }),
        ("given in another order", |s| s.offered.reverse()),
        ("no sentence", |s| s.sentences.clear()),
    ];
    for (what, change) in changes {
        let mut bad = statement.clone();
        change(&mut bad);
        assert!(with(vec![], vec![bad]).is_err(), "{what}");
    }
    let changes: &[Change<Made>] = &[
        ("the request's digest", |m| m.prompt_sha256 = "0".repeat(63)),
        ("a digest in capitals", |m| m.prompt_sha256 = "A".repeat(64)),
        ("the instructions' digest", |m| {
            m.instructions.sha256 = "g".repeat(64)
        }),
        ("the instructions' version", |m| {
            m.instructions.version.clear()
        }),
        ("the job", |m| m.job_id = " ".into()),
        ("the provider", |m| m.provider.clear()),
        ("the model", |m| m.model.clear()),
        ("the effort", |m| m.effort.clear()),
        ("thinking", |m| {
            m.thinking_tokens = Some(m.output_tokens + 1)
        }),
        ("no start", |m| m.started_at_ms = 0),
        ("an end before the start", |m| {
            m.finished_at_ms = m.started_at_ms - 1
        }),
    ];
    for (what, change) in changes {
        let mut bad = narrative.clone();
        change(&mut bad.made);
        assert!(with(vec![bad], vec![]).is_err(), "{what}");
    }
    let mut good = narrative.clone();
    good.made.thinking_tokens = None;
    with(vec![good], vec![]).unwrap();
    // A stored text under another topic than its own.
    let mut moved = whole.clone();
    let at = |id: &str| whole.topics.iter().position(|t| t.id == id).unwrap();
    moved.topics[at("0_1")].narrative = Some(narrative);
    assert!(moved.check().unwrap_err().0.contains("it is of topic 1_1"));
    let mut moved = whole.clone();
    moved.topics[at("0_1")].statement = Some(statement);
    assert!(moved.check().unwrap_err().0.contains("it is of topic 1_1"));
}

/// Whoever serves the document keeps the texts that hold, and is told which do
/// not and why.
#[test]
fn a_text_that_does_not_hold_leaves_the_others_in() {
    let whole = report(THREE);
    let topic = whole.topics.iter().find(|t| t.id == "1_1").unwrap();
    let narrative = topic.narrative.clone().unwrap();
    let statement = topic.statement.clone().unwrap();
    let groups = whole.how_groups_differ.clone().unwrap();
    let texts = || Texts {
        how_groups_differ: Some(groups.clone()),
        narratives: vec![narrative.clone()],
        statements: vec![statement.clone()],
    };
    let (all, left_out) = whole.with_texts_that_hold(texts()).unwrap();
    assert_eq!((all, left_out), (whole.clone(), vec![]));
    let older = "1".repeat(64);
    let one_left_out = |texts: Texts, name: TextName| {
        let (with, left_out) = whole.with_texts_that_hold(texts.clone()).unwrap();
        with.check().unwrap();
        let [out] = left_out.as_slice() else {
            panic!("{left_out:?}");
        };
        assert_eq!(out.text, name);
        assert!(out.why.0.contains("another document"), "{}", out.why);
        assert_eq!(whole.with_texts(texts).unwrap_err(), out.why);
        with
    };
    let mut one = texts();
    one.how_groups_differ.as_mut().unwrap().made.numbers_sha256 = older.clone();
    let with = one_left_out(one, TextName::HowGroupsDiffer);
    let mut expected = whole.clone();
    expected.how_groups_differ = None;
    assert_eq!(with, expected);

    // The older of two narratives comes first, and the one that holds is in.
    let at = whole.topics.iter().position(|t| t.id == "1_1").unwrap();
    let mut one = texts();
    one.narratives.insert(0, narrative.clone());
    one.narratives[0].made.numbers_sha256 = older.clone();
    let with = one_left_out(one, TextName::Narrative("1_1".into()));
    assert_eq!(with, whole);

    let mut one = texts();
    one.statements[0].made.numbers_sha256 = older;
    let with = one_left_out(one, TextName::Statement("1_1".into()));
    assert_eq!(with.topics[at].narrative, Some(narrative.clone()));
    assert_eq!(with.topics[at].statement, None);

    // Of two that hold, the first is in.
    let mut two = texts();
    let mut second = narrative.clone();
    second.lead = Some(sentence(&[4]));
    two.narratives.push(second);
    let (with, left_out) = whole.with_texts_that_hold(two).unwrap();
    assert_eq!((with, left_out.len()), (whole.clone(), 1));
}

/// The ids of comments in a document: in every list, citation and claim.
fn ids(v: &Value, out: &mut BTreeSet<i64>) {
    match v {
        Value::Array(all) => all.iter().for_each(|v| match v.as_i64() {
            Some(id) => _ = out.insert(id),
            None => ids(v, out),
        }),
        Value::Object(all) => all.iter().for_each(|(key, v)| match v.as_i64() {
            Some(id) if key == "comment" => _ = out.insert(id),
            _ => ids(v, out),
        }),
        _ => {}
    }
}

/// A comment held back now takes its words, its votes, its id and every
/// sentence that cites it with it, and changes nothing else.
#[test]
fn a_reader_gets_the_stored_document_without_the_comments_held_back() {
    let whole = report(THREE);
    let back = |ids: &[i32]| whole.for_reader(&BTreeSet::from_iter(ids.iter().copied()));
    assert_eq!(back(&[]), whole);
    assert_eq!(back(&[99]), whole);
    for c in &whole.comments {
        let reader = back(&[c.id]);
        let value = serde_json::to_value(&reader).unwrap();
        let mut left = BTreeSet::new();
        ids(&value, &mut left);
        left.extend(reader.comments.iter().map(|c| i64::from(c.id)));
        assert!(!left.contains(&i64::from(c.id)), "comment {}", c.id);
        assert_eq!(left.len(), whole.comments.len() - 1);
        assert!(!value.to_string().contains(&c.text));
        assert_eq!(reader.held_back, 1);
        assert!(reader.check().unwrap_err().0.contains("reader's form"));
        // Put the comments, the lists and the texts back: it is the stored one.
        let mut same = reader;
        same.held_back = 0;
        same.comments = whole.comments.clone();
        same.apart = whole.apart.clone();
        same.how_groups_differ = whole.how_groups_differ.clone();
        for (group, stored) in same.groups.iter_mut().zip(&whole.groups) {
            group.representative = stored.representative.clone();
        }
        for (topic, stored) in same.topics.iter_mut().zip(&whole.topics) {
            topic.comments = stored.comments.clone();
            topic.included = stored.included.clone();
            topic.narrative = stored.narrative.clone();
            topic.statement = stored.statement.clone();
        }
        assert_eq!(same, whole);
    }
    // More than one, at once or one after the other.
    let two = back(&[2, 5]);
    assert_eq!(two.held_back, 2);
    assert_eq!(back(&[2]).for_reader(&BTreeSet::from([2, 5])), two);

    // The lead rests on 2 and 1; the first paragraph's sentences on 2, then on
    // 4 and 5; the second paragraph on 6.
    let texts = |held_back: &[i32]| {
        let reader = back(held_back);
        let topic = reader.topics.into_iter().find(|t| t.id == "1_1").unwrap();
        (topic.narrative, topic.statement, reader.how_groups_differ)
    };
    let (narrative, statement, groups) = texts(&[1]);
    let narrative = narrative.unwrap();
    assert_eq!(narrative.lead, None);
    let of = |of: &Report| {
        let topic = of.topics.iter().find(|t| t.id == "1_1").unwrap();
        topic.narrative.clone().unwrap()
    };
    let stored = of(&whole);
    assert_eq!(
        (
            stored.paragraphs.len(),
            stored.paragraphs[0].sentences.len()
        ),
        (2, 2)
    );
    assert_eq!(narrative.paragraphs, stored.paragraphs);
    let statement = statement.unwrap();
    assert_eq!(
        (statement.sentences.len(), statement.offered),
        (1, vec![2, 4, 5])
    );
    assert_eq!(groups, whole.how_groups_differ);
    // A paragraph that loses one of its sentences goes whole, title and all,
    // whichever it was. The lead and the other paragraph stay.
    for lost in [4, 5] {
        let left = of(&back(&[lost]));
        assert_eq!(left.lead, stored.lead);
        assert_eq!(left.paragraphs, stored.paragraphs[1..]);
    }
    let (narrative, statement, _) = texts(&[2]);
    let narrative = narrative.unwrap();
    assert_eq!(narrative.lead, None);
    assert_eq!(narrative.paragraphs, stored.paragraphs[1..]);
    // A statement keeps its other sentence.
    assert_eq!(statement.unwrap().sentences.len(), 1);
    // With no lead and no paragraph there is no narrative; with one there is.
    let (narrative, statement, _) = texts(&[2, 6]);
    assert_eq!(narrative, None);
    assert_eq!(statement.unwrap().sentences.len(), 1);
    let narrative = texts(&[4, 6]).0.unwrap();
    assert!(narrative.lead.is_some() && narrative.paragraphs.is_empty());
    assert_eq!(texts(&[1, 4]).1, None);
    // Group B's sentence rests on 3 and 5, Group A's on 3.
    let groups = texts(&[5]).2.unwrap();
    let sentences: Vec<usize> = groups.groups.iter().map(|g| g.sentences.len()).collect();
    assert_eq!((sentences, groups.offered), (vec![1, 0, 0], vec![3, 7]));
    assert_eq!(texts(&[3]).2, None);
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
        narrative.lead.as_ref().unwrap().text(),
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

/// A side against its definition in whole numbers: the share of Beta(a + 1,
/// d + 1) below one half is the number of ways `a + 1` or more of `a + d + 1`
/// throws are heads, over two to the number of throws.
#[test]
fn a_side_is_a_90_percent_interval_clear_of_one_half() {
    let ways = |n: u32, least: u32| -> u128 {
        let (mut c, mut sum) = (1u128, 0u128);
        for k in 0..=n {
            if k >= least {
                sum += c;
            }
            c = c * u128::from(n - k) / u128::from(k + 1);
        }
        sum
    };
    let mut seen = std::collections::HashMap::new();
    for a in 0..40u32 {
        for d in 0..40u32 {
            let n = a + d + 1;
            let under = |more: u32| ways(n, more + 1) * 20 < 1u128 << n;
            let want = match (under(a), under(d)) {
                (true, false) => Side::Agrees,
                (false, true) if a == 0 => Side::NobodyAgreed,
                (false, true) => Side::Disagrees,
                // Were all its agrees and disagrees the same: n throws, all heads.
                (false, false) if 20 >= 1u128 << n => Side::TooFewVotes,
                // Between 40% and 60%.
                (false, false) if 5 * a.abs_diff(d) <= a + d => Side::Split,
                (false, false) => Side::Neither,
                _ => panic!("both sides"),
            };
            assert_eq!(side(&votes(a, d, 3), &Rule::PRODUCT), want, "{a} {d}");
            *seen.entry(want).or_insert(0) += 1;
        }
    }
    assert_eq!(seen.len(), 6);
    // The smallest counts that say anything, and large ones.
    let at = |a, d| side(&votes(a, d, 9), &Rule::PRODUCT);
    assert_eq!((at(3, 0), at(4, 0)), (Side::TooFewVotes, Side::Agrees));
    assert_eq!(
        (at(0, 3), at(0, 4)),
        (Side::TooFewVotes, Side::NobodyAgreed)
    );
    assert_eq!((at(0, 0), at(1, 1)), (Side::TooFewVotes, Side::TooFewVotes));
    for (a, d) in [(2, 2), (3, 2), (6, 4), (7, 9)] {
        assert_eq!((at(a, d), at(d, a)), (Side::Split, Side::Split), "{a} {d}");
    }
    for (a, d) in [(3, 1), (5, 1), (7, 2), (8, 3), (11, 5)] {
        assert_eq!(
            (at(a, d), at(d, a)),
            (Side::Neither, Side::Neither),
            "{a} {d}"
        );
    }
    assert_eq!(at(50_000, 50_000), Side::Split);
    assert_eq!(at(50_200, 49_800), Side::Split);
    assert_eq!(at(50_400, 49_600), Side::Agrees);
    assert_eq!(at(49_600, 50_400), Side::Disagrees);
    assert_eq!(at(1_000_000, 0), Side::Agrees);
}

/// Furthest apart first; not a comment all groups are clearly on one side of,
/// nor one with enough consensus, nor one some group has hardly voted on; and
/// at most as many as the rule takes.
#[test]
fn the_comments_the_groups_are_furthest_apart_on() {
    let comments = vec![
        comment(0, 0, &[votes(90, 5, 0), votes(50, 40, 0)]),
        comment(1, 0, &[votes(90, 5, 0), votes(5, 90, 0)]),
        comment(2, 0, &[votes(90, 5, 0), votes(60, 30, 0)]),
        comment(3, 0, &[votes(90, 5, 0), votes(0, 4, 0)]),
        comment(4, 0, &[votes(0, 90, 0), votes(10, 80, 0)]),
        comment(5, 0, &[votes(5, 90, 0), votes(80, 10, 0)]),
    ];
    let mut inputs = inputs(2, comments, vec![]);
    inputs.groups[1].representative = vec![represents(4), represents(5)];
    let report = work_out(&inputs, &Rule::PRODUCT).unwrap();
    assert_eq!(report.apart, [1, 5, 0]);
    assert_eq!(report.groups_offered(), [4, 5, 1, 0]);
    let far = report.comments[1].distance.unwrap();
    assert!((far - (91.0 / 97.0 - 6.0 / 97.0)).abs() < 1e-15);
    assert_eq!(
        report.comments[4].sides,
        [Side::NobodyAgreed, Side::Disagrees]
    );
    assert_eq!(
        (distance(&[]), distance(&[votes(3, 1, 0)])),
        (None, Some(0.0))
    );
    let two = Rule {
        apart_most: 2,
        ..Rule::PRODUCT
    };
    assert_eq!(work_out(&inputs, &two).unwrap().apart, [1, 5]);
}

/// Groups of three and five people can hardly be on a side at all. The
/// comments they oppose each other on are taken, not the one all agree with.
#[test]
fn small_groups_can_be_apart() {
    let comments = vec![
        comment(0, 0, &[votes(3, 0, 0), votes(0, 3, 0)]),
        comment(1, 0, &[votes(3, 0, 0), votes(1, 4, 0)]),
        comment(2, 0, &[votes(3, 0, 0), votes(5, 0, 0)]),
    ];
    let mut small = inputs(2, comments, vec![]);
    small.groups[0].members = 3;
    small.groups[1].members = 5;
    let report = work_out(&small, &Rule::PRODUCT).unwrap();
    assert_eq!(report.apart, [0, 1]);
    assert_eq!(report.comments[2].sides, [Side::TooFewVotes, Side::Agrees]);
    // Everyone in Group A agreed. The text may say only that they are few.
    let says = |a, b| {
        let text = groups_text(&report, 0, &[a, b]);
        let texts = Texts {
            how_groups_differ: Some(text),
            ..Texts::default()
        };
        report.with_texts(texts).is_ok()
    };
    let few = Side::TooFewVotes;
    assert!(says(few, few));
    for claimed in [Side::Split, Side::Neither, Side::Agrees] {
        assert!(!says(claimed, few), "{claimed:?}");
    }
}

/// Where no group is on a side the comment is in by its distance, unless they
/// all lean the same way. Of two as far, the one with more votes, then the
/// lower id. One group is not apart.
#[test]
fn which_comments_count_as_apart() {
    let even = votes(20, 20, 0);
    let comments = || {
        vec![
            comment(0, 0, &[even, even]),
            comment(1, 0, &[votes(60, 30, 0), votes(50, 25, 0)]),
            comment(2, 0, &[votes(30, 60, 0), votes(0, 5, 0)]),
            comment(3, 0, &[votes(22, 18, 0), votes(18, 22, 0)]),
            comment(4, 0, &[votes(18, 22, 0), votes(22, 18, 0)]),
            comment(5, 0, &[votes(22, 18, 1), votes(18, 22, 0)]),
            // Clear in one group and a lean in the other, enough consensus.
            comment(6, 0, &[votes(95, 2, 0), votes(9, 4, 0)]),
            // Nobody is against it, or for it, and few say so.
            comment(7, 0, &[votes(2, 0, 4), votes(1, 0, 4)]),
            comment(8, 0, &[votes(0, 1, 4), votes(0, 2, 4)]),
            // Both lean the same way, and their votes cannot say so clearly.
            comment(9, 0, &[votes(24, 16, 0), votes(11, 10, 0)]),
            // As much the same way, and clear in one group.
            comment(10, 0, &[votes(9, 1, 0), votes(2, 0, 4)]),
            comment(11, 0, &[votes(0, 2, 4), votes(1, 8, 0)]),
            // Nobody is against it, and one group leans no way.
            comment(12, 0, &[votes(2, 0, 4), votes(0, 0, 5)]),
            // Nobody in the second group agreed, clearly.
            comment(13, 0, &[votes(5, 8, 0), votes(0, 6, 0)]),
        ]
    };
    let report = numbers(2, comments(), vec![]);
    let sides = |id: usize| report.comments[id].sides.clone();
    assert_eq!(sides(0), [Side::Split, Side::Split]);
    assert_eq!(sides(1), [Side::Agrees, Side::Agrees]);
    assert_eq!(sides(2), [Side::Disagrees, Side::NobodyAgreed]);
    assert_eq!(sides(6), [Side::Agrees, Side::Neither]);
    let not_enough = |id: usize| report.comments[id].inclusion == Inclusion::NotEnough;
    assert!((0..14).all(|id| not_enough(id) != (id == 6)));
    let few = Side::TooFewVotes;
    assert_eq!((sides(7), sides(8)), (vec![few; 2], vec![few; 2]));
    assert_eq!(sides(9), [Side::Split, Side::Split]);
    assert_eq!(
        (sides(10), sides(11)),
        (vec![Side::Agrees, few], vec![few, Side::Disagrees])
    );
    assert_eq!(sides(13), [Side::Neither, Side::NobodyAgreed]);
    assert_eq!(report.apart, [13, 12, 5, 3, 4, 10, 11, 0]);
    let one = numbers(1, vec![comment(0, 0, &[even])], vec![]);
    assert_eq!(one.comments[0].inclusion, Inclusion::NotEnough);
    assert!(one.apart.is_empty());
}

/// What is said of a group is what its votes say, for every group, or the
/// text is refused.
#[test]
fn what_is_said_of_a_group_is_checked_against_its_votes() {
    let whole = report(THREE);
    let good = whole.how_groups_differ.clone().unwrap();
    let with = |text| {
        whole.with_texts(Texts {
            how_groups_differ: Some(text),
            ..Texts::default()
        })
    };
    with(good.clone()).unwrap();
    type Change = (&'static str, fn(&mut GroupsText));
    let changes: &[Change] = &[
        ("a side the votes do not say", |t| {
            t.groups[0].sentences[0].clauses[0].claims[0].sides[2].side = Side::Agrees
        }),
        ("somebody agreed", |t| {
            t.groups[0].sentences[0].clauses[0].claims[0].sides[1].side = Side::NobodyAgreed
        }),
        ("a group is left out of a claim", |t| {
            t.groups[0].sentences[0].clauses[0].claims[0]
                .sides
                .truncate(2)
        }),
        ("a group twice in a claim", |t| {
            let sides = &mut t.groups[0].sentences[0].clauses[0].claims[0].sides;
            sides[2] = sides[0].clone();
        }),
        ("a comment it was not given", |t| {
            t.groups[0].sentences[0].clauses[0].claims[0].comment = 6
        }),
        ("a clause without a claim", |t| {
            t.groups[0].sentences[0].clauses[0].claims.clear()
        }),
        ("a comment twice in a clause", |t| {
            let claims = &mut t.groups[0].sentences[0].clauses[0].claims;
            claims.push(claims[0].clone());
        }),
        ("a clause with no text", |t| {
            t.groups[0].sentences[0].clauses[0].text = " ".into()
        }),
        ("a sentence with no clause", |t| {
            t.groups[0].sentences[0].clauses.clear()
        }),
        ("given other comments", |t| _ = t.offered.pop()),
        ("the groups out of order", |t| t.groups.swap(0, 1)),
        ("a group missing", |t| t.groups.truncate(2)),
        ("no sentence at all", |t| {
            t.groups.iter_mut().for_each(|g| g.sentences.clear())
        }),
        ("written from another document", |t| {
            t.made.numbers_sha256 = "1".repeat(64)
        }),
    ];
    for (what, change) in changes {
        let mut bad = good.clone();
        change(&mut bad);
        assert!(with(bad).is_err(), "{what}");
    }
    // What is said may be less than what the votes say, in two ways only.
    let all = [
        Side::Agrees,
        Side::Disagrees,
        Side::NobodyAgreed,
        Side::Split,
        Side::Neither,
        Side::TooFewVotes,
    ];
    for is in all {
        for claimed in all {
            let less = [
                (Side::NobodyAgreed, Side::Disagrees),
                (Side::Split, Side::Neither),
            ];
            let holds = is == claimed || less.contains(&(is, claimed));
            assert_eq!(is.bears_out(claimed), holds, "{is:?} {claimed:?}");
        }
    }
    // One group has no other to differ from.
    let mut one = inputs(1, vec![comment(0, 0, &[votes(9, 1, 0)])], vec![]);
    one.groups[0].representative = vec![represents(0)];
    let one = work_out(&one, &Rule::PRODUCT).unwrap();
    let texts = Texts {
        how_groups_differ: Some(groups_text(&one, 0, &[Side::Agrees])),
        ..Texts::default()
    };
    let why = one.with_texts(texts).unwrap_err().0;
    assert!(why.contains("no two groups"), "{why}");
    assert_eq!(
        good.groups[1].sentences[0].text(),
        "Group B would let dogs run, and is split on publishing what the cleaning costs, \
         which the other groups want."
    );
}
