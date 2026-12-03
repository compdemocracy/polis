//! The vote shadow's draw from stored scores, whole: the listed codes read,
//! the loader on its own login and connection, a result stored and noticed,
//! and the copy's line. The scores are in a database built by the release
//! migrations (the loader's own tests build it); the votes are in the vote
//! writer's fixture. The stored bytes are the committed ones the scores side
//! writes for the fixture's own priorities.
//!
//! Every valid fixture vote is written through `append`, the writer's own
//! sign-aware path (the vote-sign rules); no vote value is ever logged.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::database_tests::{connector, fixture, observer_for};
use super::*;
use crate::routing_weights::load::{Chain, LogSink};
use crate::routing_weights::load_database_tests::{At, Db, ENV, insert_output};
use crate::routing_weights::start::tests::{conversations, digest, lines};
use crate::routing_weights::start::{Start, StoredScores};
use observe::compare::{Compare, ROUTING_KEYS, STORED_KEYS, Stored};
use polis_routing_draw::chain::{NOTIFY_CHANNEL, Notice};
use std::time::Instant;

type Lines = Arc<Mutex<Vec<Value>>>;

/// The fixture's conversation, under the math label the shadow reads.
fn chain() -> Chain {
    Chain {
        zid: 1,
        math_env: "test".into(),
        rule_digest: digest(),
    }
}

/// The committed bytes for the fixture's own priorities.
fn small() -> Vec<u8> {
    conversations()
        .into_iter()
        .find(|c| c.name == "small")
        .unwrap()
        .stored
}

/// Stores one result at math update `order_key` and sends its notice, as the
/// job does once its result is committed.
fn store(scores: &Db, job: u8, order_key: i64) {
    let chain = chain();
    let mut su = scores.su();
    let at = At {
        chain: &chain,
        root: 1,
        job,
        order_key,
    };
    insert_output(&mut su, at, &small(), &json!({"skipped_updates": 0}));
    let notice = Notice {
        env: ENV.into(),
        zid: chain.zid,
        chain_key: chain.key().chain_key,
    };
    su.execute(
        "SELECT pg_notify($1, $2)",
        &[&NOTIFY_CHANNEL, &notice.payload().unwrap()],
    )
    .unwrap();
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// The shadow's app on `db`, with the comparison listing the fixture's code
/// (and one no conversation has), and the loader started as the shadow role
/// starts it, over `loader`.
fn started(
    db: &Database,
    keys: &Signing,
    runtime: &tokio::runtime::Runtime,
    loader: Connector,
    log: LogSink,
) -> (Arc<App>, Arc<StoredScores>) {
    let mut observer = observer_for(db, keys);
    let mut compare = Compare::new("2fixture 2unknown").unwrap().expect("listed");
    let start = Start::over(loader, ENV, "test", log).with_backoff(|_| Duration::from_millis(200));
    let scores = start.scores();
    compare.stored = Some(Stored::new(scores.clone()));
    runtime.spawn(start.run(observer.readback.clone(), compare.codes().to_vec()));
    observer.compare = Some(compare);
    (shadow_app(connector(db), Some(observer)), scores)
}

fn wait(what: &str, ok: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(15);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How many lines of the loader's say `event`.
fn said(lines: &Lines, event: &str) -> usize {
    let lines = lines.lock().unwrap();
    lines.iter().filter(|l| l["event"] == event).count()
}

/// How many plans the loader's lines say it installed.
fn installed(lines: &Lines) -> u64 {
    let lines = lines.lock().unwrap();
    lines.iter().filter_map(|l| l["installed"].as_u64()).sum()
}

/// One copy's printed line.
async fn send(app: &Arc<App>, body: &Value, token: &str) -> String {
    let id = request_id();
    let lane = shadow::Lane::new(1000);
    let out = shadow::accept(app.clone(), lane, copy(body, Some(token), &id)).await;
    assert_eq!(out.status, 204);
    let marker = format!("\"request_id\":\"{id}\"");
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let line = shadow::recorded()
                .into_iter()
                .find(|line| line.contains(&marker) && line.contains("\"shadow_observation\""));
            if let Some(line) = line {
                return line;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no observation line for {id}"))
}

fn copies() -> Vec<Value> {
    [2, 4, 6]
        .into_iter()
        .map(|tid| vote_body("2fixture", tid, VoteChoice::Agree))
        .collect()
}

/// A copy of a listed conversation, from start to line. Before any result is
/// stored its line says `no_plan`. With the scores of the update today's
/// weights came from, every choice is today's. When the math engine has gone
/// on, the line says how far the scores are behind. And when what is stored
/// for an update is not what the math engine wrote for it, the line says so
/// in a word of its own.
#[test]
fn stored_scores_reach_the_line() {
    let keys = signing();
    let db = fixture("stored_scores_line");
    let scores_db = Db::new();
    scores_db.chain_of(&chain(), 1, "active");
    let runtime = runtime();
    let (log, lines) = lines();
    let (app, scores) = started(&db, &keys, &runtime, scores_db.connector(), log);
    let member = token(&keys, "2fixture");
    let ask = |body: &Value| -> (String, Value) {
        let line = runtime.block_on(send(&app, body, &member));
        let value: Value = serde_json::from_str(&line).unwrap();
        // Today's comparison is there and agrees, whatever the second says.
        assert_eq!(value["routing_compare"], "compared", "{line}");
        assert_eq!(value["agrees_with_today"], true, "{line}");
        (line, value)
    };

    wait("the first read", || {
        said(&lines, "routing_weights_load") == 1
    });
    {
        let lines = lines.lock().unwrap();
        let starting = lines
            .iter()
            .find(|l| l["event"] == "routing_weights_starting")
            .unwrap();
        assert_eq!(starting["conversations_listed"], 2);
        assert_eq!(starting["conversations_found"], 1);
        assert_eq!(starting["rule_sha256"], scores.rule_sha256());
        assert!(!starting.to_string().contains("fixture"));
    }
    let (line, value) = ask(&copies()[0]);
    assert_eq!(value["routing_stored"], "no_plan");
    let expected: Vec<&str> = LINE_KEYS
        .iter()
        .chain(&ROUTING_KEYS)
        .chain(&STORED_KEYS)
        .copied()
        .collect();
    assert_eq!(printed_keys(&line), expected);

    // The fixture's math result is update 7.
    store(&scores_db, 10, 7);
    wait("the notice's read", || installed(&lines) == 1);
    for _ in 0..10 {
        for body in copies() {
            let (line, value) = ask(&body);
            assert_eq!(value["routing_stored"], "agrees", "{line}");
            assert_eq!(value["routing_stored_behind"], "0", "{line}");
            assert_eq!(value["routing_stored_rule"], scores.rule_sha256(), "{line}");
            assert_eq!(value["routing_stored_p_band"], value["routing_p_band"]);
        }
    }

    // The math engine writes update 9: statement 10, which has no stored
    // score, is now all but certain to be today's choice.
    db.connect()
        .execute(
            "UPDATE math_main SET math_tick=9, data=$1::text::jsonb WHERE zid=1",
            &[&json!({"comment-priorities": {"10": 1e12}}).to_string()],
        )
        .unwrap();
    // The stored draw picks statement 10 one time in fifteen or so.
    let until = |word: &str, behind: &str| {
        for _ in 0..20 {
            let (line, value) = ask(&copies()[2]);
            assert_eq!(value["routing_stored_behind"], behind, "{line}");
            if value["routing_stored"] == word {
                return;
            }
            assert_eq!(value["routing_stored"], "agrees", "{line}");
        }
        panic!("never {word}");
    };
    until("differs_when_behind", "2_9");
    store(&scores_db, 11, 9);
    wait("the second notice's read", || installed(&lines) == 2);
    until("differs_at_equal_update", "0");
    let health = runtime.block_on(async {
        let lane = shadow::Lane::new(1000);
        body_of(shadow::health(&app, &lane).await)
    });
    let stored = &health["routingCompare"]["storedScores"];
    assert_eq!(stored["rule"], scores.rule_sha256());
    assert_eq!(stored["conversations"], 1);
    assert_eq!(stored["installed"], 2);
    assert!(stored["agreedAtEqualUpdate"].as_u64().unwrap() >= 30);
    assert_eq!(stored["differedAtEqualUpdate"], 1);
    assert_eq!(stored["missed"], 1);
    scores.stop();
}

/// The copies use the shadow's two pools exactly as often with the stored
/// draw as without any comparison, no copy makes the loader read, and the
/// loader's is the one connection more.
#[test]
fn compare_adds_no_statement_on_the_request() {
    let keys = signing();
    let db = fixture("stored_scores_statements");
    let scores_db = Db::new();
    scores_db.chain_of(&chain(), 1, "active");
    let runtime = runtime();
    let member = token(&keys, "2fixture");
    let used = |app: &Arc<App>| -> Vec<usize> {
        let observer = app.post_votes_observe.as_ref().unwrap();
        let now = || {
            let mut counts = observer.reads.evidence.snapshot().to_vec();
            counts.extend(observer.readback.evidence.snapshot());
            counts
        };
        let before = now();
        runtime.block_on(async {
            for body in copies() {
                send(app, &body, &member).await;
            }
        });
        now().iter().zip(before).map(|(a, b)| a - b).collect()
    };
    let off = shadow_app(connector(&db), Some(observer_for(&db, &keys)));
    // The codes' read is the read-back pool's first use here, so the pools are
    // warmed alike first.
    used(&off);
    let off = used(&off);

    let (log, lines) = lines();
    let (app, scores) = started(&db, &keys, &runtime, scores_db.connector(), log);
    store(&scores_db, 10, 7);
    wait("the plan", || installed(&lines) == 1);
    // Whether the result came with the first read or after its notice, the
    // reads are over once each has had its line.
    used(&app);
    let reads = scores.reads();
    assert_eq!(used(&app), off);
    assert!(off[0] > 0, "the copies read: {off:?}");
    assert_eq!(scores.reads(), reads, "a copy made the loader read");
    scores.stop();
}

/// A login the server refuses, and one that can read more than the scores:
/// each is a line and a wait, and the copies' lines are today's comparison
/// with `no_plan` beside it.
#[test]
fn a_refused_login_leaves_todays_comparison() {
    let keys = signing();
    let db = fixture("stored_scores_refused");
    let scores_db = Db::new();
    scores_db.chain_of(&chain(), 1, "active");
    store(&scores_db, 10, 7);
    let runtime = runtime();
    let member = token(&keys, "2fixture");
    let admin = std::env::var("POLIS_API_TEST_DATABASE_URL")
        .unwrap()
        .parse::<postgres::Config>()
        .unwrap();
    for (login, reason) in [
        ("no_such_login", "sqlstate_28000"),
        (admin.get_user().unwrap(), "login_too_wide"),
    ] {
        let (log, lines) = lines();
        let (app, scores) = started(&db, &keys, &runtime, scores_db.connector_as(login), log);
        wait("two failed sessions", || {
            said(&lines, "routing_weights_session_ended") >= 2
        });
        {
            let lines = lines.lock().unwrap();
            let ended = lines
                .iter()
                .find(|l| l["event"] == "routing_weights_session_ended")
                .unwrap();
            assert_eq!(ended["reason"], reason, "{ended}");
            assert_eq!(ended["failures"], 1);
            assert!(!ended.to_string().contains(login), "{ended}");
        }
        for body in copies() {
            let line = runtime.block_on(send(&app, &body, &member));
            let value: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["outcome"], "would_serve", "{line}");
            assert_eq!(value["agrees_with_today"], true, "{line}");
            assert_eq!(value["routing_stored"], "no_plan", "{line}");
        }
        assert_eq!(said(&lines, "routing_weights_load"), 0);
        scores.stop();
    }
}

/// The codes cannot be read at the start: a line and the loader's backoff,
/// the copies compared as today, and the loader started once they can.
#[test]
fn the_codes_are_read_again_only_after_a_failure() {
    let keys = signing();
    let db = fixture("stored_scores_codes");
    let scores_db = Db::new();
    scores_db.chain_of(&chain(), 1, "active");
    store(&scores_db, 10, 7);
    let runtime = runtime();
    let member = token(&keys, "2fixture");
    let rename = |from: &str, to: &str| {
        db.connect()
            .batch_execute(&format!("ALTER TABLE {from} RENAME TO {to}"))
            .unwrap();
    };
    rename("zinvites", "zinvites_away");
    let (log, lines) = lines();
    let (app, scores) = started(&db, &keys, &runtime, scores_db.connector(), log);
    let not_read = "routing_weights_conversations_not_read";
    wait("a failed read", || said(&lines, not_read) >= 1);
    assert_eq!(said(&lines, "routing_weights_starting"), 0);
    rename("zinvites_away", "zinvites");
    wait("the plan", || installed(&lines) == 1);
    let failed = said(&lines, not_read);
    let line = runtime.block_on(send(&app, &copies()[0], &member));
    assert!(line.contains("\"routing_stored\":\"agrees\""), "{line}");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(said(&lines, not_read), failed);
    assert_eq!(said(&lines, "routing_weights_starting"), 1);
    scores.stop();
}
