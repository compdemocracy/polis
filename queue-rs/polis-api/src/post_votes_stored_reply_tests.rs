//! Only the update read after the vote can supply a stored choice.
use super::*;
use crate::routing_weights::start::{StoredScores, pair_tests, tests::conversations};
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
    let scores = pair_tests::single();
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
    pair_tests::stale(&scores);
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
    let scores = pair_tests::single();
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
    assert!(
        counts
            .health(&scores)
            .as_obj()
            .unwrap()
            .get("paired")
            .is_none()
    );
    counts.record(Some(Draw::Stored));
    assert_eq!(count("stored"), "1");
}

#[cfg(feature = "db-tests")]
use super::{
    database::fields,
    paired::{CODE, UNIT, admitted, credentials, fixture, member},
};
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
    let scores = pair_tests::single();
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
    let scores = pair_tests::single();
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
    let scores = pair_tests::single();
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
    let scores = pair_tests::single();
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
