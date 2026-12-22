//! Only the update read after the vote can supply a stored choice.
use super::*;
use crate::routing_weights::start::{
    StoredScores,
    tests::{conversations, single, stale},
};
use polis_routing_draw::chain::ChainState;

#[test]
fn stored_choices_match_the_ordinary_index_id_and_random_bits() {
    for fixture in conversations() {
        let scores =
            StoredScores::holding_at(1, Some((&fixture.stored, 0, ChainState::Active)), Some(123));
        let plan = scores.post_plan(1, "test").unwrap().unwrap();
        let ordinary = writer_priorities::Weights::for_test(fixture.priorities.as_deref());
        let mut ids = fixture.tids;
        ids.reverse();
        ids.push(1_000_000);
        for unit in [0.0, 0.125, 0.375, 0.5, 0.825, 1.0 - f64::EPSILON] {
            let (index, random) = ordinary.select(&ids, unit).unwrap();
            let pick = plan
                .for_draw(Some((0, 123)))
                .unwrap()
                .draw(&ids, unit)
                .unwrap();
            assert_eq!(pick.drawn().index(), index);
            assert_eq!(pick.tid(), ids[index]);
            assert_eq!(pick.drawn().random_n().to_bits(), random.to_bits());
        }
    }
}

#[test]
fn only_a_current_available_record_can_supply_the_vote_reply() {
    let scores = single();
    assert!(scores.post_plan(2, "test").is_none());
    let reason = |label| scores.post_plan(1, label).unwrap().err();
    assert_eq!(reason("other"), Some(Draw::DifferentRuleOrLabel));
    assert_eq!(scores.while_locked(|| reason("test")), Some(Draw::Busy));
    let plan = scores.post_plan(1, "test").unwrap().unwrap();
    let current = Some((7, 0));
    assert!(plan.for_draw(current).is_ok());
    for moved in [Some((8, 0)), Some((7, 1)), None] {
        assert_eq!(plan.for_draw(moved).err(), Some(Draw::MathUpdateMoved));
    }
    let at_draw = || plan.for_draw(current).err();
    assert_eq!(scores.while_locked(at_draw), Some(Draw::Busy));
    stale(&scores);
    assert_eq!(at_draw(), Some(Draw::Stale));
    let missing = StoredScores::holding(1, None);
    assert_eq!(
        missing.post_plan(1, "test").unwrap().err(),
        Some(Draw::NoPlan)
    );
    let bytes = &conversations()[0].stored;
    let old = StoredScores::holding_at(1, Some((bytes, 7, ChainState::Active)), None);
    assert_eq!(old.post_plan(1, "test").unwrap().err(), Some(Draw::Invalid));
    let stopped = StoredScores::holding(1, Some((bytes, 7, ChainState::Stopped)));
    assert_eq!(
        stopped.post_plan(1, "test").unwrap().err(),
        Some(Draw::Inactive)
    );
}

#[test]
fn the_stored_reply_counts_distinguish_a_pick_from_a_moved_update() {
    let counts = replies::Counts::default();
    let scores = single();
    counts.record(None);
    let plan = scores.post_plan(1, "test").unwrap().unwrap();
    for update in [(8, 0), (7, 1)] {
        counts.record(plan.for_draw(Some(update)).err());
    }
    let count = |name| {
        counts
            .health(&scores)
            .as_obj()
            .unwrap()
            .get(name)
            .unwrap()
            .to_js_string()
    };
    assert_eq!(count("math_update_moved"), "2");
    assert_eq!(count("stored"), "0");
    let health = counts.health(&scores);
    assert_eq!(
        health
            .as_obj()
            .unwrap()
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        [
            "rule_sha256",
            "conversations",
            "connects",
            "failures",
            "reads",
            "installed",
            "refused",
            "stale_refresh",
            "invalid_digest_or_source",
            "lock_busy",
            "different_rule_or_label",
            "inactive_chain",
            "draw_refused",
            "stored",
            "no_plan",
            "math_update_moved",
        ]
    );
    counts.record(Some(Draw::Stored));
    assert_eq!(count("stored"), "1");
}

#[cfg(feature = "db-tests")]
use super::database::fields;
#[cfg(feature = "db-tests")]
use fixtures::{CODE, UNIT, admitted, credentials, fixture, member};
#[cfg(feature = "db-tests")]
use serde_json::Value;

#[cfg(feature = "db-tests")]
// The worker's integration test owns this database and its view-only login.
#[test]
#[ignore = "run published_stored_weights_reach_the_vote_reply in the scores integration suite"]
fn vote_with_the_scores_workers_stored_weights() {
    use crate::routing_weights::start::{Start, log};
    use std::time::Instant;

    let connector = |name| {
        let url = std::env::var(name).unwrap();
        Connector::Plain(Box::new(url.parse().unwrap()))
    };
    let writer = connector("PUBLISHED_STORED_WEIGHTS_TEST_URL");
    let reader = connector("PUBLISHED_STORED_WEIGHTS_READER_URL");
    let mut c = writer.connect().unwrap();
    let uid = c
        .query_one("SELECT uid FROM participants WHERE zid=1 AND pid=0", &[])
        .unwrap()
        .get(0);
    let (keys, token) = credentials(Uid(uid));
    let caller = Caller::Member(member(&keys, &token));
    let start = Start::over(reader, "test", "prod", log());
    let scores = start.scores();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(start.run(db::Pool::new(writer, read_limits()), vec![CODE.into()]));
    let until = Instant::now() + Duration::from_secs(15);
    while scores.lookup_plan(1).is_err() {
        assert!(Instant::now() < until, "no publication loaded");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (mut a, snapshot) = admit_with_stored(
        &mut c,
        CODE,
        &caller,
        true,
        true,
        false,
        &[],
        "prod",
        Arc::default(),
        Some(&scores),
        Arc::default(),
    )
    .unwrap()
    .unwrap();
    assert!(a.active && snapshot.is_none());
    let vote = append(
        &mut c,
        &a,
        &ParsedFields {
            tid: 0.,
            ..fields(VoteChoice::Agree)
        },
    )
    .unwrap();
    assert!(!vote.replayed);
    let (reply, draw) = complete_reply(&mut c, &a, "prod", UNIT, None).unwrap();
    assert_eq!(draw, Some(Draw::Stored));
    scores.stop();
    let next: Value = serde_json::from_str(reply.next_comment.as_ref().unwrap().0.get()).unwrap();
    assert_eq!(next["tid"], 1);
    assert_eq!(next["randomN"], 1.75);
    assert_eq!(next["remaining"], 2);
    assert_eq!(next["total"], 3);

    // Read the ordinary reply after the same commit, without another vote.
    a.stored_plan = None;
    let ordinary = complete(&mut c, &a, "prod", UNIT, None).unwrap();
    assert_eq!(
        serde_json::to_vec(&reply).unwrap(),
        serde_json::to_vec(&ordinary).unwrap()
    );
    // This is the only test in the child process. Neither a completed
    // selection nor a receipt without its choice counts as a served draw.
    let served = || {
        let counts: Value =
            serde_json::from_str(&js::stringify(&replies::POST.health(&scores))).unwrap();
        counts["stored"].as_u64().unwrap()
    };
    let send = |choice: Option<contract::NextComment>, outcome| {
        let mut body = degraded(a.pid, vote.clone(), false);
        if choice.is_some() {
            body.follow_on.next_comment = FollowOnState::Complete;
            body.next_comment = choice;
        }
        let out = accepted(&req("{}"), route::default_head(false), body, outcome);
        assert_eq!(out.status, 200);
        let crate::http::Body::Fixed(bytes) = out.body else {
            panic!()
        };
        bytes
    };
    send(None, draw);
    assert_eq!(served(), 0);
    assert_eq!(
        send(reply.next_comment, draw),
        send(ordinary.next_comment, None)
    );
    assert_eq!(served(), 1);
}

#[cfg(feature = "db-tests")]
#[test]
fn stored_and_ordinary_reply_bytes_agree_and_each_moved_fact_falls_back() {
    let (db, keys, token) = fixture("stored_bytes");
    let mut c = db.connect();
    // Deliberately order the ids differently from the keys in the map.
    c.batch_execute(
        r#"UPDATE comments SET created=20-tid;
           UPDATE math_main SET data='{"comment-priorities":{"1":0.5,"2":1,"3":1.5}}';
           INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
           VALUES(1,'other',7,0,'{}');"#,
    )
    .unwrap();
    let identity = member(&keys, &token);
    let scores = single();
    let mut a = admitted(&mut c, &identity, Some(&scores));
    let counts = replies::Counts::default();
    let check = |c: &mut Client, a: &Admitted, unit, expected| {
        let (reply, draw) = complete_reply(c, a, "test", unit, None).unwrap();
        assert_eq!(draw, Some(expected));
        let mut off = a.clone();
        off.stored_plan = None;
        off.priorities = Arc::default();
        let ordinary = complete(c, &off, "test", unit, None).unwrap();
        assert_eq!(
            serde_json::to_vec(&reply).unwrap(),
            serde_json::to_vec(&ordinary).unwrap()
        );
        let next = serde_json::to_value(reply.next_comment.unwrap()).unwrap();
        assert_eq!(next["remaining"], 5);
        assert_eq!(next["total"], 5);
        counts.record(draw);
        next
    };
    for unit in [0.0, 0.375, 0.5, 0.75, 0.999] {
        let next = check(&mut c, &a, unit, Draw::Stored);
        let (index, random) =
            writer_priorities::Weights::for_test(Some(r#"{"1":0.5,"2":1,"3":1.5}"#))
                .select(&[3, 2, 1, 0], unit)
                .unwrap();
        assert_eq!(next["tid"], [3, 2, 1, 0][index]);
        assert_eq!(
            next["randomN"].as_f64().unwrap().to_bits(),
            random.to_bits()
        );
    }
    assert_eq!(a.priorities.first_reads.load(Ordering::Relaxed), 0);
    scores.while_locked(|| check(&mut c, &a, UNIT, Draw::Busy));
    for (tick, time) in [(8_i64, 0_i64), (7, 123)] {
        // Each case begins with a cold ordinary cache and a held plan.
        a = admitted(&mut c, &identity, Some(&scores));
        c.execute(
            r#"UPDATE math_main SET math_tick=$1, last_vote_timestamp=$2,
               data='{"comment-priorities":{"0":100}}' WHERE math_env='test'"#,
            &[&tick, &time],
        )
        .unwrap();
        let next = check(&mut c, &a, UNIT, Draw::MathUpdateMoved);
        assert_eq!(next["tid"], 0);
        assert_eq!(next["randomN"], 51.5);
    }
    let health: Value = serde_json::from_str(&js::stringify(&counts.health(&scores))).unwrap();
    assert_eq!(health["stored"], 5);
    assert_eq!(health["lock_busy"], 1);
    assert_eq!(health["math_update_moved"], 2);
    c.batch_execute("DELETE FROM math_main WHERE math_env='test'")
        .unwrap();
    check(&mut c, &a, UNIT, Draw::MathUpdateMoved);
    c.batch_execute("UPDATE comments SET velocity=0").unwrap();
    let (empty, draw) = complete_reply(&mut c, &a, "test", UNIT, None).unwrap();
    assert!(empty.next_comment.is_none());
    assert_eq!(draw, None);
}

#[cfg(feature = "db-tests")]
#[test]
fn a_refusal_at_40001_keeps_the_last_candidate_in_the_ordinary_draw() {
    let (db, keys, token) = fixture("stored_large");
    let mut c = db.connect();
    c.batch_execute(
        r#"UPDATE math_main SET data='{"comment-priorities":{"1":0.5,"2":1,"3":1.5}}';
           UPDATE comments SET velocity=1;
           ALTER TABLE comments DISABLE TRIGGER USER;
           INSERT INTO comments(zid,tid,pid,uid,txt,lang,created)
             SELECT 1,t,0,1,'Comment '||t,'en',10+t FROM generate_series(5,40000) t;
           ALTER TABLE comments ENABLE TRIGGER USER;"#,
    )
    .unwrap();
    let scores = single();
    let mut a = admitted(&mut c, &member(&keys, &token), Some(&scores));
    let unit = 1.0 - f64::EPSILON;
    let (reply, draw) = complete_reply(&mut c, &a, "test", unit, None).unwrap();
    assert_eq!(draw, Some(Draw::Refused));
    a.stored_plan = None;
    let ordinary = complete(&mut c, &a, "test", unit, None).unwrap();
    assert_eq!(
        serde_json::to_vec(&reply).unwrap(),
        serde_json::to_vec(&ordinary).unwrap()
    );
    let next = serde_json::to_value(reply.next_comment.unwrap()).unwrap();
    assert_eq!(next["tid"], 40_000);
    assert_eq!(next["remaining"], 40_001);
    assert_eq!(next["total"], 40_001);
}

#[cfg(feature = "db-tests")]
#[test]
fn denied_vote_time_read_after_commit_keeps_one_vote_and_degrades_without_a_draw() {
    let login;
    let (db, keys, token) = fixture("stored_read_denied");
    let config;
    (login, config) = super::write_check::ordinary_math_login(&db, "stored_read_denied");
    let mut c = config.connect(postgres::NoTls).unwrap();
    let scores = single();
    let a = admitted(&mut c, &member(&keys, &token), Some(&scores));
    assert!(matches!(a.stored_plan, Some(Ok(PostPlan::Stored { .. }))));
    let fields = ParsedFields {
        tid: 1.,
        ..fields(VoteChoice::Pass)
    };
    let vote = append(&mut c, &a, &fields).unwrap();
    assert!(!vote.replayed);
    let receipt = serde_json::to_value(&vote).unwrap();

    // The same eligible ids and ordinary priorities are readable. Only
    // adding the held plan's update to the query fails on this login.
    let mut off = a.clone();
    off.stored_plan = None;
    assert!(
        complete(&mut c, &off, "test", UNIT, None)
            .unwrap()
            .next_comment
            .is_some()
    );
    let denied = complete_reply(&mut c, &a, "test", UNIT, None)
        .err()
        .unwrap();
    assert_eq!(
        denied.downcast_ref::<postgres::Error>().unwrap().code(),
        Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let connector = || Connector::Plain(Box::new(config.clone()));
    let reads = db::Pool::new(connector(), read_limits());
    let observation = DispatchObservation::default();
    let active = observing_dispatch(&observation, ActiveDispatch::new);
    let (body, draw) = rt.block_on(follow_on(
        db::Pool::writer(connector(), writer_limits()),
        None,
        reads.clone(),
        NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        a,
        fields,
        vote,
        "test".into(),
        UNIT,
        tokio::time::Instant::now() + DISPATCH_DEADLINE,
        &active,
    ));
    assert!(observation.lock().unwrap().selection_started);
    assert_eq!(reads.evidence.errors.load(Ordering::Relaxed), 1);
    assert_eq!(draw, None);
    let response = accepted(&req("{}"), route::default_head(false), body, draw);
    assert_eq!(response.status, 200);
    let crate::http::Body::Fixed(bytes) = response.body else {
        panic!("expected a vote receipt")
    };
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["currentPid"], 0);
    assert_eq!(reply["vote"], receipt);
    assert_eq!(reply["followOn"]["nextComment"], "degraded");
    assert!(reply.get("nextComment").is_none());
    let rows = c
        .query("SELECT tid, vote FROM votes WHERE zid=1 AND pid=0", &[])
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, i32>(0), 1);
    assert_eq!(
        i32::from(rows[0].get::<_, i16>(1)),
        contract::stored_vote(VoteChoice::Pass)
    );
    drop(c);
    drop(rt);
    drop(reads);
    drop(db);
    drop(login);
}

#[cfg(feature = "db-tests")]
#[test]
fn a_move_after_admission_keeps_the_vote_even_if_the_ordinary_read_fails() {
    let (db, keys, token) = fixture("stored_commit");
    let mut c = db.connect();
    let connector = || Connector::Plain(Box::new(db.config.clone()));
    let pool = db::Pool::writer(connector(), writer_limits());
    let reads = db::Pool::new(connector(), read_limits());
    let background = NotificationPool::new(db::Pool::writer(connector(), writer_limits()));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let scores = single();
    let caller = Caller::Member(member(&keys, &token));
    for (tid, over_budget) in [(1, false), (2, true)] {
        c.batch_execute(
            r#"UPDATE math_main SET math_tick=7,
               data='{"comment-priorities":{"1":0.5,"2":1,"3":1.5}}'"#,
        )
        .unwrap();
        let cache = if over_budget {
            Arc::new(writer_priorities::Cache::with_max_bytes(1))
        } else {
            Arc::default()
        };
        let (a, snapshot) = admit_with_stored(
            &mut c,
            CODE,
            &caller,
            true,
            true,
            false,
            &[],
            "test",
            cache.clone(),
            Some(&scores),
            Arc::default(),
        )
        .unwrap()
        .unwrap();
        assert!(snapshot.is_none());
        assert!(matches!(a.stored_plan, Some(Ok(PostPlan::Stored { .. }))));
        let fields = ParsedFields {
            tid: f64::from(tid),
            ..fields(VoteChoice::Pass)
        };
        c.batch_execute(
            r#"UPDATE math_main SET math_tick=8, data='{"comment-priorities":{"0":100}}'"#,
        )
        .unwrap();
        let vote = append(&mut c, &a, &fields).unwrap();
        assert!(!vote.replayed);
        let (body, draw) = rt.block_on(follow_on(
            pool.clone(),
            None,
            reads.clone(),
            background.clone(),
            a,
            fields,
            vote,
            "test".into(),
            UNIT,
            tokio::time::Instant::now() + DISPATCH_DEADLINE,
            &ActiveDispatch::new(),
        ));
        assert_eq!(cache.first_reads.load(Ordering::Relaxed), 1);
        assert_eq!(body.vote.tid, tid);
        if over_budget {
            assert_eq!(draw, None);
            assert_eq!(body.follow_on.next_comment, FollowOnState::Degraded);
            assert!(body.next_comment.is_none());
        } else {
            assert_eq!(draw, Some(Draw::MathUpdateMoved));
            assert_eq!(body.follow_on.next_comment, FollowOnState::Complete);
            let next = serde_json::to_value(body.next_comment.as_ref().unwrap()).unwrap();
            assert_eq!(next["tid"], 0);
            assert_eq!(next["remaining"], 4);
            assert_eq!(next["randomN"], 51);
        }
        let response = accepted(&req("{}"), route::default_head(false), body, draw);
        assert_eq!(response.status, 200);
        let rows = c
            .query(
                "SELECT vote FROM votes WHERE zid=1 AND pid=0 AND tid=$1",
                &[&tid],
            )
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            i32::from(rows[0].get::<_, i16>(0)),
            contract::stored_vote(VoteChoice::Pass)
        );
    }
}

#[cfg(feature = "db-tests")]
pub(super) mod fixtures {
    use super::super::{
        database::{Database, fields},
        *,
    };
    use crate::http::Body;
    use crate::routing_weights::start::{
        StoredScores,
        tests::{single, stale},
    };
    use polis_auth::keys::Keys;
    use serde_json::{Value, json};

    pub(in crate::post_votes::tests) const CODE: &str = "2example00";
    pub(in crate::post_votes::tests) const UNIT: f64 = 0.5;

    pub(in crate::post_votes::tests) fn fixture(label: &str) -> (Database, Keys, String) {
        let db = Database::new(label);
        db.connect().batch_execute(
            r#"CREATE TABLE IF NOT EXISTS oidc_user_mappings(uid integer);
            INSERT INTO users(uid) VALUES (9),(1);
            SELECT setval(pg_get_serial_sequence('users','uid'),100);
            INSERT INTO conversations(zid,owner,is_active,modified,strict_moderation) VALUES (1,9,true,0,false);
            INSERT INTO zinvites(zid,zinvite) VALUES(1,'2example00');
            ALTER TABLE participants DISABLE TRIGGER USER;
            INSERT INTO participants(zid,pid,uid,nsli) VALUES(1,0,1,0);
            ALTER TABLE participants ENABLE TRIGGER USER;
            INSERT INTO comments(zid,pid,uid,txt,lang,created)
              SELECT 1,0,1,'Comment '||t,'en',10+t FROM generate_series(0,4) t ORDER BY t;
            UPDATE comments SET velocity=0 WHERE tid=4;
            INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
              VALUES(1,'test',7,0,'{"comment-priorities":{"0":5}}');"#
        ).unwrap();
        let (keys, token) = credentials(Uid(1));
        (db, keys, token)
    }

    pub(in crate::post_votes::tests) fn credentials(uid: Uid) -> (Keys, String) {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let keys = Keys::from_environment(|name| match name {
            "JWT_PRIVATE_KEY" => Some(
                String::from_utf8(rsa.private_key_to_pem().unwrap())
                    .unwrap()
                    .into(),
            ),
            "JWT_PUBLIC_KEY" => Some(
                String::from_utf8(rsa.public_key_to_pem().unwrap())
                    .unwrap()
                    .into(),
            ),
            _ => None,
        })
        .unwrap();
        let token = polis_auth::participant_mint::mint(
            &keys,
            polis_auth::participant_mint::Identity::anonymous(uid),
            CODE,
            polis_auth::Pid(0),
            "fixture",
            "fixture",
            now,
        )
        .unwrap();
        (keys, token)
    }

    fn now() -> u64 {
        (crate::clock::now_ms() / 1000.0) as u64
    }

    pub(in crate::post_votes::tests) fn member(keys: &Keys, token: &str) -> participant::Verified {
        keys.verifier("fixture", "fixture")
            .unwrap()
            .verify(&format!("Bearer {token}"), CODE, now())
            .unwrap()
    }

    fn get_request(extra: &str) -> Request {
        Request {
            method: "GET".into(),
            target: format!("{}?conversation_id={CODE}{extra}", next_comment::PATH),
            headers: Headers::default(),
            body: vec![],
        }
    }

    fn get(
        c: &mut Client,
        extra: &str,
        scores: Option<&StoredScores>,
        identity: Option<&participant::Verified>,
    ) -> String {
        match next_comment::read_for_reply_test(
            c,
            &get_request(extra),
            UNIT,
            scores,
            identity.cloned(),
        )
        .unwrap()
        {
            next_comment::Read::Answer(js, _) => js::stringify(&js),
            next_comment::Read::Handback(reason, _) => panic!("{reason}"),
        }
    }

    pub(in crate::post_votes::tests) fn admitted(
        c: &mut Client,
        identity: &participant::Verified,
        scores: Option<&StoredScores>,
    ) -> Admitted {
        admit_with_stored(
            c,
            CODE,
            &Caller::Member(identity.clone()),
            true,
            true,
            false,
            &[],
            "test",
            Arc::default(),
            scores,
            Arc::default(),
        )
        .unwrap()
        .ok()
        .unwrap()
        .0
    }

    fn parsed(body: &str) -> Value {
        serde_json::from_str(body).unwrap()
    }

    #[test]
    fn both_replies_count_committed_votes_and_passes() {
        let (db, keys, token) = fixture("stored_counts");
        let mut c = db.connect();
        // Admission and the stored choice only need the two update facts.
        c.batch_execute("ALTER TABLE math_main RENAME COLUMN data TO unused_priorities")
            .unwrap();
        let identity = member(&keys, &token);
        let scores = single();
        let scores = Some(scores.as_ref());
        let read = |c: &mut Client, extra| parsed(&get(c, extra, scores, Some(&identity)));
        let anonymous = parsed(&get(&mut c, "", scores, None));
        assert_eq!(anonymous["tid"], 2);
        assert_eq!(anonymous["remaining"], 5);
        assert!(anonymous.get("currentPid").is_none());
        assert_eq!(anonymous["randomN"], 2);
        // One muted comment counts as visible throughout.
        for (tid, choice, expected, remaining) in [
            (0., VoteChoice::Agree, 3, 4),
            (1., VoteChoice::Pass, 3, 3),
            (3., VoteChoice::Agree, 2, 2),
        ] {
            let a = admitted(&mut c, &identity, scores);
            append(
                &mut c,
                &a,
                &ParsedFields {
                    tid,
                    ..fields(choice)
                },
            )
            .unwrap();
            let post = complete(&mut c, &a, "test", UNIT, None)
                .unwrap()
                .next_comment
                .unwrap();
            let mut vote = serde_json::to_value(post).unwrap();
            assert_eq!(vote["tid"], expected);
            assert_eq!(vote["remaining"], remaining);
            assert_eq!(vote["total"], 5);
            assert!(vote["randomN"].is_number());
            vote["currentPid"] = json!(0);
            assert_eq!(vote, read(&mut c, ""));
            if remaining == 3 {
                let without = read(&mut c, "&without=3");
                assert_eq!(without["tid"], 2);
                assert_eq!(without["remaining"], 3);
                let initial = read(&mut c, "&initial_tid=2");
                assert_eq!(initial["tid"], 2);
                assert_eq!(initial["initialStatus"], "eligible");
                assert_eq!(
                    read(&mut c, "&initial_tid=4")["initialStatus"],
                    "unavailable"
                );
                assert!(matches!(
                    next_comment::read_for_reply_test(
                        &mut c,
                        &get_request("&initial_tid=1"),
                        UNIT,
                        scores,
                        Some(identity.clone())
                    )
                    .unwrap(),
                    next_comment::Read::Handback("initial_voted", Some(1))
                ));
            }
        }
        let a = admitted(&mut c, &identity, scores);
        append(
            &mut c,
            &a,
            &ParsedFields {
                tid: 2.,
                ..fields(VoteChoice::Pass)
            },
        )
        .unwrap();
        assert!(next(&mut c, &a, "test", UNIT, None).unwrap().is_none());
        assert_eq!(read(&mut c, ""), json!({"currentPid":0}));
    }

    #[test]
    fn both_replies_keep_original_bytes_on_single_plans_and_fallbacks() {
        let (db, keys, token) = fixture("stored_get_bytes");
        let identity = member(&keys, &token);
        let mut c = db.connect();
        let mut replies = |scores: Option<&StoredScores>| {
            let a = admitted(&mut c, &identity, scores);
            let post = complete(&mut c, &a, "test", UNIT, None)
                .unwrap()
                .next_comment
                .unwrap();
            let read = get(&mut c, "", scores, Some(&identity));
            let bytes = post.0.get().to_owned();
            assert_eq!(
                read,
                format!("{},\"currentPid\":0}}", bytes.strip_suffix('}').unwrap())
            );
            bytes
        };
        let ordinary = replies(None);
        assert_eq!(
            ordinary,
            r#"{"txt":"Comment 0","tid":0,"created":"10","quote_src_url":null,"is_seed":false,"is_meta":false,"lang":"en","pid":0,"original_id":null,"randomN":4,"remaining":5,"total":5,"translations":[]}"#
        );
        assert_eq!(
            replies(Some(&single())),
            r#"{"txt":"Comment 2","tid":2,"created":"12","quote_src_url":null,"is_seed":false,"is_meta":false,"lang":"en","pid":0,"original_id":null,"randomN":2,"remaining":5,"total":5,"translations":[]}"#
        );
        for scores in [StoredScores::waiting(), StoredScores::holding(1, None)] {
            assert_eq!(replies(Some(&scores)), ordinary);
        }
        let scores = single();
        assert_ne!(replies(Some(&scores)), ordinary);
        assert_eq!(scores.while_locked(|| replies(Some(&scores))), ordinary);
        stale(&scores);
        assert_eq!(replies(Some(&scores)), ordinary);
        // An invalid live id takes the ordinary lottery too.
        db.connect()
            .execute("UPDATE comments SET tid=$1 WHERE tid=3", &[&i32::MIN])
            .unwrap();
        assert_eq!(replies(Some(&single())), replies(None));
    }

    #[test]
    fn stored_plan_preserves_both_topic_handbacks_and_first_contact() {
        let (db, keys, token) = fixture("stored_first_contact");
        let mut c = db.connect();
        if !c
            .query_one(
                "SELECT to_regclass('topic_agenda_selections') IS NOT NULL",
                &[],
            )
            .unwrap()
            .get::<_, bool>(0)
        {
            c.batch_execute(include_str!(
                "../../../server/postgres/migrations/000012_create_topic_agenda_selections.sql"
            ))
            .unwrap();
        }
        c.batch_execute(
            r#"INSERT INTO topic_agenda_selections(zid,pid,archetypal_selections)
            VALUES (1,0,'[{"tid":2}]');
            UPDATE comments SET velocity=0 WHERE tid IN (2,3);"#,
        )
        .unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let connector = || Connector::Plain(Box::new(db.config.clone()));
        let cfg = config::Config {
            listen: String::new(),
            math_env: "test".into(),
            cache_size: 10,
            pca_cache_size: 10,
            pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
            dev_mode: false,
            use_network_host: false,
            production: true,
            pool: read_limits(),
        };
        let mut app = App::new(&cfg, db::Pool::new(connector(), read_limits()));
        let scores = single();
        app.next_comment_db = Some(db::Pool::new(connector(), read_limits()));
        app.next_comment_plain = false;
        app.next_comment_stored_weights = Some(scores.clone());
        app.post_votes_stored_weights = Some(scores);
        app.post_votes = Some(Writer {
            slots: Arc::default(),
            wait: false,
            pool: db::Pool::writer(connector(), writer_limits()),
            reads: db::Pool::new(connector(), read_limits()),
            background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
            verifier: keys.verifier("fixture", "fixture").unwrap(),
            admins: vec![],
            priorities: Arc::default(),
            follow_on: Arc::default(),
            identity_no_write: true,
            hand_back_topic_selections: true,
            conversations: Conversations::of(&[CODE]),
            identity_reads: Some(db::Pool::new(connector(), identity_read_limits())),
            first_contact: Some(FirstContact {
                pool: db::Pool::writer(connector(), first_contact_limits()),
                looks: db::Pool::new(connector(), commit_look_limits()),
                keys: Arc::new(keys),
                issuer: "fixture".into(),
                audience: "fixture".into(),
            }),
        });
        assert_eq!(
            next_comment::ineligible(&app, &get_request("")),
            Some("plain_off")
        );
        assert_eq!(
            next_comment::ineligible(&app, &get_request("&initial_tid=1")),
            None
        );
        let app = Arc::new(app);
        let vote = |token: Option<&str>| {
            let mut r = req(
                &json!({"conversation_id":CODE,"tid":0,"vote":crate::votes::WIRE_AGREE})
                    .to_string(),
            );
            let bearer = token.map(|t| format!("Bearer {t}"));
            let mut headers = vec![
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("x-forwarded-proto", "https"),
            ];
            if let Some(value) = &bearer {
                headers.push(("authorization", value));
            }
            r.headers = Headers::from_raw(headers);
            rt.block_on(route::handle(app.clone(), r))
        };
        let saved = vote(Some(&token));
        assert_eq!(saved.status, 502);
        assert!(
            saved
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("x-polis-vote-dispatch") && v == "not-started")
        );
        assert_eq!(
            c.query_one("SELECT count(*) FROM votes", &[])
                .unwrap()
                .get::<_, i64>(0),
            0
        );
        let first = vote(None);
        assert_eq!(first.status, 200);
        let Body::Fixed(bytes) = first.body else {
            panic!()
        };
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(response["auth"]["token"].is_string());
        let chosen = &response["nextComment"];
        assert_eq!(chosen["tid"], 1);
        assert_eq!(chosen["remaining"], 4);
        assert_eq!(chosen["total"], 5);
        assert!(chosen["randomN"].is_number());
        assert_eq!(
            c.query_one("SELECT count(*) FROM votes", &[])
                .unwrap()
                .get::<_, i64>(0),
            1
        );
    }

    #[test]
    fn missing_plans_and_rollback_return_the_ordinary_lottery_in_both_replies() {
        let (db, keys, token) = fixture("stored_rollback");
        let identity = member(&keys, &token);
        let mut c = db.connect();
        let mut replies = |scores: Option<&StoredScores>, expected| {
            let a = admitted(&mut c, &identity, scores);
            let (vote, draw) = complete_reply(&mut c, &a, "test", UNIT, None).unwrap();
            let next_comment::Read::Answer(read, _) = next_comment::read_for_reply_test(
                &mut c,
                &get_request(""),
                UNIT,
                scores,
                Some(identity.clone()),
            )
            .unwrap() else {
                panic!("expected a next comment")
            };
            assert_eq!(draw, expected);
            (
                vote.next_comment.unwrap().0.get().to_owned(),
                js::stringify(&read),
            )
        };
        let off = replies(None, None);
        assert_eq!(replies(Some(&StoredScores::waiting()), None), off);
        let missing = StoredScores::holding(1, None);
        assert_eq!(replies(Some(&missing), Some(Draw::NoPlan)), off);
        assert_eq!(
            missing.while_locked(|| replies(Some(&missing), Some(Draw::Busy))),
            off
        );
        stale(&missing);
        assert_eq!(replies(Some(&missing), Some(Draw::Stale)), off);
        let on = replies(Some(&single()), Some(Draw::Stored));
        assert_ne!(on, off);
        assert_eq!(replies(Some(&single()), Some(Draw::Stored)), on);
        assert_eq!(replies(None, None), off);
        assert_eq!(replies(None, None), off);
    }
}
