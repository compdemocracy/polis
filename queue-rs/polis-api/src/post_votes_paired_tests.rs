use super::{
    database::{Database, fields},
    *,
};
use crate::http::Body;
use crate::routing_weights::start::{StoredScores, pair_tests};
use polis_auth::keys::Keys;
use serde_json::{Value, json};

pub(super) const CODE: &str = "2example00";
pub(super) const UNIT: f64 = 0.5;

pub(super) fn fixture(label: &str) -> (Database, Keys, String) {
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

pub(super) fn credentials(uid: Uid) -> (Keys, String) {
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

pub(super) fn member(keys: &Keys, token: &str) -> participant::Verified {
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
    match next_comment::read_for_reply_test(c, &get_request(extra), UNIT, scores, identity.cloned())
        .unwrap()
    {
        next_comment::Read::Answer(js, _) => js::stringify(&js),
        next_comment::Read::Handback(reason, _) => panic!("{reason}"),
    }
}

pub(super) fn admitted(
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
fn both_replies_count_committed_votes_and_passes_at_the_cutoff() {
    let (db, keys, token) = fixture("pair_stage");
    let mut c = db.connect();
    // Neither admission nor a successful draw can rely on a priorities read.
    c.batch_execute("ALTER TABLE math_main RENAME TO unused_priorities")
        .unwrap();
    let identity = member(&keys, &token);
    let scores = pair_tests::scores(false);
    let scores = Some(scores.as_ref());
    let read = |c: &mut Client, extra| parsed(&get(c, extra, scores, Some(&identity)));
    let anonymous = parsed(&get(&mut c, "", scores, None));
    assert_eq!(anonymous["tid"], 2);
    assert_eq!(anonymous["remaining"], 5);
    assert!(anonymous.get("currentPid").is_none());
    assert!(anonymous.get("randomN").is_none());
    // One muted comment counts as visible throughout. The pass is the
    // second vote and moves the next draw to the later column.
    for (tid, choice, expected, remaining) in [
        (0., VoteChoice::Agree, 2, 4),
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
        assert!(vote.get("randomN").is_none());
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
    let (db, keys, token) = fixture("pair_bytes");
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
        replies(Some(&pair_tests::single())),
        r#"{"txt":"Comment 2","tid":2,"created":"12","quote_src_url":null,"is_seed":false,"is_meta":false,"lang":"en","pid":0,"original_id":null,"randomN":2,"remaining":5,"total":5,"translations":[]}"#
    );
    for scores in [
        StoredScores::waiting(),
        StoredScores::holding(1, None),
        pair_tests::scores(true),
    ] {
        assert_eq!(replies(Some(&scores)), ordinary);
    }
    let scores = pair_tests::scores(false);
    assert_ne!(replies(Some(&scores)), ordinary);
    assert_eq!(scores.while_locked(|| replies(Some(&scores))), ordinary);
    pair_tests::stale(&scores);
    assert_eq!(replies(Some(&scores)), ordinary);
    // A live id the pair cannot draw must take the ordinary lottery too.
    db.connect()
        .execute("UPDATE comments SET tid=$1 WHERE tid=3", &[&i32::MIN])
        .unwrap();
    assert_eq!(replies(Some(&pair_tests::scores(false))), replies(None));
}

#[test]
fn live_pair_preserves_both_topic_handbacks_and_first_contact() {
    let (db, keys, token) = fixture("pair_gates");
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
    let scores = pair_tests::scores(false);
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
            &json!({"conversation_id":CODE,"tid":0,"vote":crate::votes::WIRE_AGREE}).to_string(),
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
    assert!(chosen.get("randomN").is_none());
    assert_eq!(
        c.query_one("SELECT count(*) FROM votes", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );
}

#[test]
fn mixed_builds_and_rollback_return_the_ordinary_lottery_in_both_replies() {
    let (db, keys, token) = fixture("pair_rollback");
    let identity = member(&keys, &token);
    let mut c = db.connect();
    let mut replies = |scores: Option<&StoredScores>, expected| {
        let a = admitted(&mut c, &identity, scores);
        let (vote, draw) = complete_reply(&mut c, &a, "test", UNIT, None).unwrap();
        let next_comment::Read::Answer(read, facts) = next_comment::read_for_reply_test(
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
        assert_eq!(facts.pair_draw, expected);
        (
            vote.next_comment.unwrap().0.get().to_owned(),
            js::stringify(&read),
        )
    };
    let off = replies(None, None);
    assert_eq!(
        replies(Some(&pair_tests::mixed_build_miss(false)), None),
        off
    );
    let missing = pair_tests::mixed_build_miss(true);
    assert_eq!(replies(Some(&missing), Some(Draw::NoPair)), off);
    assert_eq!(
        missing.while_locked(|| replies(Some(&missing), Some(Draw::Busy))),
        off
    );
    pair_tests::stale(&missing);
    assert_eq!(replies(Some(&missing), Some(Draw::Stale)), off);
    let on = replies(Some(&pair_tests::scores(false)), Some(Draw::Paired));
    assert_ne!(on, off);
    assert_eq!(
        replies(Some(&pair_tests::scores(false)), Some(Draw::Paired)),
        on
    );
    assert_eq!(replies(None, None), off);
    assert_eq!(replies(None, None), off);
}
