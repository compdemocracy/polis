//! The live vote writer's first contact: a first vote with no token and no
//! external id. Asked through the whole route, with the switch off (handed
//! back exactly as before) and on (refused first with nothing written, or a
//! user, a participant and the vote written, and the token in the reply),
//! against a database built from the published migrations.
use super::{database::Database, *};
use crate::http::{Body, Headers};
use crate::votes::{StorageConvention, VoteChoice};
use polis_queue_adapter::jobs::transport::Connector;
use serde_json::{Value, json};

struct Stage {
    db: Database,
    private: String,
    public: String,
}

/// Owner 9 owns both conversations. Conversation 1 (`2plain`) is open, with
/// members 2 and 3 as participants 0 and 1; conversation 5 (`2closed`) is
/// closed.
fn stage(label: &str) -> Stage {
    let db = Database::new(label);
    db.connect()
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS oidc_user_mappings(uid integer);
             INSERT INTO users(uid) VALUES (9),(2),(3);
             SELECT setval(pg_get_serial_sequence('users','uid'), 100);
             INSERT INTO conversations(zid,owner,is_active,modified) VALUES (1,9,true,0);
             INSERT INTO conversations(zid,owner,is_active,modified) VALUES (5,9,false,0);
             INSERT INTO zinvites(zid,zinvite) VALUES (1,'2plain'),(5,'2closed');
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid,pid,uid,nsli) VALUES (1,0,2,0),(1,1,3,0);
             ALTER TABLE participants ENABLE TRIGGER USER;",
        )
        .unwrap();
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    Stage {
        db,
        private: String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap(),
        public: String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap(),
    }
}

fn keys(stage: &Stage) -> polis_auth::keys::Keys {
    polis_auth::keys::Keys::from_environment(|name| match name {
        "JWT_PRIVATE_KEY" => Some(stage.private.clone().into()),
        "JWT_PUBLIC_KEY" => Some(stage.public.clone().into()),
        _ => None,
    })
    .unwrap()
}

/// The live writer with the identity switch on, and the first-contact switch
/// on or off.
fn app(stage: &Stage, rt: &tokio::runtime::Runtime, first_contact: bool) -> Arc<App> {
    app_with_lane_lifetime(stage, rt, first_contact, Duration::from_secs(300))
}

/// `app`, with the notification lane's connections kept for `lane_lifetime`.
fn app_with_lane_lifetime(
    stage: &Stage,
    rt: &tokio::runtime::Runtime,
    first_contact: bool,
    lane_lifetime: Duration,
) -> Arc<App> {
    app_listing(
        stage,
        rt,
        first_contact,
        lane_lifetime,
        crate::post_votes::Conversations::of(&[
            "2plain", "2closed", "2tree", "2other", "2alias", "2gone",
        ]),
    )
}

/// `app_with_lane_lifetime`, answering the conversations `conversations`
/// lists.
fn app_listing(
    stage: &Stage,
    rt: &tokio::runtime::Runtime,
    first_contact: bool,
    lane_lifetime: Duration,
    conversations: crate::post_votes::Conversations,
) -> Arc<App> {
    let connector = || Connector::Plain(Box::new(stage.db.config.clone()));
    let limits = db::Limits {
        size: 4,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_secs(1),
        max_lifetime: Duration::from_secs(300),
    };
    let cfg = config::Config {
        listen: String::new(),
        math_env: "test".into(),
        cache_size: 10,
        pca_cache_size: 10,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: false,
        use_network_host: false,
        production: true,
        pool: limits.clone(),
    };
    let mut app = App::new(&cfg, db::Pool::new(connector(), read_limits()));
    app.post_votes = Some(Writer {
        slots: Arc::default(),
        wait: false,
        pool: db::Pool::writer(connector(), limits.clone()),
        reads: db::Pool::new(connector(), read_limits()),
        background: NotificationPool::new(db::Pool::writer(
            connector(),
            db::Limits {
                size: 2,
                max_lifetime: lane_lifetime,
                ..limits
            },
        )),
        verifier: participant::Verifier::new(stage.public.as_bytes(), "fixture", "fixture")
            .unwrap(),
        admins: vec![],
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
        identity_no_write: true,
        hand_back_topic_selections: false,
        conversations,
        identity_reads: Some(db::Pool::new(connector(), identity_read_limits())),
        first_contact: first_contact.then(|| FirstContact {
            pool: db::Pool::writer(connector(), first_contact_limits()),
            looks: db::Pool::new(connector(), commit_look_limits()),
            keys: Arc::new(keys(stage)),
            issuer: "fixture".into(),
            audience: "fixture".into(),
        }),
    });
    rt.block_on(async {
        let writer = app.post_votes.as_ref().unwrap();
        let mut pools = vec![&writer.reads, &writer.pool, &writer.background.pool];
        if let Some(lane) = &writer.first_contact {
            pools.push(&lane.pool);
        }
        for pool in pools {
            pool.with(|c| Ok(c.simple_query("select 1").map(drop)?))
                .await
                .unwrap();
        }
    });
    Arc::new(app)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

fn vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    token: Option<&str>,
) -> (u16, String) {
    vote_with(rt, app, body, token, &[])
}

/// `vote`, with more request headers.
fn vote_with(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    token: Option<&str>,
    extra: &[(&str, &str)],
) -> (u16, String) {
    let mut request = req(&body.to_string());
    let bearer = token.map(|t| format!("Bearer {t}"));
    let mut headers = vec![
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(bearer) = &bearer {
        headers.push(("authorization", bearer));
    }
    headers.extend_from_slice(extra);
    request.headers = Headers::from_raw(headers);
    let out = rt.block_on(crate::route::handle(app.clone(), request));
    let body = match &out.body {
        Body::Empty => String::new(),
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        Body::Chunked(chunks) => String::from_utf8(chunks.concat()).unwrap(),
    };
    (out.status, body)
}

fn ballot(cid: &str) -> Value {
    json!({"conversation_id": cid, "tid": 7, "vote": crate::votes::WIRE_AGREE})
}

/// Node's `failJson` body.
fn node_refusal(status: u16, code: &str) -> String {
    format!(r#"{{"error":"{code}","message":"{code}","status":{status}}}"#)
}

fn agree() -> Option<i16> {
    Some(i16::try_from(StorageConvention::CURRENT.encode(VoteChoice::Agree)).unwrap())
}

/// Users, participants, extended rows and votes, counted.
fn rows(stage: &Stage) -> Vec<i64> {
    let mut c = stage.db.connect();
    ["users", "participants", "participants_extended", "votes"]
        .iter()
        .map(|table| {
            c.query_one(&format!("select count(*) from {table}"), &[])
                .unwrap()
                .get(0)
        })
        .collect()
}

/// The token Node's participant middleware issues to an anonymous member,
/// signed by the minter: `anon:<uid>` for this conversation.
fn member_token(stage: &Stage, uid: i32, pid: u32) -> String {
    polis_auth::participant_mint::mint(
        &keys(stage),
        polis_auth::participant_mint::Identity::anonymous(Uid(uid)),
        "2plain",
        polis_auth::Pid(pid),
        "fixture",
        "fixture",
        || (crate::clock::now_ms() / 1000.0) as u64,
    )
    .unwrap()
}

const AUTH_TAIL: &str = r#"","token_type":"Bearer","expires_in":31536000}}"#;

#[test]
fn a_first_vote_creates_a_participant_and_answers_with_its_token() {
    let stage = stage("first_contact_vote");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = rows(&stage);
    let (status, body) = vote(&rt, &app, ballot("2plain"), None);
    assert_eq!(status, 200, "{body}");
    // One user, its extended row and its participant, and the vote.
    let after = rows(&stage);
    assert_eq!(
        after,
        before.iter().map(|n| n + 1).collect::<Vec<_>>(),
        "users, participants, participants_extended, votes"
    );
    let mut c = stage.db.connect();
    let user = c
        .query_one(
            "select uid, hname, email, is_owner, site_owner from users order by uid desc limit 1",
            &[],
        )
        .unwrap();
    let uid: i32 = user.get(0);
    assert!(uid > 100, "a new user from the sequence");
    assert_eq!(user.get::<_, Option<String>>(1), None);
    assert_eq!(user.get::<_, Option<String>>(2), None);
    // The participant number comes from the trigger, under the
    // participant-number lock: the next after 0 and 1.
    let participant = c
        .query_one("select pid, zid from participants where uid=$1", &[&uid])
        .unwrap();
    assert_eq!(
        (participant.get::<_, i32>(0), participant.get::<_, i32>(1)),
        (2, 1)
    );
    assert_eq!(
        c.query_one(
            "select count(*) from participants_extended where zid=1 and uid=$1",
            &[&uid],
        )
        .unwrap()
        .get::<_, i64>(0),
        1
    );
    assert_eq!(
        c.query_opt(
            "select vote from votes_latest_unique where zid=1 and pid=2 and tid=7",
            &[],
        )
        .unwrap()
        .map(|row| row.get::<_, i16>(0)),
        agree()
    );
    // Row parity with Node, with one accepted difference: the user, the
    // participant and the vote are written in one transaction, so their
    // `created` values are that transaction's time (`now_as_millis()` is
    // `now()`), one equal value; Node's separate statements give rising ones.
    let created = c
        .query_one(
            "select (select created from users where uid=$1),
                    (select created from participants where uid=$1),
                    (select created from votes where zid=1 and pid=2 and tid=7)",
            &[&uid],
        )
        .unwrap();
    let (user_created, participant_created, vote_created) = (
        created.get::<_, i64>(0),
        created.get::<_, i64>(1),
        created.get::<_, i64>(2),
    );
    assert_eq!(user_created, participant_created);
    assert_eq!(participant_created, vote_created);
    // The reply: currentPid, then `auth` as its last key with Node's bytes.
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["currentPid"], json!(2));
    let start = body
        .find(r#","auth":{"token":""#)
        .expect("auth in the reply")
        + 18;
    assert!(body.ends_with(AUTH_TAIL), "{body}");
    let token = &body[start..body.len() - AUTH_TAIL.len()];
    let verified = keys(&stage)
        .verifier("fixture", "fixture")
        .unwrap()
        .verify(
            &format!("Bearer {token}"),
            "2plain",
            (crate::clock::now_ms() / 1000.0) as u64,
        )
        .expect("an anonymous participant token for this conversation");
    assert_eq!((verified.uid().0, verified.pid().0), (uid, 2));
    // Its token makes the caller a member: the same vote again creates nobody.
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(token));
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains(r#""auth""#),
        "a member's reply carries no token"
    );
    assert_eq!(rows(&stage), after);
}

#[test]
fn a_first_contact_is_refused_first_with_nothing_written() {
    let stage = stage("first_contact_refused");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = rows(&stage);
    // A closed conversation: Node's 403, nobody created.
    assert_eq!(
        vote(&rt, &app, ballot("2closed"), None),
        (403, node_refusal(403, "polis_err_conversation_is_closed"))
    );
    // A malformed field: the bytes a member's malformed vote gets.
    let malformed = json!({"conversation_id": "2plain", "tid": 7, "vote": 5});
    let member = vote(
        &rt,
        &app,
        malformed.clone(),
        Some(&member_token(&stage, 2, 0)),
    );
    assert_eq!(member.0, 400, "{}", member.1);
    assert_eq!(vote(&rt, &app, malformed, None), member);
    // A statement number out of range is handed back before any write.
    let far = json!({"conversation_id": "2plain", "tid": 1_u64 << 40, "vote": 0});
    assert_eq!(vote(&rt, &app, far, None).0, 502);
    assert_eq!(rows(&stage), before);
}

#[test]
fn with_the_first_contact_switch_off_nothing_changes() {
    let stage = stage("first_contact_off");
    let rt = runtime();
    let off = app(&stage, &rt, false);
    let before = rows(&stage);
    // As at the commit before the switch: every first contact, closed and
    // malformed ones too, is handed back before its fields are read.
    for body in [
        ballot("2plain"),
        ballot("2closed"),
        json!({"conversation_id": "2plain", "tid": 7, "vote": 5}),
    ] {
        assert_eq!(vote(&rt, &off, body, None).0, 502);
    }
    assert_eq!(rows(&stage), before);
    let keys = |app: &Arc<App>| {
        let Js::Obj(body) = health(app) else {
            unreachable!()
        };
        [
            "firstContactHandedBack",
            "firstContactCommitUnknown",
            "firstContactExtendedInfoDropped",
            "firstContactVoteNotWritten",
            "firstContactCommitConfirmed",
            "firstContactCommitUnresolved",
        ]
        .map(|key| body.get(key).is_some())
    };
    assert_eq!(
        keys(&off),
        [false; 6],
        "the health body is unchanged with the switch off"
    );
    // On: the first-contact counts, the second look's two among them. A
    // person without their vote can no longer be written, so there is no
    // count of one.
    assert_eq!(
        keys(&app(&stage, &rt, true)),
        [true, true, true, false, true, true]
    );
}

#[test]
fn a_first_contacts_admission_takes_only_its_own_pool() {
    let stage = stage("first_contact_pools");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let writer = app.post_votes.as_ref().unwrap();
    let lane = writer.first_contact.as_ref().unwrap();
    let snap = |pool: &Arc<db::Pool>| pool.evidence.snapshot();
    let pools = || {
        [
            snap(&writer.pool),
            snap(&writer.background.pool),
            snap(&writer.reads),
            snap(&lane.pool),
        ]
    };
    // Both of the first contact's connections held: it is handed back, and
    // no other pool lends it one.
    let mut held = vec![];
    for _ in 0..first_contact_limits().size {
        let (ready, wait) = std::sync::mpsc::channel();
        let (release, park) = std::sync::mpsc::channel::<()>();
        let pool = lane.pool.clone();
        let work = rt.spawn(async move {
            pool.with(move |_| {
                ready.send(()).unwrap();
                park.recv_timeout(Duration::from_secs(5))?;
                Ok(())
            })
            .await
        });
        wait.recv().unwrap();
        held.push((release, work));
    }
    let before = rows(&stage);
    let identity = || {
        let writer = app.post_votes.as_ref().unwrap();
        writer.identity_reads.as_ref().unwrap().evidence.snapshot()
    };
    let [append, notify, reads, own] = pools();
    let decision = identity();
    assert_eq!(vote(&rt, &app, ballot("2plain"), None).0, 502);
    let [append2, notify2, reads2, own2] = pools();
    assert_eq!(append2, append, "the vote append pool");
    assert_eq!(notify2, notify, "the notification pool");
    // The read-only decision runs on the identity pool, never on a members'
    // admission slot.
    assert_eq!(reads2, reads, "the members' admission reads pool");
    assert_eq!(identity()[0], decision[0] + 1);
    assert_eq!(
        own2[2],
        own[2] + 1,
        "the first contact's own acquire timed out"
    );
    assert_eq!(own2[0], own[0]);
    assert_eq!(rows(&stage), before);
    for (release, work) in held {
        release.send(()).unwrap();
        rt.block_on(work).unwrap().unwrap();
    }
    // Free again, and every connection of the vote append pool held: a first
    // vote with a star is served all the same. Its person, its vote and its
    // star take only the first contact's pool (the transaction, then the
    // star): the append pool not once. The next comment is read on the reads
    // pool after the commit, as a member's is.
    let append_held: Vec<_> = (0..4)
        .map(|_| {
            let (ready, wait) = std::sync::mpsc::channel();
            let (release, park) = std::sync::mpsc::channel::<()>();
            let pool = writer.pool.clone();
            let work = rt.spawn(async move {
                pool.with(move |_| {
                    ready.send(()).unwrap();
                    park.recv_timeout(Duration::from_secs(5))?;
                    Ok(())
                })
                .await
            });
            wait.recv().unwrap();
            (release, work)
        })
        .collect();
    let [append, _, reads, own] = pools();
    let starred = json!({"conversation_id": "2plain", "tid": 7, "vote": crate::votes::WIRE_AGREE, "starred": true});
    let (status, body) = vote(&rt, &app, starred, None);
    assert_eq!(status, 200, "{body}");
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["followOn"]["star"], json!("complete"), "{body}");
    let [append2, _, reads2, own2] = pools();
    assert_eq!(append2, append, "the vote append pool");
    assert_eq!(own2[0], own[0] + 2, "the transaction and the star");
    assert_eq!(reads2[0], reads[0] + 1, "the next comment");
    for (release, work) in append_held {
        release.send(()).unwrap();
        rt.block_on(work).unwrap().unwrap();
    }
    // A member's vote never touches the first contact's pool.
    let (status, _) = vote(
        &rt,
        &app,
        ballot("2plain"),
        Some(&member_token(&stage, 3, 1)),
    );
    assert_eq!(status, 200);
    assert_eq!(snap(&lane.pool)[0], own2[0]);
}

/// `stage`, and: conversation 6 (`2other`), open, with user 4 as its
/// participant 0; `2alias`, a second code of conversation 1.
fn stage_with_another(label: &str) -> Stage {
    let stage = stage(label);
    stage
        .db
        .connect()
        .batch_execute(
            "INSERT INTO users(uid) VALUES (4);
             INSERT INTO conversations(zid,owner,is_active,modified) VALUES (6,9,true,0);
             INSERT INTO zinvites(zid,zinvite) VALUES (6,'2other'),(1,'2alias');
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid,pid,uid,nsli) VALUES (6,0,4,0);
             ALTER TABLE participants ENABLE TRIGGER USER;",
        )
        .unwrap();
    stage
}

/// A token the minter signs, as Node's participant middleware issues it.
fn token_for(
    stage: &Stage,
    identity: polis_auth::participant_mint::Identity<'_>,
    cid: &str,
    pid: u32,
) -> String {
    polis_auth::participant_mint::mint(
        &keys(stage),
        identity,
        cid,
        polis_auth::Pid(pid),
        "fixture",
        "fixture",
        || (crate::clock::now_ms() / 1000.0) as u64,
    )
    .unwrap()
}

fn anonymous(uid: i32) -> polis_auth::participant_mint::Identity<'static> {
    polis_auth::participant_mint::Identity::anonymous(Uid(uid))
}

fn stored_vote_app(stage: &Stage, rt: &tokio::runtime::Runtime) -> Arc<App> {
    stage
        .db
        .connect()
        .batch_execute(
            "UPDATE zinvites SET zinvite='2example00' WHERE zid=1;
         INSERT INTO comments(zid,pid,uid,txt,created)
           SELECT 1,1,5,'Comment '||t,10+t FROM generate_series(0,7) t ORDER BY t;
         INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
           VALUES(1,'test',7,0,'{}')",
        )
        .unwrap();
    app_listing(
        stage,
        rt,
        true,
        Duration::from_secs(300),
        Conversations::of(&["2example00"]),
    )
}

#[test]
fn first_contact_and_rejoin_check_both_math_values_after_commit() {
    use crate::routing_weights::start::{StoredScores, tests::conversations};
    use polis_routing_draw::chain::ChainState;
    let stage = stage_with_rows_gone("stored_contacts");
    let rt = runtime();
    let mut app = stored_vote_app(&stage, &rt);
    let fixture = conversations()
        .into_iter()
        .find(|c| c.name == "no-map")
        .unwrap();
    Arc::get_mut(&mut app).unwrap().post_votes_stored_weights = Some(StoredScores::holding(
        1,
        Some((&fixture.stored, 7, ChainState::Active)),
    ));
    let mut c = stage.db.connect();
    let reads = || {
        app.post_votes
            .as_ref()
            .unwrap()
            .priorities
            .first_reads
            .load(Ordering::Relaxed)
    };
    let count = |key: &str| {
        let value: Value = serde_json::from_str(&js::stringify(&health(&app))).unwrap();
        value["storedWeights"][key].as_u64().unwrap()
    };
    for (former, tick, time, expected_reads) in [
        (None, 7i64, 0i64, 0),
        (Some((3, 1)), 7, 0, 0),
        (None, 8, 0, 1),
        (Some((2, 0)), 7, 123, 2),
    ] {
        c.execute(
            "UPDATE math_main SET math_tick=$1, last_vote_timestamp=$2",
            &[&tick, &time],
        )
        .unwrap();
        let token = former.map(|(uid, pid)| token_for(&stage, anonymous(uid), "2example00", pid));
        let key = if expected_reads == 0 {
            "stored"
        } else {
            "math_update_moved"
        };
        let before = count(key);
        let (status, body) = vote(&rt, &app, ballot("2example00"), token.as_deref());
        assert_eq!(status, 200);
        let body: Value = serde_json::from_str(&body).unwrap();
        assert!(body["auth"]["token"].is_string());
        assert_eq!(body["nextComment"]["remaining"], 7);
        assert_ne!(body["nextComment"]["tid"], 7);
        assert_eq!(reads(), expected_reads);
        assert!(count(key) > before);
    }
}

#[test]
fn a_stalled_stored_loader_leaves_votes_and_comments_answering() {
    use crate::post_comments::tests::database as comments;
    use crate::routing_weights::{
        load::Chain,
        load_database_tests::{At, Db, ENV, insert_output},
        start::{
            Start, log,
            tests::{conversations, digest},
        },
    };
    use polis_routing_draw::chain::{NOTIFY_CHANNEL, Notice};

    let stage = stage_with_rows_gone("stored_stall");
    let rt = runtime();
    let mut app = stored_vote_app(&stage, &rt);
    let db = Db::new();
    let chain = Chain {
        zid: 1,
        math_env: "test".into(),
        rule_digest: digest(),
    };
    db.chain_of(&chain, 1, "active");
    let fixture = conversations()
        .into_iter()
        .find(|c| c.name == "no-map")
        .unwrap();
    let mut su = db.su();
    insert_output(
        &mut su,
        At {
            chain: &chain,
            root: 1,
            job: 2,
            order_key: 7,
        },
        &fixture.stored,
        &json!({"math_tick":7,"last_vote_timestamp":0}),
    );
    let start = Start::over(db.connector(), ENV, "test", log());
    let scores = start.scores();
    let lookup = db::Pool::new(
        Connector::Plain(Box::new(stage.db.config.clone())),
        read_limits(),
    );
    rt.block_on(start.run(lookup, vec!["2example00".into()]));
    assert!(eventually(|| scores.lookup_plan(1).is_ok()));
    let state = Arc::get_mut(&mut app).unwrap();
    state.post_votes_stored_weights = Some(scores.clone());
    state.post_comments = Some(comments::writer_on(
        &stage.db.config,
        stage.public.as_bytes(),
        vec![],
        comments::patient_insert_limits(),
    ));

    let mut blocker = db.su();
    let mut tx = blocker.transaction().unwrap();
    tx.batch_execute("LOCK TABLE math_routing_latest IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let notice = Notice {
        env: ENV.into(),
        zid: 1,
        chain_key: chain.key().chain_key,
    };
    su.execute(
        "SELECT pg_notify($1,$2)",
        &[&NOTIFY_CHANNEL, &notice.payload().unwrap()],
    )
    .unwrap();
    let mut blocked = || {
        su.query_one(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE database=(SELECT oid FROM pg_database
         WHERE datname=current_database()) AND relation='math_routing_latest'::regclass
         AND NOT granted)",
            &[],
        )
        .unwrap()
        .get::<_, bool>(0)
    };
    assert!(eventually(&mut blocked));
    let mut c = stage.db.connect();
    c.batch_execute("UPDATE math_main SET math_tick=8").unwrap();
    let bearer = format!(
        "Bearer {}",
        token_for(&stage, anonymous(5), "2example00", 1)
    );
    let request = |path: &str, body: Value| {
        let mut r = req(&body.to_string());
        r.target = path.into();
        r.headers = Headers::from_raw([
            ("host", "localhost"),
            ("x-forwarded-proto", "https"),
            ("content-type", "application/json"),
            ("authorization", &bearer),
        ]);
        r
    };
    let vote = request(PATH, ballot("2example00"));
    let comment = request(
        crate::post_comments::PATH,
        json!({"conversation_id":"2example00","txt":"Comment during refresh"}),
    );
    let began = std::time::Instant::now();
    let (v, m) = rt.block_on(async {
        tokio::join!(
            route::handle(app.clone(), vote),
            route::handle(app.clone(), comment)
        )
    });
    assert!(began.elapsed() < Duration::from_millis(500));
    assert!(blocked());
    tx.rollback().unwrap();
    scores.stop();
    assert_eq!((v.status, m.status), (200, 200));
    let Body::Fixed(bytes) = v.body else { panic!() };
    let reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(reply["nextComment"]["tid"].is_number());
    assert_ne!(reply["nextComment"]["tid"], 7);
    assert_eq!(stored_votes(&stage, 1, 7), vec![agree()]);
    assert_eq!(
        c.query_one(
            "SELECT count(*) FROM comments WHERE txt='Comment during refresh'",
            &[]
        )
        .unwrap()
        .get::<_, i64>(0),
        1
    );
}

/// The token in a reply whose last key is `auth`, with Node's bytes:
/// `,"auth":{"token":"…","token_type":"Bearer","expires_in":31536000}}`.
fn reply_token(body: &str) -> &str {
    let start = body
        .find(r#","auth":{"token":""#)
        .unwrap_or_else(|| panic!("auth in the reply: {body}"))
        + 18;
    assert!(body.ends_with(AUTH_TAIL), "auth is the last key: {body}");
    &body[start..body.len() - AUTH_TAIL.len()]
}

/// The request identity a token carries for `2plain`: its kind, user,
/// participant and subject.
fn claims(stage: &Stage, token: &str) -> (participant::Kind, i32, u32, Option<String>) {
    let mut deferred = |_: Uid| Ok::<Option<xid_account::Account>, polis_auth::Unavailable>(None);
    let identity = keys(stage)
        .verifier("fixture", "fixture")
        .unwrap()
        .verify_for_request(
            &format!("Bearer {token}"),
            "2plain",
            None,
            (crate::clock::now_ms() / 1000.0) as u64,
            &mut xid_account::Check {
                db: &mut deferred,
                admin_uids: &[],
            },
        )
        .unwrap()
        .expect("a participant token");
    assert!(
        identity.same_conversation(),
        "a token for this conversation"
    );
    (
        identity.kind,
        identity.uid().unwrap().0,
        identity.pid().unwrap().0,
        identity.subject().map(str::to_owned),
    )
}

fn newest_user(stage: &Stage) -> i32 {
    stage
        .db
        .connect()
        .query_one("select max(uid) from users", &[])
        .unwrap()
        .get(0)
}

#[test]
fn an_anonymous_token_for_another_conversation_is_a_new_person() {
    let stage = stage_with_another("first_contact_other_anonymous");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    // A token for another conversation, and one for a code that names
    // nothing (another conversation too, as Node counts it): each a new
    // user, participant and vote, and a token for this conversation.
    for (cid, pid) in [("2other", 2), ("2gone", 3)] {
        let before = rows(&stage);
        let presented = token_for(&stage, anonymous(4), cid, 0);
        let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&presented));
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            rows(&stage),
            before.iter().map(|n| n + 1).collect::<Vec<_>>()
        );
        let uid = newest_user(&stage);
        assert!(uid > 100, "a new user, not the token's");
        let value: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(value["currentPid"], json!(pid));
        assert_eq!(
            claims(&stage, reply_token(&body)),
            (participant::Kind::Anonymous, uid, pid, None)
        );
    }
    // A token for another code of this conversation is this conversation's:
    // handed back, nobody created.
    let before = rows(&stage);
    let alias = token_for(&stage, anonymous(2), "2alias", 0);
    assert_eq!(vote(&rt, &app, ballot("2plain"), Some(&alias)).0, 502);
    // With an external id named, it stays Node's.
    let other = token_for(&stage, anonymous(4), "2other", 0);
    let named = json!({"conversation_id": "2plain", "tid": 7, "vote": 0, "xid": "x-1"});
    assert_eq!(vote(&rt, &app, named, Some(&other)).0, 502);
    assert_eq!(rows(&stage), before);
}

#[test]
fn an_accounts_token_for_another_conversation_keeps_its_user() {
    let stage = stage_with_another("first_contact_other_account");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let account = |uid: i32, cid: &str| {
        token_for(
            &stage,
            polis_auth::participant_mint::Identity::standard_user(Uid(uid), "auth0|fixture")
                .unwrap(),
            cid,
            0,
        )
    };
    let before = rows(&stage);
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&account(4, "2other")));
    assert_eq!(status, 200, "{body}");
    // No user; a participant, its extended row and the vote.
    assert_eq!(
        rows(&stage),
        vec![before[0], before[1] + 1, before[2] + 1, before[3] + 1]
    );
    let mut c = stage.db.connect();
    assert_eq!(
        c.query_one("select pid from participants where zid=1 and uid=4", &[])
            .unwrap()
            .get::<_, i32>(0),
        2
    );
    let token = reply_token(&body).to_owned();
    assert_eq!(
        claims(&stage, &token),
        (
            participant::Kind::StandardUser,
            4,
            2,
            Some("auth0|fixture".into())
        )
    );
    // Its new token makes it a member: no token in the reply, nobody new.
    let after = rows(&stage);
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&token));
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(r#""auth""#));
    assert_eq!(rows(&stage), after);
    // An account that is already a participant here, or a token for another
    // code of this conversation: handed back, nothing written.
    assert_eq!(
        vote(&rt, &app, ballot("2plain"), Some(&account(2, "2other"))).0,
        502
    );
    assert_eq!(
        vote(&rt, &app, ballot("2plain"), Some(&account(4, "2alias"))).0,
        502
    );
    assert_eq!(rows(&stage), after);
}

#[test]
fn with_the_first_contact_switch_off_tokens_for_another_conversation_are_handed_back() {
    let stage = stage_with_another("first_contact_other_off");
    let rt = runtime();
    let off = app(&stage, &rt, false);
    let before = rows(&stage);
    for presented in [
        token_for(&stage, anonymous(4), "2other", 0),
        token_for(
            &stage,
            polis_auth::participant_mint::Identity::standard_user(Uid(4), "auth0|fixture").unwrap(),
            "2other",
            0,
        ),
    ] {
        assert_eq!(vote(&rt, &off, ballot("2plain"), Some(&presented)).0, 502);
    }
    assert_eq!(rows(&stage), before);
}

/// Drops members' rows: uid 3's (participant 1) and uid 2's (participant 0),
/// and gives participant number 1 to another person, uid 5, as the highest
/// plus one would after uid 3's row was removed.
fn stage_with_rows_gone(label: &str) -> Stage {
    let stage = stage(label);
    stage
        .db
        .connect()
        .batch_execute(
            "INSERT INTO users(uid) VALUES (5);
             DELETE FROM participants WHERE zid=1 AND uid IN (2,3);
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid,pid,uid,nsli) VALUES (1,1,5,0);
             ALTER TABLE participants ENABLE TRIGGER USER;",
        )
        .unwrap();
    stage
}

fn pid_of(stage: &Stage, zid: i32, uid: i32) -> Option<i32> {
    stage
        .db
        .connect()
        .query_opt(
            "select pid from participants where zid=$1 and uid=$2",
            &[&zid, &uid],
        )
        .unwrap()
        .map(|row| row.get(0))
}

/// A valid participant token whose row is gone gets a new participant for its
/// user and a new token, and never votes under the number it carries, which
/// here is another person's.
#[test]
fn a_member_whose_row_is_gone_gets_a_new_row_and_a_new_token() {
    let stage = stage_with_rows_gone("first_contact_rejoin");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    // An anonymous member, its number now uid 5's.
    let before = rows(&stage);
    let stale = member_token(&stage, 3, 1);
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&stale));
    assert_eq!(status, 200, "{body}");
    // No user; a participant, its extended row and the vote.
    assert_eq!(
        rows(&stage),
        vec![before[0], before[1] + 1, before[2] + 1, before[3] + 1]
    );
    assert_eq!(pid_of(&stage, 1, 3), Some(2));
    assert_eq!(stored_votes(&stage, 2, 7), vec![agree()]);
    assert!(
        stored_votes(&stage, 1, 7).is_empty(),
        "nothing under uid 5's number"
    );
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["currentPid"], json!(2));
    let token = reply_token(&body).to_owned();
    assert_eq!(
        claims(&stage, &token),
        (participant::Kind::Anonymous, 3, 2, None)
    );
    // Its new token makes it a member: no token in the reply, nobody new.
    let after = rows(&stage);
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&token));
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(r#""auth""#));
    assert_eq!(rows(&stage), after);
    // A signed-in member keeps its account: a standard-user token back.
    let signed = token_for(
        &stage,
        polis_auth::participant_mint::Identity::standard_user(Uid(2), "auth0|fixture").unwrap(),
        "2plain",
        0,
    );
    let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&signed));
    assert_eq!(status, 200, "{body}");
    assert_eq!(pid_of(&stage, 1, 2), Some(3));
    assert_eq!(
        claims(&stage, reply_token(&body)),
        (
            participant::Kind::StandardUser,
            2,
            3,
            Some("auth0|fixture".into())
        )
    );
}

/// Where the rule does not reach, a member token with no row of its own
/// stays handed back with nothing written; into a closed conversation it is
/// refused first, with nothing written and no token.
#[test]
fn a_member_token_without_its_row_is_otherwise_handed_back_or_refused_first() {
    let stage = stage_with_rows_gone("first_contact_rejoin_not");
    let rt = runtime();
    let before = rows(&stage);
    // The first-contact switch off: handed back, as before the rule.
    let off = app(&stage, &rt, false);
    assert_eq!(
        vote(
            &rt,
            &off,
            ballot("2plain"),
            Some(&member_token(&stage, 3, 1))
        )
        .0,
        502
    );
    let on = app(&stage, &rt, true);
    // A row with another number is not the token's: handed back.
    assert_eq!(
        vote(
            &rt,
            &on,
            ballot("2plain"),
            Some(&member_token(&stage, 5, 4))
        )
        .0,
        502
    );
    // A user that no longer exists: handed back.
    assert_eq!(
        vote(
            &rt,
            &on,
            ballot("2plain"),
            Some(&member_token(&stage, 77, 1))
        )
        .0,
        502
    );
    // A Treevite conversation: with no row there is no membership, and Node
    // admits nobody new without an invite. Handed back.
    stage
        .db
        .connect()
        .batch_execute("UPDATE conversations SET treevite_enabled=true WHERE zid=1")
        .unwrap();
    assert_eq!(
        vote(
            &rt,
            &on,
            ballot("2plain"),
            Some(&member_token(&stage, 3, 1))
        )
        .0,
        502
    );
    // Closed: Node's 403, nobody created, no token.
    let closed = token_for(&stage, anonymous(2), "2closed", 0);
    assert_eq!(
        vote(&rt, &on, ballot("2closed"), Some(&closed)),
        (403, node_refusal(403, "polis_err_conversation_is_closed"))
    );
    assert_eq!(rows(&stage), before);
}

/// The rule reaches a conversation that requires external ids, and one that
/// keeps an allow-list: those rules stop a new user, and a member whose row is
/// gone is a known one. An anonymous member and a signed-in member each get a
/// new number and a new token; nothing goes under the old number.
#[test]
fn a_member_whose_row_is_gone_gets_a_new_row_where_external_ids_or_an_allow_list_are_required() {
    for (label, rule) in [
        ("first_contact_rejoin_xid_required", "xid_required=true"),
        ("first_contact_rejoin_allow_list", "use_xid_whitelist=true"),
    ] {
        let stage = stage_with_rows_gone(label);
        stage
            .db
            .connect()
            .batch_execute(&format!("UPDATE conversations SET {rule} WHERE zid=1"))
            .unwrap();
        let rt = runtime();
        let app = app(&stage, &rt, true);
        let before = rows(&stage);
        let (status, body) = vote(
            &rt,
            &app,
            ballot("2plain"),
            Some(&member_token(&stage, 3, 1)),
        );
        assert_eq!(status, 200, "{rule}: {body}");
        assert_eq!(
            rows(&stage),
            vec![before[0], before[1] + 1, before[2] + 1, before[3] + 1],
            "{rule}"
        );
        assert_eq!(pid_of(&stage, 1, 3), Some(2), "{rule}");
        assert_eq!(stored_votes(&stage, 2, 7), vec![agree()], "{rule}");
        assert!(
            stored_votes(&stage, 1, 7).is_empty(),
            "{rule}: nothing under uid 5's number"
        );
        assert_eq!(
            claims(&stage, reply_token(&body)),
            (participant::Kind::Anonymous, 3, 2, None),
            "{rule}"
        );
        let after = rows(&stage);
        let signed = token_for(
            &stage,
            polis_auth::participant_mint::Identity::standard_user(Uid(2), "auth0|fixture").unwrap(),
            "2plain",
            0,
        );
        let (status, body) = vote(&rt, &app, ballot("2plain"), Some(&signed));
        assert_eq!(status, 200, "{rule}: {body}");
        assert_eq!(
            rows(&stage),
            vec![after[0], after[1] + 1, after[2] + 1, after[3] + 1],
            "{rule}"
        );
        assert_eq!(pid_of(&stage, 1, 2), Some(3), "{rule}");
        assert_eq!(stored_votes(&stage, 3, 7), vec![agree()], "{rule}");
        assert!(stored_votes(&stage, 0, 7).is_empty(), "{rule}");
        assert_eq!(
            claims(&stage, reply_token(&body)),
            (
                participant::Kind::StandardUser,
                2,
                3,
                Some("auth0|fixture".into())
            ),
            "{rule}"
        );
    }
}

/// A member token whose row is gone is identity work: the rejoin's reads take
/// the identity pool. The members' admission pool lends only the admission
/// that found the row missing and, after the commit, the next comment, as
/// for a first contact.
#[test]
fn a_rejoins_reads_take_the_identity_pool_not_a_members_slot() {
    let stage = stage_with_rows_gone("first_contact_rejoin_pools");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let writer = app.post_votes.as_ref().unwrap();
    let identity = || writer.identity_reads.as_ref().unwrap().evidence.snapshot();
    let reads = || writer.reads.evidence.snapshot();
    let (identity_before, reads_before) = (identity(), reads());
    let (status, body) = vote(
        &rt,
        &app,
        ballot("2plain"),
        Some(&member_token(&stage, 3, 1)),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        identity()[0],
        identity_before[0] + 1,
        "the rejoin's reads, on the identity pool"
    );
    assert_eq!(
        reads()[0],
        reads_before[0] + 2,
        "the members' pool: the admission and the next comment only"
    );
}

/// A token issued for another conversation, anonymous or a signed-in
/// account's, on a first contact into a closed conversation gets Node's 403
/// with nothing written and no token, as a first vote with no token does.
#[test]
fn a_token_for_another_conversation_into_a_closed_conversation_is_refused_first() {
    let stage = stage_with_another("first_contact_other_closed");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = rows(&stage);
    let tokens = [
        token_for(&stage, anonymous(4), "2other", 0),
        token_for(
            &stage,
            polis_auth::participant_mint::Identity::standard_user(Uid(4), "auth0|fixture").unwrap(),
            "2other",
            0,
        ),
    ];
    for presented in &tokens {
        assert_eq!(
            vote(&rt, &app, ballot("2closed"), Some(presented)),
            (403, node_refusal(403, "polis_err_conversation_is_closed"))
        );
    }
    // Closed, with a rule Node answers before it creates anybody: handed
    // back, as a first vote with no token is.
    stage
        .db
        .connect()
        .batch_execute("UPDATE conversations SET xid_required=true WHERE zid=5")
        .unwrap();
    for presented in &tokens {
        assert_eq!(vote(&rt, &app, ballot("2closed"), Some(presented)).0, 502);
    }
    assert_eq!(rows(&stage), before);
}

/// With the first-contact switch on, a request with no token into a
/// Treevite conversation is still not a first contact Rust answers: with no
/// external id, or one bound to nobody, Node creates a user before its
/// Treevite refusal, so the request is handed back; with an external id
/// bound to an ordinary user Node creates nobody and its 401 is answered.
/// Nothing is written in any case.
#[test]
fn with_the_first_contact_switch_on_a_tokenless_treevite_request_is_not_created() {
    let stage = stage("first_contact_treevite");
    stage
        .db
        .connect()
        .batch_execute(
            "INSERT INTO conversations(zid,owner,is_active,modified,treevite_enabled)
               VALUES (3,9,true,0,true);
             INSERT INTO zinvites(zid,zinvite) VALUES (3,'2tree');
             INSERT INTO xids(uid,owner,xid) VALUES (3,9,'x3');",
        )
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let xids = || -> i64 {
        stage
            .db
            .connect()
            .query_one("select count(*) from xids", &[])
            .unwrap()
            .get(0)
    };
    let (before, bound) = (rows(&stage), xids());
    let named = |xid: &str| {
        let mut body = ballot("2tree");
        body["xid"] = json!(xid);
        body
    };
    assert_eq!(
        vote(&rt, &app, ballot("2tree"), None).0,
        502,
        "no external id"
    );
    assert_eq!(
        vote(&rt, &app, named("unbound"), None).0,
        502,
        "an unbound one"
    );
    assert_eq!(
        vote(&rt, &app, named("x3"), None),
        (401, node_refusal(401, "polis_err_treevite_auth_required")),
        "an external id bound to an ordinary user"
    );
    assert_eq!(rows(&stage), before, "nothing is created");
    assert_eq!(xids(), bound, "no external id is bound");
}

/// `stage`, with the published migration that adds the extended row's
/// `origin` column (the fixture database applies only the migrations the
/// vote writer's other tests need).
fn stage_with_origin(label: &str) -> Stage {
    let stage = stage(label);
    stage
        .db
        .connect()
        .batch_execute(include_str!(
            "../../../server/postgres/migrations/000003_add_origin_permanent_cookie_columns.sql"
        ))
        .unwrap();
    stage
}

/// Waits until the notification lane has finished everything it admitted:
/// the extended-row write and the vote's notification state.
fn lane_idle(rt: &tokio::runtime::Runtime, app: &Arc<App>) {
    rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while notifications_in_flight(app) > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the notification lane never went idle");
    });
}

/// The newest user's extended row in conversation 1: referrer and origin.
fn extended(stage: &Stage) -> (Option<String>, Option<String>) {
    let row = stage
        .db
        .connect()
        .query_one(
            "select referrer, origin from participants_extended
             where zid=1 and uid=(select max(uid) from users)",
            &[],
        )
        .unwrap();
    (row.get(0), row.get(1))
}

fn extended_dropped(app: &Arc<App>) -> u64 {
    app.post_votes
        .as_ref()
        .unwrap()
        .background
        .extended_info_dropped
        .load(Ordering::Relaxed)
}

#[test]
fn a_first_contact_records_its_referrer_and_origin_as_node_does() {
    let stage = stage_with_origin("first_contact_extended");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let some = |s: &str| Some(s.to_owned());
    // Over the columns' 9999 characters before its query, and within them
    // after it is dropped.
    let long_path = format!("https://example.org/{}", "p".repeat(9990));
    let long_query = format!("https://example.org/embed?{}", "q".repeat(10_000));
    let long_origin = format!("https://{}.example.org", "o".repeat(9990));
    // Each case: the request's headers, then the row Node's
    // `addParticipantAndMetadata` leaves (participant.ts), and whether its
    // one update fails (a value longer than its column).
    type Case<'a> = (
        Vec<(&'a str, &'a str)>,
        (Option<String>, Option<String>),
        bool,
    );
    let cases: Vec<Case> = vec![
        (
            vec![
                (
                    "referer",
                    "https://example.org/embed/2plain?xid=x1&ui=0#top",
                ),
                ("origin", "https://example.org"),
            ],
            (
                some("https://example.org/embed/2plain"),
                some("https://example.org"),
            ),
            false,
        ),
        (
            vec![("referer", "https://example.org/page")],
            (some("https://example.org/page"), None),
            false,
        ),
        (
            vec![("origin", "https://example.org")],
            (None, some("https://example.org")),
            false,
        ),
        (vec![], (None, None), false),
        // Node reads `referrer` when `referer` is absent or empty, and stops
        // at the first `?` or `#`, whichever comes first.
        (
            vec![("referrer", "https://example.org/a#b?c")],
            (some("https://example.org/a"), None),
            false,
        ),
        (
            vec![("referer", ""), ("referrer", "https://example.org/b?c")],
            (some("https://example.org/b"), None),
            false,
        ),
        // A referrer that is only a query is stored empty; an empty origin is
        // not stored.
        (
            vec![("referer", "?xid=x2"), ("origin", "")],
            (some(""), None),
            false,
        ),
        (
            vec![("referer", long_query.as_str())],
            (some("https://example.org/embed"), None),
            false,
        ),
        // Too long for its column: the update fails and neither is written.
        (
            vec![
                ("referer", long_path.as_str()),
                ("origin", "https://example.org"),
            ],
            (None, None),
            true,
        ),
        (
            vec![
                ("referer", "https://example.org/c"),
                ("origin", long_origin.as_str()),
            ],
            (None, None),
            true,
        ),
    ];
    for (headers, expected, fails) in cases {
        let dropped = extended_dropped(&app);
        let before = rows(&stage);
        let (status, body) = vote_with(&rt, &app, ballot("2plain"), None, &headers);
        assert_eq!(status, 200, "{body}");
        assert!(body.ends_with(AUTH_TAIL), "{body}");
        assert_eq!(
            rows(&stage),
            before.iter().map(|n| n + 1).collect::<Vec<_>>()
        );
        lane_idle(&rt, &app);
        assert_eq!(extended(&stage), expected, "{:?}", headers.len());
        assert_eq!(extended_dropped(&app), dropped + u64::from(fails));
    }
    // A member's vote writes no extended row, whatever its headers say.
    let member = member_token(&stage, 2, 0);
    let (status, _) = vote_with(
        &rt,
        &app,
        ballot("2plain"),
        Some(&member),
        &[
            ("referer", "https://example.org/member"),
            ("origin", "https://example.org"),
        ],
    );
    assert_eq!(status, 200);
    lane_idle(&rt, &app);
    assert_eq!(
        stage
            .db
            .connect()
            .query_one(
                "select count(*) from participants_extended where uid=2",
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
        0
    );
}

#[test]
fn with_the_lane_full_a_first_vote_answers_with_its_token_and_counts_the_drop() {
    let stage = stage_with_origin("first_contact_extended_full");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let lane = &app.post_votes.as_ref().unwrap().background;
    // Every admission permit of the notification lane is taken.
    let held = lane.admitted.clone().try_acquire_many_owned(64).unwrap();
    let before = rows(&stage);
    let (status, body) = vote_with(
        &rt,
        &app,
        ballot("2plain"),
        None,
        &[
            ("referer", "https://example.org/full?xid=x3"),
            ("origin", "https://example.org"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.ends_with(AUTH_TAIL), "{body}");
    assert_eq!(
        rows(&stage),
        before.iter().map(|n| n + 1).collect::<Vec<_>>()
    );
    assert_eq!(extended_dropped(&app), 1);
    let Js::Obj(health) = health(&app) else {
        unreachable!()
    };
    assert_eq!(
        health.get("firstContactExtendedInfoDropped"),
        Some(&Js::Num(1.0))
    );
    drop(held);
    lane_idle(&rt, &app);
    assert_eq!(
        extended(&stage),
        (None, None),
        "a dropped write is not retried"
    );
}

#[test]
fn with_the_first_contact_switch_off_no_extended_row_is_written() {
    let stage = stage_with_origin("first_contact_extended_off");
    let rt = runtime();
    let off = app(&stage, &rt, false);
    let before = rows(&stage);
    let headers = [
        ("referer", "https://example.org/off?xid=x4"),
        ("origin", "https://example.org"),
    ];
    assert_eq!(
        vote_with(&rt, &off, ballot("2plain"), None, &headers).0,
        502
    );
    assert_eq!(rows(&stage), before);
    let member = member_token(&stage, 2, 0);
    assert_eq!(
        vote_with(&rt, &off, ballot("2plain"), Some(&member), &headers).0,
        200
    );
    lane_idle(&rt, &off);
    let mut c = stage.db.connect();
    assert_eq!(
        c.query_one("select count(*) from participants_extended", &[])
            .unwrap()
            .get::<_, i64>(0),
        before[2]
    );
    let Js::Obj(health) = health(&off) else {
        unreachable!()
    };
    assert!(health.get("firstContactExtendedInfoDropped").is_none());
}

/// A first vote whose request is cancelled (as the listener's request
/// deadline cancels it) once `ready` holds of its dispatch, and never before
/// that: the request is dropped, never answered. `fault` is the pause the
/// first-contact task is given, released only after the request is gone.
/// Returns once that task has ended, with its observation.
fn cancelled_first_vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    fault: Option<Fault>,
    ready: impl Fn(&DispatchState) -> bool,
) -> DispatchObservation {
    let mut request = req(&body.to_string());
    request.headers = Headers::from_raw([
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ]);
    let observation = DispatchObservation::default();
    observation.lock().unwrap().fault = fault;
    let watched = observation.clone();
    let app = app.clone();
    let route = rt.spawn(async move {
        let mut route = Box::pin(crate::route::handle(app, request));
        std::future::poll_fn(|cx| {
            observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
        })
        .await
    });
    assert!(
        eventually(|| ready(&observation.lock().unwrap())),
        "the first contact never reached the state the request is cancelled in"
    );
    route.abort();
    match rt.block_on(route) {
        Err(error) => assert!(error.is_cancelled(), "the request panicked: {error}"),
        Ok(out) => panic!(
            "the request must be cancelled before it is answered, not answered {}",
            out.status
        ),
    }
    observation.lock().unwrap().worker_released = true;
    assert!(
        eventually(|| observation.lock().unwrap().finished),
        "the first-contact task never ended"
    );
    observation
}

/// Waits, up to five seconds, until `done` holds.
fn eventually(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

/// Votes of participant `pid` on statement `tid` of conversation 1, as stored.
fn stored_votes(stage: &Stage, pid: i32, tid: i32) -> Vec<Option<i16>> {
    stage
        .db
        .connect()
        .query(
            "select vote from votes where zid=1 and pid=$1 and tid=$2",
            &[&pid, &tid],
        )
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[test]
fn a_request_cancelled_while_its_person_is_created_still_writes_the_vote_once() {
    let stage = stage("first_contact_cancelled");
    // The creating operation's blocking work waits at its pause before its
    // transaction until the request has been cancelled, so the request is
    // always gone while its person is being created: before the creating
    // commit and before the vote's dispatch, however the host schedules the
    // test. The vote on statement 8 is always refused, inside the same
    // transaction as its person.
    stage
        .db
        .connect()
        .batch_execute(
            "CREATE FUNCTION refuse_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN IF NEW.tid = 8 THEN RAISE EXCEPTION 'fixture'; END IF; RETURN NEW; END $$;
             CREATE TRIGGER refuse_vote BEFORE INSERT ON votes FOR EACH ROW EXECUTE FUNCTION refuse_vote();",
        )
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let creating = |state: &DispatchState| state.worker_paused;

    // Cancelled during creation: the person and their vote are committed
    // together after the request is gone, the vote exactly once.
    let before = rows(&stage);
    let observation = cancelled_first_vote(
        &rt,
        &app,
        ballot("2plain"),
        Some(Fault::PauseBeforeCommit),
        |state| {
            // Nothing is committed while the request is still there.
            creating(state) && rows(&stage) == before
        },
    );
    let expected = vec![before[0] + 1, before[1] + 1, before[2] + 1, before[3] + 1];
    assert!(
        eventually(|| rows(&stage) == expected),
        "the created person's vote was never written: {:?} -> {:?}",
        before,
        rows(&stage)
    );
    assert_eq!(
        rows(&stage),
        expected,
        "users, participants, participants_extended, votes"
    );
    assert_eq!(stored_votes(&stage, 2, 7), vec![agree()]);
    assert!(observation.lock().unwrap().finished);
    let created = newest_user(&stage);
    assert_eq!(
        stage
            .db
            .connect()
            .query_one(
                "select pid from participants where zid=1 and uid=$1",
                &[&created]
            )
            .unwrap()
            .get::<_, i32>(0),
        2
    );

    // Cancelled during creation, and the vote is refused: the person rolls
    // back with it. Neither exists, and nothing is left that could write.
    let before = rows(&stage);
    let body = json!({"conversation_id": "2plain", "tid": 8, "vote": crate::votes::WIRE_AGREE});
    cancelled_first_vote(&rt, &app, body, Some(Fault::PauseBeforeCommit), |state| {
        creating(state) && rows(&stage) == before
    });
    assert_eq!(
        rows(&stage),
        before,
        "users, participants, participants_extended, votes"
    );
    assert!(stored_votes(&stage, 3, 8).is_empty());

    // Cancelled before the creating commit with the first-contact pool full:
    // handed back with nothing written, and no vote dispatched later.
    let writer = app.post_votes.as_ref().unwrap();
    let pool = writer.first_contact.as_ref().unwrap().pool.clone();
    let (release, held): (Vec<_>, Vec<_>) = (0..first_contact_limits().size)
        .map(|_| {
            let (ready, wait) = std::sync::mpsc::channel();
            let (release, hold) = std::sync::mpsc::channel::<()>();
            let pool = pool.clone();
            let held = rt.spawn(async move {
                pool.with(move |_| {
                    ready.send(()).unwrap();
                    let _ = hold.recv_timeout(Duration::from_secs(5));
                    Ok(())
                })
                .await
            });
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            (release, held)
        })
        .unzip();
    // Cancelled once its first-contact task exists, and the task has ended
    // (its connection wait ran out) before the pool is let go: nothing is
    // left that could write later.
    let before = rows(&stage);
    let observation = cancelled_first_vote(&rt, &app, ballot("2plain"), None, |state| {
        state.task.is_some()
    });
    for release in release {
        release.send(()).unwrap();
    }
    for held in held {
        rt.block_on(held).unwrap().unwrap();
    }
    assert_eq!(rows(&stage), before, "handed back before any write");
    assert!(observation.lock().unwrap().finished);
}

/// A first vote with no token, as a new person sends it.
fn first_request() -> Request {
    let mut request = req(&ballot("2plain").to_string());
    request.headers = Headers::from_raw([
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ]);
    request
}

fn marked_for_node(out: &Outgoing) -> bool {
    out.headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("x-polis-vote-dispatch"))
}

/// What a first vote answers.
#[derive(Debug, PartialEq, Eq)]
enum Answer {
    /// 500, unmarked, Node's `polis_err_vote`: a claimed write never handed
    /// to Node.
    Failed,
    /// 502 with the pre-dispatch marker: nginx gives the request to Node.
    HandedBack,
    /// 200, unmarked, with the person's token as its last key and the
    /// follow-on complete.
    Served,
    /// 200, unmarked, with the person's token as its last key and the vote's
    /// receipt, its follow-on degraded.
    Degraded,
}

fn answer_of(out: &Outgoing, body: &str) -> Answer {
    let marked = marked_for_node(out);
    match out.status {
        502 if marked => Answer::HandedBack,
        500 if !marked && body.contains(crate::post_votes::FAILED_WRITE) => Answer::Failed,
        200 if !marked && !reply_token(body).is_empty() => {
            let value: Value = serde_json::from_str(body).unwrap();
            if value["followOn"]["nextComment"] == "degraded" {
                Answer::Degraded
            } else {
                Answer::Served
            }
        }
        status => panic!("unexpected answer {status}: {body}"),
    }
}

/// A person and their vote: users, participants and participants_extended,
/// then votes and votes_latest_unique, counted.
fn person_and_vote(stage: &Stage) -> [i64; 5] {
    let mut c = stage.db.connect();
    [
        "users",
        "participants",
        "participants_extended",
        "votes",
        "votes_latest_unique",
    ]
    .map(|table| {
        c.query_one(&format!("select count(*) from {table}"), &[])
            .unwrap()
            .get(0)
    })
}

/// The five counts after a first vote that wrote both (`both`) or neither.
fn after(before: [i64; 5], both: bool) -> [i64; 5] {
    before.map(|n| n + i64::from(both))
}

/// What a state is counted as, in `/health`.
#[derive(Clone, Copy, Debug)]
enum Counted {
    HandedBack,
    FirstContactHandedBack,
    Confirmed,
    Unresolved,
    Aborted,
    Degraded,
    Served,
}

impl Counted {
    /// The process's counter, which tests running beside this one also
    /// raise: a state is asserted to raise it, never to leave the others.
    fn read(self) -> u64 {
        match self {
            Self::HandedBack => &HANDED_BACK,
            Self::FirstContactHandedBack => &FIRST_CONTACT_HANDED_BACK,
            Self::Confirmed => &FIRST_CONTACT_CONFIRMED,
            Self::Unresolved => &FIRST_CONTACT_UNRESOLVED,
            Self::Aborted => &FIRST_CONTACT_ABORTED,
            Self::Degraded => &DEGRADED,
            Self::Served => &SERVED,
        }
        .load(Ordering::Relaxed)
    }
}

/// The state table of a first vote: each state with a fault injected at that
/// point, from before its one transaction to its reply. Every row writes the
/// person and the vote together or neither (users, participants,
/// participants_extended, votes and votes_latest_unique), and asserts its
/// answer, the pre-dispatch marker (on a hand-back only) and what it is
/// counted as. A COMMIT refused at its end is looked at again and handed
/// back as nothing written.
#[test]
fn every_state_of_a_first_vote_writes_its_person_and_vote_together_or_neither() {
    let stage = stage("first_contact_states");
    // The vote on statement 8 is refused by its own statement, inside the
    // transaction; the one on statement 9 at COMMIT.
    stage
        .db
        .connect()
        .batch_execute(
            "CREATE FUNCTION refuse_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'fixture'; END $$;
             CREATE TRIGGER refuse_vote BEFORE INSERT ON votes FOR EACH ROW
             WHEN (NEW.tid = 8) EXECUTE FUNCTION refuse_vote();
             CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON votes
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.tid = 9) EXECUTE FUNCTION refuse_vote();",
        )
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let lane = || {
        app.post_votes
            .as_ref()
            .unwrap()
            .first_contact
            .as_ref()
            .unwrap()
            .pool
            .clone()
    };
    let on = |tid: u64| json!({"conversation_id": "2plain", "tid": tid, "vote": crate::votes::WIRE_AGREE});
    // (state, fault, body, answer, both written, counted)
    let table = [
        (
            "a statement number out of range, before dispatch",
            None,
            on(1_u64 << 40),
            Answer::HandedBack,
            false,
            Counted::HandedBack,
        ),
        (
            "the task, before the transaction",
            Some(Fault::BeforeCreate),
            on(7),
            Answer::HandedBack,
            false,
            Counted::HandedBack,
        ),
        (
            "the worker unwinds before the transaction",
            Some(Fault::InWorkerBeforeCommit),
            on(7),
            Answer::HandedBack,
            false,
            Counted::FirstContactHandedBack,
        ),
        (
            "the vote's own statement refused, after the person's rows",
            None,
            on(8),
            Answer::HandedBack,
            false,
            Counted::FirstContactHandedBack,
        ),
        (
            "the COMMIT refused: the second look finds it aborted",
            None,
            on(9),
            Answer::HandedBack,
            false,
            Counted::Aborted,
        ),
        (
            "the worker unwinds after the acknowledged COMMIT",
            Some(Fault::InWorkerAfterCommit),
            on(7),
            Answer::Served,
            true,
            Counted::Served,
        ),
        (
            "the pool fails after the acknowledged COMMIT",
            Some(Fault::PoolErrorAfterCommit),
            on(7),
            Answer::Served,
            true,
            Counted::Served,
        ),
        (
            "the task, after the COMMIT and before the token",
            Some(Fault::AfterCommit),
            on(7),
            Answer::Degraded,
            true,
            Counted::Degraded,
        ),
        (
            "the task, after the follow-on and before the request is told",
            Some(Fault::AfterFollowOn),
            on(7),
            Answer::Degraded,
            true,
            Counted::Degraded,
        ),
        (
            "no fault",
            None,
            on(7),
            Answer::Served,
            true,
            Counted::Served,
        ),
    ];
    for (state, fault, body, answer, both, counted) in table {
        let before = person_and_vote(&stage);
        let count = counted.read();
        let (out, reply, _) = first_vote_with(&rt, &app, body, fault);
        if fault == Some(Fault::PoolErrorAfterCommit) {
            lane().clear_idle_poison();
        }
        assert_eq!(answer_of(&out, &reply), answer, "{state}: {reply}");
        assert_eq!(
            person_and_vote(&stage),
            after(before, both),
            "{state}: users, participants, participants_extended, votes, votes_latest_unique"
        );
        assert!(counted.read() > count, "{state}: counted as {counted:?}");
        if both {
            // The token names the person whose vote was written.
            let pid = i32::try_from(claims(&stage, reply_token(&reply)).2).unwrap();
            assert_eq!(stored_votes(&stage, pid, 7), vec![agree()], "{state}");
        }
    }

    // The runtime stopped while the transaction waits between the person's
    // rows and the vote's statements: no answer; the server ends the idle
    // transaction and nothing is written, then or once the worker goes on.
    // Stopped after the acknowledged COMMIT: no answer, and both exist.
    for (state, pause, both) in [
        (
            "runtime stopped inside the transaction",
            Fault::PauseInTransaction,
            false,
        ),
        (
            "runtime stopped after the acknowledged COMMIT",
            Fault::PauseAfterCommit,
            true,
        ),
    ] {
        let stopping = runtime();
        let stopped = app_with_lane_lifetime(&stage, &stopping, true, Duration::from_secs(300));
        let before = person_and_vote(&stage);
        let observation = DispatchObservation::default();
        observation.lock().unwrap().fault = Some(pause);
        let watched = observation.clone();
        let answered = Arc::new(Mutex::new(None));
        let reply = answered.clone();
        stopping.spawn(async move {
            let mut route = Box::pin(crate::route::handle(stopped, first_request()));
            let out = std::future::poll_fn(|cx| {
                observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
            })
            .await;
            *reply.lock().unwrap() = Some(out.status);
        });
        assert!(
            eventually(|| observation.lock().unwrap().worker_paused),
            "{state}: the worker reached its pause"
        );
        stopping.shutdown_background();
        // Past the transaction's one-second idle bound.
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(person_and_vote(&stage), after(before, both), "{state}");
        observation.lock().unwrap().worker_released = true;
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            person_and_vote(&stage),
            after(before, both),
            "{state}: once the worker goes on"
        );
        assert_eq!(*answered.lock().unwrap(), None, "{state}: no answer");
    }
}

/// A first vote with `body` and `fault`: the answer, its body, and what was
/// recorded, once the first-contact task has ended.
fn first_vote_with(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    fault: Option<Fault>,
) -> (Outgoing, String, DispatchObservation) {
    let observation = DispatchObservation::default();
    observation.lock().unwrap().fault = fault;
    let mut request = req(&body.to_string());
    request.headers = first_request().headers;
    let app = app.clone();
    let out = rt.block_on(async {
        let mut route = Box::pin(crate::route::handle(app, request));
        std::future::poll_fn(|cx| {
            observing_dispatch(&observation, || {
                std::future::Future::poll(route.as_mut(), cx)
            })
        })
        .await
    });
    // A request handed back before dispatch began has no task.
    let dispatched = observation.lock().unwrap().receipt.is_some();
    assert!(
        !dispatched || eventually(|| observation.lock().unwrap().finished),
        "the first-contact task never ended"
    );
    let body = match &out.body {
        Body::Empty => String::new(),
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        Body::Chunked(chunks) => String::from_utf8(chunks.concat()).unwrap(),
    };
    (out, body, observation)
}

/// A participant-number lock and conversation row lock held, by a session of
/// the test's own with no timeout of any kind, the way a first vote's
/// transaction holds them (migration 000044): until it commits.
struct HeldLocks {
    holder: postgres::Client,
}

impl HeldLocks {
    fn take(stage: &Stage) -> Self {
        let mut holder = stage.db.connect();
        holder
            .batch_execute(
                "SET idle_in_transaction_session_timeout = 0;
                 SET lock_timeout = 0;
                 SET statement_timeout = 0;
                 BEGIN;
                 SELECT pg_advisory_xact_lock(873791983, 1);
                 UPDATE conversations SET participant_count = participant_count WHERE zid = 1;",
            )
            .unwrap();
        Self { holder }
    }

    /// Whether both locks are still this holder's, asked from another session
    /// that waits for neither.
    fn held(&self, stage: &Stage) -> bool {
        let mut other = stage.db.connect();
        let advisory_free = other
            .query_one("select pg_try_advisory_xact_lock(873791983, 1)", &[])
            .unwrap()
            .get::<_, bool>(0);
        let row_free = other
            .query(
                "select 1 from conversations where zid = 1 for update nowait",
                &[],
            )
            .is_ok();
        !advisory_free && !row_free
    }

    fn commit(mut self) {
        self.holder.batch_execute("COMMIT").unwrap();
    }
}

/// A second first voter waits on the participant-number lock for at most its
/// 100 ms and is handed back with nothing written, and a member's vote in
/// the same conversation is answered meanwhile: both while the lock and the
/// conversation's row lock are held, throughout, by a holder that cannot time
/// out, which commits afterwards.
#[test]
fn a_second_first_voter_waits_on_the_participant_number_lock_at_most_its_bound() {
    let stage = stage("first_contact_lock");
    // The participant-number lock as the migrations hold it: until COMMIT.
    stage
        .db
        .connect()
        .batch_execute(include_str!(
            "../../../server/postgres/migrations/000044_pid_auto_transaction_lock.sql"
        ))
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    // The test's own work, done before the clock starts: signing loads the
    // private key and checks its primes, which can take longer than the vote.
    let member = member_token(&stage, 2, 0);
    let member_vote = |tid: u64| {
        let body =
            json!({"conversation_id": "2plain", "tid": tid, "vote": crate::votes::WIRE_AGREE});
        let started = std::time::Instant::now();
        let (status, reply) = vote(&rt, &app, body, Some(&member));
        (status, reply, started.elapsed())
    };
    // The member's pools are opened before the measurement.
    let (status, reply, _) = member_vote(12);
    assert_eq!(status, 200, "{reply}");
    let before = person_and_vote(&stage);
    let locks = HeldLocks::take(&stage);
    assert!(locks.held(&stage), "the holder holds both locks");

    let started = std::time::Instant::now();
    let (out, reply, _) = first_vote_with(&rt, &app, ballot("2plain"), None);
    let waited = started.elapsed();
    assert_eq!(answer_of(&out, &reply), Answer::HandedBack, "{reply}");
    assert!(
        waited >= Duration::from_millis(100) && waited < Duration::from_millis(900),
        "the second first voter waited {waited:?}"
    );
    assert_eq!(
        person_and_vote(&stage),
        before,
        "nothing of the second voter"
    );

    // A member's vote is answered while both locks are held. A wait on
    // either would end in its own 100 ms lock timeout and a failed vote.
    let (status, reply, took) = member_vote(11);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(stored_votes(&stage, 0, 11), vec![agree()]);
    eprintln!(
        "participant-number lock: second first voter waited {waited:?}; member vote {took:?}"
    );
    assert!(
        took < Duration::from_millis(100),
        "a member's vote was delayed: {took:?}"
    );
    assert!(
        locks.held(&stage),
        "the holder still holds both locks after the member's vote"
    );
    locks.commit();

    // Released, the lock is free: a first voter is served, person and vote.
    let (out, reply, _) = first_vote_with(&rt, &app, ballot("2plain"), None);
    assert_eq!(answer_of(&out, &reply), Answer::Served, "{reply}");
    let members = [0, 0, 0, 1, 1];
    let expected: Vec<i64> = after(before, true)
        .iter()
        .zip(members)
        .map(|(n, m)| n + m)
        .collect();
    assert_eq!(person_and_vote(&stage).to_vec(), expected);
}

/// The fate of a first vote whose request stops waiting is claimed once:
/// whichever of the request (abandoning it) and the worker (committing it)
/// claims first wins, and the other's claim fails.
#[test]
fn the_fate_of_a_first_vote_is_claimed_by_exactly_one_side() {
    // (case, request first) -> (request's claim, worker's claim)
    for (case, request_first, request_wins, worker_wins) in [
        ("the request first", true, true, false),
        ("the worker first", false, false, true),
    ] {
        let fate = FirstVoteOutcome::new(0, None);
        let (request, worker) = if request_first {
            let request = abandoned(&fate);
            (request, fate.commit())
        } else {
            let worker = fate.commit();
            (abandoned(&fate), worker)
        };
        assert_eq!((request, worker), (request_wins, worker_wins), "{case}");
        assert_eq!(fate.committing(), worker_wins, "{case}");
        // A claim already decided stays decided.
        assert_eq!(abandoned(&fate), request_wins, "{case}: abandoned again");
        assert!(!fate.commit(), "{case}: committed again");
    }
    // Simultaneous: the two claims race from two threads, many times; each
    // time exactly one of them wins.
    let mut won = [0_u32; 2];
    for _ in 0..2000 {
        let fate = FirstVoteOutcome::new(0, None);
        let start = Arc::new(std::sync::Barrier::new(2));
        let (f, s) = (fate.clone(), start.clone());
        let worker = std::thread::spawn(move || {
            s.wait();
            f.commit()
        });
        start.wait();
        let request = abandoned(&fate);
        let worker = worker.join().unwrap();
        assert!(request != worker, "exactly one side wins");
        assert_eq!(fate.committing(), worker);
        won[usize::from(worker)] += 1;
    }
    eprintln!(
        "simultaneous claims: request won {}, worker won {}",
        won[0], won[1]
    );
    // The outcome is counted by one caller.
    let fate = FirstVoteOutcome::new(0, None);
    assert!(fate.commit());
    Settler::new(&fate).settle(Settled::Unresolved {
        transaction: None,
        status: "in_progress",
    });
    assert!(fate.take().is_some_and(|(_, counts)| counts));
    assert!(fate.take().is_some_and(|(_, counts)| !counts));
}

/// The request's claim: abandoned by it, now or before, so that no work of
/// the vote can commit any more.
fn abandoned(fate: &FirstVoteOutcome) -> bool {
    fate.abandon() != Abandon::Claimed
}

/// A first vote whose blocking work waits at `fault`, through the whole
/// route, and the route's task.
fn paused_first_vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    fault: Fault,
) -> (DispatchObservation, tokio::task::JoinHandle<Outgoing>) {
    let observation = DispatchObservation::default();
    observation.lock().unwrap().fault = Some(fault);
    let watched = observation.clone();
    let held = app.clone();
    let task = rt.spawn(async move {
        let mut route = Box::pin(crate::route::handle(held, first_request()));
        std::future::poll_fn(|cx| {
            observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
        })
        .await
    });
    assert!(
        eventually(|| observation.lock().unwrap().worker_paused),
        "the worker reached its pause"
    );
    (observation, task)
}

/// A first vote whose worker is held before its transaction begins, past the
/// request's whole wait: the request abandons it and hands it back with
/// nothing written; the client's retry is served; and the held worker, let
/// go, rolls back at its claim. One person and one vote in the end.
#[test]
fn a_first_vote_handed_back_before_its_transaction_begins_never_commits_afterwards() {
    let stage = stage("first_contact_late_begin");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = person_and_vote(&stage);
    let handed_back = Counted::FirstContactHandedBack.read();
    let (observation, task) = paused_first_vote(&rt, &app, Fault::PauseBeforeCommit);
    let out = rt.block_on(task).unwrap();
    assert_eq!(out.status, 502);
    assert!(marked_for_node(&out));
    assert_eq!(person_and_vote(&stage), before, "nothing written");
    assert!(
        Counted::FirstContactHandedBack.read() > handed_back,
        "counted as abandoned"
    );
    // The client's retry, as nginx would give it to Node, served here.
    let (retry, reply, _) = first_vote_with(&rt, &app, ballot("2plain"), None);
    assert_eq!(answer_of(&retry, &reply), Answer::Served, "{reply}");
    assert_eq!(person_and_vote(&stage), after(before, true));
    // The held worker goes on: it reaches its claim and rolls back.
    observation.lock().unwrap().worker_released = true;
    assert!(eventually(|| observation.lock().unwrap().finished));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        person_and_vote(&stage),
        after(before, true),
        "exactly one person and one vote"
    );
}

/// A first vote whose COMMIT's acknowledgement is lost, and whose task ends
/// during its second look: the request asks the database itself. Committed,
/// it answers the degraded 200 with the person's token, counted confirmed;
/// never a hand-back. When the request's own look cannot tell either, it is
/// Node's error for a failed write, counted and logged unresolved; never a
/// hand-back.
#[test]
fn a_first_vote_whose_task_ends_during_its_second_look_is_answered_by_the_request() {
    let stage = stage("first_contact_dropped_look");
    let rt = runtime();
    let app = app(&stage, &rt, true);

    // Let go as soon as the task is dropped: the request's look finds it.
    let before = person_and_vote(&stage);
    let confirmed = Counted::Confirmed.read();
    let (observation, task) = paused_first_vote(&rt, &app, Fault::StatusReadStalls);
    assert_eq!(
        person_and_vote(&stage),
        after(before, true),
        "both committed"
    );
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    observation.lock().unwrap().worker_released = true;
    let out = rt.block_on(task).unwrap();
    let reply = match &out.body {
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        _ => String::new(),
    };
    assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
    let pid = i32::try_from(claims(&stage, reply_token(&reply)).2).unwrap();
    assert_eq!(stored_votes(&stage, pid, 7), vec![agree()]);
    assert!(Counted::Confirmed.read() > confirmed, "counted confirmed");
    assert_eq!(person_and_vote(&stage), after(before, true));

    // Still stalled when the request looks: its look's bound passes, and the
    // vote is Node's error, counted unresolved. Both exist.
    let before = person_and_vote(&stage);
    let unresolved = Counted::Unresolved.read();
    let (observation, task) = paused_first_vote(&rt, &app, Fault::StatusReadStalls);
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    let out = rt.block_on(task).unwrap();
    observation.lock().unwrap().worker_released = true;
    assert_eq!(out.status, 500);
    assert!(!marked_for_node(&out));
    assert!(
        Counted::Unresolved.read() > unresolved,
        "counted unresolved"
    );
    assert_eq!(person_and_vote(&stage), after(before, true));
}

/// A lost acknowledgement whose transaction still reads "in progress" at the
/// second look's first reads: the look keeps asking, past the three reads
/// and the 250 ms it once stopped at, inside the reply window, and answers
/// what the database then says. Committed: the degraded 200 with the
/// person's token, counted confirmed. Never a hand-back.
#[test]
fn a_second_look_keeps_asking_while_the_transaction_is_in_progress() {
    let stage = stage("first_contact_keeps_asking");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = person_and_vote(&stage);
    let confirmed = Counted::Confirmed.read();
    let observation = DispatchObservation::default();
    {
        let mut state = observation.lock().unwrap();
        state.fault = Some(Fault::StatusInProgressThenReal);
        state.look_window = Some(Duration::from_secs(3));
    }
    let started = std::time::Instant::now();
    let out = rt.block_on(async {
        let mut route = Box::pin(crate::route::handle(app.clone(), first_request()));
        std::future::poll_fn(|cx| {
            observing_dispatch(&observation, || {
                std::future::Future::poll(route.as_mut(), cx)
            })
        })
        .await
    });
    let took = started.elapsed();
    let reply = reply_of(&out);
    assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
    assert!(!marked_for_node(&out));
    let reads = observation.lock().unwrap().status_reads;
    assert!(reads > 5, "the look asked {reads} times");
    assert!(
        took > Duration::from_millis(250),
        "the look kept asking past its old bound: {took:?}"
    );
    assert!(Counted::Confirmed.read() > confirmed, "counted confirmed");
    assert_eq!(person_and_vote(&stage), after(before, true));
}

/// A first vote whose COMMIT's acknowledgement is lost and whose second
/// look's read stalls inside a connection of the look pool, as on a database
/// that has stopped answering, asking for `window`; and the route's task.
fn stalled_look_first_vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    window: Duration,
) -> (DispatchObservation, tokio::task::JoinHandle<Outgoing>) {
    let observation = DispatchObservation::default();
    {
        let mut state = observation.lock().unwrap();
        state.fault = Some(Fault::StatusReadStalls);
        state.look_window = Some(window);
    }
    let watched = observation.clone();
    let held = app.clone();
    let task = rt.spawn(async move {
        let mut route = Box::pin(crate::route::handle(held, first_request()));
        std::future::poll_fn(|cx| {
            observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
        })
        .await
    });
    assert!(
        eventually(|| observation.lock().unwrap().worker_paused),
        "the second look reached its stalled read"
    );
    (observation, task)
}

/// Two lost acknowledgements at once, each second look stalled inside a read
/// that holds a connection of the look pool (both of its connections): first
/// votes are still admitted and served by Rust, never handed to Node, because
/// the look reads on a pool of its own and no admission waits in its queue.
/// (When the look read on the identity read pool, both of its connections
/// were the looks', and every first vote shed to Node before dispatch.) Let
/// go, each look finds its COMMIT and answers with the person's token.
#[test]
fn two_lost_acknowledgements_at_once_leave_first_votes_admitted() {
    let stage = stage("first_contact_two_looks");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let looks: Vec<_> = (0..commit_look_limits().size)
        .map(|_| stalled_look_first_vote(&rt, &app, Duration::from_secs(5)))
        .collect();
    for _ in 0..3 {
        let before = person_and_vote(&stage);
        let (out, reply, _) = first_vote_with(&rt, &app, ballot("2plain"), None);
        assert_eq!(answer_of(&out, &reply), Answer::Served, "{reply}");
        assert!(!marked_for_node(&out), "admitted while two looks ask");
        assert_eq!(person_and_vote(&stage), after(before, true));
    }
    for (observation, _) in &looks {
        observation.lock().unwrap().worker_released = true;
    }
    for (_, task) in looks {
        let out = rt.block_on(task).unwrap();
        let reply = reply_of(&out);
        assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
        assert!(!marked_for_node(&out));
        let pid = i32::try_from(claims(&stage, reply_token(&reply)).2).unwrap();
        assert_eq!(stored_votes(&stage, pid, 7), vec![agree()]);
    }
}

/// Whether this caller's first vote has reached `place`.
fn reached(observation: &DispatchObservation, place: Hold) -> bool {
    observation.lock().unwrap().reached.contains(&place)
}

fn reply_of(out: &Outgoing) -> String {
    match &out.body {
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        _ => String::new(),
    }
}

/// A first vote whose worker claims its COMMIT late, and is then held after
/// that claim (before the transaction's id is read and COMMIT is sent) until
/// the request's whole wait has run out: the request never hands it back,
/// and gives no answer while the COMMIT is unsent. Let go, inside the
/// transaction's one-second idle bound, it commits, and the request answers
/// with the person's token. One person and one vote, and no outcome counted
/// as unknown.
#[test]
fn a_first_vote_held_after_its_claim_past_the_wait_is_answered_by_its_commit() {
    let stage = stage("first_contact_held_after_claim");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = person_and_vote(&stage);
    let unknown = FIRST_CONTACT_UNKNOWN.load(Ordering::Relaxed);
    let started = std::time::Instant::now();
    let (observation, task) = paused_first_vote(&rt, &app, Fault::PauseBeforeCommit);
    observation.lock().unwrap().hold.push(Hold::AfterClaim);
    // Most of the request's wait passes before the transaction begins.
    std::thread::sleep(
        (crate::post_votes::FIRST_CONTACT_WAIT - Duration::from_millis(500))
            .saturating_sub(started.elapsed()),
    );
    observation.lock().unwrap().worker_released = true;
    assert!(
        eventually(|| reached(&observation, Hold::AfterClaim)),
        "the worker claimed its COMMIT"
    );
    assert!(
        eventually(|| reached(&observation, Hold::AfterRequestWait)),
        "the request's wait ran out"
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !task.is_finished(),
        "no answer while the claimed COMMIT is unsent"
    );
    assert_eq!(person_and_vote(&stage), before, "nothing committed yet");
    observation.lock().unwrap().let_go.push(Hold::AfterClaim);
    let out = rt.block_on(task).unwrap();
    let reply = reply_of(&out);
    assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
    assert!(!marked_for_node(&out));
    let pid = i32::try_from(claims(&stage, reply_token(&reply)).2).unwrap();
    assert_eq!(stored_votes(&stage, pid, 7), vec![agree()]);
    assert!(eventually(|| observation.lock().unwrap().finished));
    assert_eq!(
        person_and_vote(&stage),
        after(before, true),
        "one person and one vote"
    );
    assert_eq!(FIRST_CONTACT_UNKNOWN.load(Ordering::Relaxed), unknown);
    assert!(
        observation.lock().unwrap().counted.is_empty(),
        "a commit is counted as the answer the route gives, not as an outcome"
    );
}

/// A first vote whose COMMIT's acknowledgement is lost, whose request is
/// cancelled and whose task is dropped while the second look's read is
/// stalled: the look, in a task of its own, reaches its bound and writes the
/// outcome unresolved, and with nobody left to answer it counts and logs it
/// itself, once. Both exist.
#[test]
fn a_lost_acknowledgement_with_its_request_and_task_gone_is_counted_once_by_the_second_look() {
    let stage = stage("first_contact_owners_gone");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = person_and_vote(&stage);
    let unresolved = Counted::Unresolved.read();
    let (observation, task) = paused_first_vote(&rt, &app, Fault::StatusReadStalls);
    assert_eq!(
        person_and_vote(&stage),
        after(before, true),
        "both committed"
    );
    task.abort();
    assert!(matches!(rt.block_on(task), Err(error) if error.is_cancelled()));
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    assert!(eventually(|| observation.lock().unwrap().finished));
    assert!(
        eventually(|| !observation.lock().unwrap().counted.is_empty()),
        "the second look counted its outcome"
    );
    observation.lock().unwrap().worker_released = true;
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(observation.lock().unwrap().counted, vec!["unresolved"]);
    assert!(
        Counted::Unresolved.read() > unresolved,
        "counted unresolved"
    );
    assert_eq!(person_and_vote(&stage), after(before, true));
}

/// A first vote whose COMMIT's acknowledgement is lost, and whose second
/// look finds it committed only after the request's wait has run out: that
/// confirmation is the request's answer (the degraded 200 with the person's
/// token), counted confirmed once and as nothing else.
#[test]
fn a_confirmation_after_the_request_began_waiting_is_its_answer_counted_once() {
    let stage = stage("first_contact_late_confirmation");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = person_and_vote(&stage);
    let confirmed = Counted::Confirmed.read();
    let observation = DispatchObservation::default();
    {
        let mut state = observation.lock().unwrap();
        state.fault = Some(Fault::AckLostAfterCommit);
        state.hold = vec![Hold::BeforeLookSettles, Hold::AfterRequestWait];
    }
    let watched = observation.clone();
    let held = app.clone();
    let task = rt.spawn(async move {
        let mut route = Box::pin(crate::route::handle(held, first_request()));
        std::future::poll_fn(|cx| {
            observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
        })
        .await
    });
    assert!(eventually(|| reached(
        &observation,
        Hold::BeforeLookSettles
    )));
    assert!(eventually(|| reached(&observation, Hold::AfterRequestWait)));
    // The look writes its confirmation while the request is past its wait.
    observation
        .lock()
        .unwrap()
        .let_go
        .push(Hold::BeforeLookSettles);
    assert!(eventually(|| observation.lock().unwrap().finished));
    assert!(
        observation.lock().unwrap().counted.is_empty(),
        "counted by the request that answers with it"
    );
    observation
        .lock()
        .unwrap()
        .let_go
        .push(Hold::AfterRequestWait);
    let out = rt.block_on(task).unwrap();
    let reply = reply_of(&out);
    assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
    assert!(!marked_for_node(&out));
    let pid = i32::try_from(claims(&stage, reply_token(&reply)).2).unwrap();
    assert_eq!(stored_votes(&stage, pid, 7), vec![agree()]);
    assert_eq!(observation.lock().unwrap().counted, vec!["confirmed"]);
    assert!(Counted::Confirmed.read() > confirmed, "counted confirmed");
    assert_eq!(person_and_vote(&stage), after(before, true));
}

/// Every new session of the stage's database logs every statement with its
/// parameters.
fn log_every_statement(stage: &Stage) {
    stage
        .db
        .connect()
        .batch_execute(
            "DO $$ BEGIN EXECUTE format('ALTER DATABASE %I SET log_statement = ''all''',
             current_database()); END $$",
        )
        .unwrap();
}

/// The server's log, once a made-up control value bound on a connection that
/// logs every statement is in it: None when the server writes no log this
/// session can read.
fn logged(stage: &Stage) -> Option<String> {
    let read = || {
        stage
            .db
            .connect()
            .query_one("select pg_read_file(pg_current_logfile())", &[])
            .ok()?
            .try_get::<_, Option<String>>(0)
            .ok()?
    };
    let control = format!("made-up-control-{}", std::process::id());
    let mut c = stage.db.connect();
    c.batch_execute("SET log_statement = 'all'").unwrap();
    c.query_one("select $1::text", &[&control]).unwrap();
    for _ in 0..30 {
        match read() {
            None => return None,
            Some(log) if log.contains(&control) => return Some(log),
            Some(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    None
}

/// Asserts the log, where the server writes one, holds neither value.
fn assert_not_logged(stage: &Stage, values: &[&str]) {
    match logged(stage) {
        Some(log) => {
            for value in values {
                assert!(!log.contains(value), "a value reached the server's log");
            }
        }
        None => eprintln!("no readable server log with the control value: the log is not checked"),
    }
}

/// Where the server logs every statement with its parameters, a first
/// contact's referrer and origin are not sent: the vote and its reply are as
/// before, the extended row keeps neither, the write is counted as dropped,
/// and the server's log holds neither value.
#[test]
fn a_referrer_and_origin_are_not_sent_where_the_server_logs_parameters() {
    let stage = stage_with_origin("first_contact_extended_logged");
    log_every_statement(&stage);
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let before = rows(&stage);
    let referrer = format!(
        "https://example.org/made-up-referrer-{}",
        std::process::id()
    );
    let origin = "https://example.org/made-up-origin";
    let (status, body) = vote_with(
        &rt,
        &app,
        ballot("2plain"),
        None,
        &[("referer", &referrer), ("origin", origin)],
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.ends_with(AUTH_TAIL), "{body}");
    assert_eq!(
        rows(&stage),
        before.iter().map(|n| n + 1).collect::<Vec<_>>()
    );
    lane_idle(&rt, &app);
    assert_eq!(extended(&stage), (None, None), "nothing was written");
    assert_eq!(extended_dropped(&app), 1, "the write is counted");
    let Js::Obj(health) = health(&app) else {
        unreachable!()
    };
    assert_eq!(
        health.get("firstContactExtendedInfoDropped"),
        Some(&Js::Num(1.0))
    );
    assert_not_logged(&stage, &[&referrer, origin]);
}

/// The settings are read on the connection that sends, for each write: with
/// the server's defaults the referrer and origin are written; once every
/// statement is logged (set after the lane's pool was built and used), the
/// next first contact's are not sent, and the drop is counted.
#[test]
fn a_logging_setting_changed_after_startup_stops_the_referrer_being_sent() {
    let stage = stage_with_origin("first_contact_extended_changed");
    let rt = runtime();
    // Every lane write opens its own connection, so a setting changed after
    // the pool was built reaches it.
    let app = app_with_lane_lifetime(&stage, &rt, true, Duration::from_millis(1));
    let (status, body) = vote_with(
        &rt,
        &app,
        ballot("2plain"),
        None,
        &[
            ("referer", "https://example.org/made-up-safe?drop-me"),
            ("origin", "https://example.org"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    lane_idle(&rt, &app);
    assert_eq!(
        extended(&stage),
        (
            Some("https://example.org/made-up-safe".into()),
            Some("https://example.org".into())
        ),
        "safe: written"
    );
    assert_eq!(extended_dropped(&app), 0);
    log_every_statement(&stage);
    let referrer = format!("https://example.org/made-up-later-{}", std::process::id());
    let (status, body) = vote_with(
        &rt,
        &app,
        ballot("2plain"),
        None,
        &[
            ("referer", &referrer),
            ("origin", "https://example.org/made-up-later-origin"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.ends_with(AUTH_TAIL), "{body}");
    lane_idle(&rt, &app);
    assert_eq!(extended(&stage), (None, None), "unsafe: not sent");
    assert_eq!(extended_dropped(&app), 1, "unsafe: counted");
    assert_not_logged(&stage, &[&referrer, "made-up-later-origin"]);
}

/// A first vote through a conversation's second code gets the token Node
/// signs: Node's `getZinvite` names the first row of its own query, not the
/// code the request used. The token then serves a later vote under that code
/// as a member's, as Node does. Under the second code Node sees another code
/// string, resolves both to this conversation and serves the token's
/// participant; here that request is handed back to Node, with nothing
/// written.
#[test]
fn a_first_vote_through_a_second_code_gets_the_code_node_signs() {
    let stage = stage_with_another("first_contact_code");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let node: String = stage
        .db
        .connect()
        .query("select * from zinvites where zid = ($1);", &[&1i32])
        .unwrap()[0]
        .get("zinvite");
    assert_eq!(node, "2plain", "Node's query selects the first code");
    let (status, body) = vote(&rt, &app, ballot("2alias"), None);
    assert_eq!(status, 200, "{body}");
    let token = reply_token(&body).to_owned();
    // `claims` requires a token for `2plain`.
    let (kind, uid, pid, _) = claims(&stage, &token);
    assert_eq!(
        (kind, uid, pid),
        (participant::Kind::Anonymous, newest_user(&stage), 2)
    );
    let later = |cid: &str| {
        let mut body = ballot(cid);
        body["tid"] = json!(8);
        body
    };
    let before = rows(&stage);
    let (status, body) = vote(&rt, &app, later("2plain"), Some(&token));
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        rows(&stage),
        vec![before[0], before[1], before[2], before[3] + 1],
        "a member's vote: nobody new"
    );
    let before = rows(&stage);
    assert_eq!(
        vote(&rt, &app, later("2alias"), Some(&token)).0,
        502,
        "the second code: handed back"
    );
    assert_eq!(rows(&stage), before, "a hand-back writes nothing");
}

/// The writer's pools' evidence: the members' admission (reads) pool, the
/// append pool, the first contact's pool, the identity read pool and the
/// second look's pool.
fn second_look_pools(app: &Arc<App>) -> [[usize; 6]; 5] {
    let writer = app.post_votes.as_ref().unwrap();
    [
        writer.reads.evidence.snapshot(),
        writer.pool.evidence.snapshot(),
        writer
            .first_contact
            .as_ref()
            .unwrap()
            .pool
            .evidence
            .snapshot(),
        writer.identity_reads.as_ref().unwrap().evidence.snapshot(),
        writer
            .first_contact
            .as_ref()
            .unwrap()
            .looks
            .evidence
            .snapshot(),
    ]
}

/// A COMMIT whose acknowledgement is lost, with its transaction id, is looked
/// at again on the second look's own pool. Landed: the degraded 200, with a
/// token that verifies for the one person and vote the transaction wrote,
/// counted as confirmed and never handed back; the look takes one connection
/// of its own pool and none of the members' admission pool, the append pool,
/// the first contact's pool or the identity read pool (admission's only). Not landed (refused at COMMIT, or the session ended
/// during it): nothing written and no token; handed back, marked, for Node
/// to store once while Node exists, and counted as aborted.
#[test]
fn a_lost_commit_acknowledgement_is_answered_by_what_the_database_says_it_did() {
    let stage = stage("first_contact_second_look");
    stage
        .db
        .connect()
        .batch_execute(
            "CREATE FUNCTION refuse_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'fixture'; END $$;
             CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON votes
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.tid = 9) EXECUTE FUNCTION refuse_vote();
             CREATE FUNCTION end_session() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); RETURN NULL; END $$;
             CREATE CONSTRAINT TRIGGER end_at_commit AFTER INSERT ON votes
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.tid = 10) EXECUTE FUNCTION end_session();",
        )
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let on = |tid: u64| json!({"conversation_id": "2plain", "tid": tid, "vote": crate::votes::WIRE_AGREE});

    // Landed, its acknowledgement lost.
    let before = person_and_vote(&stage);
    let confirmed = Counted::Confirmed.read();
    let pools = second_look_pools(&app);
    let (out, reply, _) = first_vote_with(&rt, &app, on(7), Some(Fault::AckLostAfterCommit));
    assert_eq!(answer_of(&out, &reply), Answer::Degraded, "{reply}");
    assert!(!marked_for_node(&out));
    assert_eq!(person_and_vote(&stage), after(before, true));
    assert!(
        Counted::Confirmed.read() > confirmed,
        "counted as confirmed"
    );
    let (kind, uid, pid, _) = claims(&stage, reply_token(&reply));
    assert_eq!(kind, participant::Kind::Anonymous);
    assert_eq!(uid, newest_user(&stage), "the token names the new user");
    let pid = i32::try_from(pid).unwrap();
    assert_eq!(stored_votes(&stage, pid, 7), vec![agree()]);
    let value: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(value["currentPid"], json!(pid));
    assert_eq!(value["vote"]["tid"], json!(7));
    let after_pools = second_look_pools(&app);
    let acquired = |i: usize| after_pools[i][0] - pools[i][0];
    assert_eq!(
        [
            acquired(0),
            acquired(1),
            acquired(2),
            acquired(3),
            acquired(4)
        ],
        [0, 0, 1, 1, 1],
        "members' reads, append, first contact, identity reads (admission), the second look's pool"
    );

    // A COMMIT refusal, but every status read fails: the writer
    // cannot confirm the rollback and must not permit replay. The person
    // sees an error even though neither their identity nor vote was stored.
    let before = person_and_vote(&stage);
    let unresolved = Counted::Unresolved.read();
    let (out, reply, _) = first_vote_with(&rt, &app, on(9), Some(Fault::StatusReadFails));
    assert_eq!(person_and_vote(&stage), before);
    assert_eq!(answer_of(&out, &reply), Answer::Failed, "{reply}");
    assert_eq!(out.status, 500);
    assert!(!marked_for_node(&out));
    assert!(!reply.contains("token"));
    assert!(Counted::Unresolved.read() > unresolved);

    // Not landed: refused at COMMIT, and the session ended during COMMIT.
    // Nothing was stored: handed back, marked, for Node to store once.
    for (state, tid) in [
        ("refused at COMMIT", 9),
        ("the session ended during COMMIT", 10),
    ] {
        let before = person_and_vote(&stage);
        let aborted = Counted::Aborted.read();
        let (out, reply, _) = first_vote_with(&rt, &app, on(tid), None);
        assert_eq!(answer_of(&out, &reply), Answer::HandedBack, "{state}");
        assert!(marked_for_node(&out), "{state}: marked for Node");
        assert!(!reply.contains("token"), "{state}: no token");
        assert_eq!(person_and_vote(&stage), after(before, false), "{state}");
        assert!(
            Counted::Aborted.read() > aborted,
            "{state}: counted as aborted"
        );
    }
}

/// A second look that cannot tell in its window (every read fails, or the
/// transaction is still in progress) answers Node's error for a failed write,
/// unmarked, and counts it as unresolved. The write had begun, so it is never
/// handed to Node, which could create the person a second time.
#[test]
fn a_second_look_that_cannot_tell_answers_nodes_error_and_counts_unresolved() {
    let stage = stage("first_contact_unresolved");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    for fault in [Fault::StatusReadFails, Fault::StatusInProgress] {
        let before = person_and_vote(&stage);
        let unresolved = Counted::Unresolved.read();
        let (out, reply, _) = first_vote_with(&rt, &app, ballot("2plain"), Some(fault));
        assert_eq!(answer_of(&out, &reply), Answer::Failed, "{fault:?}");
        assert!(!reply.contains("token"), "{fault:?}: no token");
        // The COMMIT landed; nothing is handed to Node, so nobody is
        // created twice. The count and the line say it happened.
        assert_eq!(person_and_vote(&stage), after(before, true), "{fault:?}");
        assert!(Counted::Unresolved.read() > unresolved, "{fault:?}");
    }
}

/// A second look on a database that has stopped answering is cut at its
/// bound: the first vote is answered Node's error, counted unresolved, well before the
/// look's work ends; and a member's vote during the stall, which reads on the
/// members' pools, is answered without waiting on it.
#[test]
fn a_stalled_second_look_keeps_its_bound_and_never_delays_a_members_vote() {
    let stage = stage("first_contact_stalled_look");
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let member = member_token(&stage, 2, 0);
    let before = person_and_vote(&stage);
    let unresolved = Counted::Unresolved.read();
    let observation = DispatchObservation::default();
    observation.lock().unwrap().fault = Some(Fault::StatusReadStalls);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            let started = std::time::Instant::now();
            let app = app.clone();
            let out = rt.block_on(async {
                let mut route = Box::pin(crate::route::handle(app, first_request()));
                std::future::poll_fn(|cx| {
                    observing_dispatch(&observation, || {
                        std::future::Future::poll(route.as_mut(), cx)
                    })
                })
                .await
            });
            (out, started.elapsed())
        });
        assert!(
            eventually(|| observation.lock().unwrap().worker_paused),
            "the second look reached its stall"
        );
        let started = std::time::Instant::now();
        let (status, reply) = vote(
            &rt,
            &app,
            json!({"conversation_id": "2plain", "tid": 3, "vote": crate::votes::WIRE_AGREE}),
            Some(&member),
        );
        let member_took = started.elapsed();
        assert_eq!(status, 200, "{reply}");
        let (out, first_took) = first.join().unwrap();
        assert!(
            !observation.lock().unwrap().worker_released,
            "both answered while the second look stalled"
        );
        assert!(!marked_for_node(&out) && out.status == 500);
        assert!(
            first_took < Duration::from_secs(1),
            "the first vote waited {first_took:?} on a stalled second look"
        );
        assert!(
            member_took < Duration::from_secs(1),
            "a member's vote waited {member_took:?} during a stalled second look"
        );
        observation.lock().unwrap().worker_released = true;
    });
    assert!(Counted::Unresolved.read() > unresolved);
    // The first vote's person and vote (its COMMIT landed), and the member's
    // vote.
    let [users, participants, extended, votes, latest] = before;
    assert_eq!(
        person_and_vote(&stage),
        [
            users + 1,
            participants + 1,
            extended + 1,
            votes + 2,
            latest + 2
        ]
    );
}

/// What a first vote's request was told, when a request was left to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    /// 502 with the pre-dispatch marker and no token: nginx gives the
    /// request to Node, which creates the person itself.
    Marked,
    /// 200, unmarked, with a token that verifies for the person whose vote
    /// was stored, and the follow-on complete.
    Served,
    /// 200, unmarked, with that token and the vote's receipt, its follow-on
    /// degraded.
    Degraded,
    /// The request is gone: nobody is told.
    Nothing,
    /// 500, unmarked, Node's `polis_err_vote`, no token: a claimed write
    /// whose COMMIT cannot be told, never handed to Node. (One the database
    /// reports aborted is `Marked`.)
    Failed,
    /// Anything else: always a failure of the row.
    Other(u16, bool),
}

/// One way a first vote ends, as the table drives it: the request's answer
/// (none when the request is gone) and the vote's observation, which holds
/// what its outcome was counted as.
struct Seen {
    answer: Option<Outgoing>,
    observation: DispatchObservation,
}

/// The writer, its runtime and its database, shared by the rows that do not
/// stop their runtime. Fields drop in order: the writer's pools, then the
/// runtime, then the database.
struct Table {
    app: Arc<App>,
    rt: tokio::runtime::Runtime,
    stage: Stage,
}

/// A row of the table: how the first vote is driven, and what it must give.
struct Case {
    name: &'static str,
    drive: fn(&Table) -> Seen,
    /// The person and the vote both exist (or neither does).
    both: bool,
    heard: Heard,
    /// What the vote's outcome is counted as, each time, exactly.
    counted: &'static [&'static str],
    /// An accepted marked hand-back with both written. None since a write
    /// that has begun is never handed to Node: every row is false, and a
    /// marked hand-back with both written fails any row.
    accepted: bool,
}

/// The first contact's four counters, in `/health` order of this table:
/// handed back, confirmed, unresolved, unknown.
const FIRST_CONTACT_COUNTERS: [&str; 5] = [
    "handed_back",
    "aborted",
    "confirmed",
    "unresolved",
    "unknown",
];
const UNRESOLVED_ONCE: &[&str] = &["unresolved"];

fn first_contact_counters() -> [u64; 5] {
    [
        &FIRST_CONTACT_HANDED_BACK,
        &FIRST_CONTACT_ABORTED,
        &FIRST_CONTACT_CONFIRMED,
        &FIRST_CONTACT_UNRESOLVED,
        &FIRST_CONTACT_UNKNOWN,
    ]
    .map(|counter| counter.load(Ordering::Relaxed))
}

fn text_of(out: &Outgoing) -> String {
    match &out.body {
        Body::Empty => String::new(),
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        Body::Chunked(chunks) => String::from_utf8(chunks.concat()).unwrap(),
    }
}

fn heard_of(out: &Outgoing, body: &str) -> Heard {
    let marked = marked_for_node(out);
    let token = body.contains(r#","auth":{"token":""#);
    match (out.status, marked, token) {
        (502, true, false) => Heard::Marked,
        (500, false, false) if body.contains(crate::post_votes::FAILED_WRITE) => Heard::Failed,
        (200, false, true) => {
            let value: Value = serde_json::from_str(body).unwrap();
            if value["followOn"]["nextComment"] == "degraded" {
                Heard::Degraded
            } else {
                Heard::Served
            }
        }
        (status, marked, _) => Heard::Other(status, marked),
    }
}

fn on_statement(tid: u64) -> Value {
    json!({"conversation_id": "2plain", "tid": tid, "vote": crate::votes::WIRE_AGREE})
}

/// An observation asking for `fault` and holding the vote at `hold`.
fn observed(fault: Option<Fault>, hold: &[Hold]) -> DispatchObservation {
    let observation = DispatchObservation::default();
    {
        let mut state = observation.lock().unwrap();
        state.fault = fault;
        state.hold = hold.to_vec();
    }
    observation
}

/// A first vote on `tid` through the whole route, in a task of its own.
fn spawned_first_vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    tid: u64,
    observation: &DispatchObservation,
) -> tokio::task::JoinHandle<Outgoing> {
    let mut request = req(&on_statement(tid).to_string());
    request.headers = first_request().headers;
    let watched = observation.clone();
    let app = app.clone();
    rt.spawn(async move {
        let mut route = Box::pin(crate::route::handle(app, request));
        std::future::poll_fn(|cx| {
            observing_dispatch(&watched, || std::future::Future::poll(route.as_mut(), cx))
        })
        .await
    })
}

/// A first vote with `fault`, answered.
fn answered(t: &Table, tid: u64, fault: Option<Fault>) -> Seen {
    let (out, _, observation) = first_vote_with(&t.rt, &t.app, on_statement(tid), fault);
    Seen {
        answer: Some(out),
        observation,
    }
}

/// One connection of `pool` held by the test until it sends on the sender.
fn parked(
    rt: &tokio::runtime::Runtime,
    pool: &Arc<db::Pool>,
) -> (
    std::sync::mpsc::Sender<()>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let (ready, is_parked) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let pool = pool.clone();
    let work = rt.spawn(async move {
        pool.with(move |_| {
            let _ = ready.send(());
            let _ = wait.recv_timeout(Duration::from_secs(10));
            Ok(())
        })
        .await
    });
    is_parked
        .recv_timeout(Duration::from_secs(5))
        .expect("a connection of the first contact's pool was held");
    (go, work)
}

// The rows' drivers, in the table's order.

/// Row 1: The worker paused before its transaction begins, past the request's
/// whole wait: the request abandons the vote first. Let go, the worker rolls
/// back at its claim.
fn abandoned_before_the_transaction(t: &Table) -> Seen {
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::PauseBeforeCommit);
    let out = t.rt.block_on(task).unwrap();
    observation.lock().unwrap().worker_released = true;
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 2: Both of the first contact's connections held: the worker never runs
/// (its pool's acquire bound passes), and the request is told at once.
fn the_worker_never_runs(t: &Table) -> Seen {
    let lane = t
        .app
        .post_votes
        .as_ref()
        .unwrap()
        .first_contact
        .as_ref()
        .unwrap()
        .pool
        .clone();
    let held: Vec<_> = (0..first_contact_limits().size)
        .map(|_| parked(&t.rt, &lane))
        .collect();
    let started = std::time::Instant::now();
    let seen = answered(t, 7, None);
    let took = started.elapsed();
    for (go, work) in held {
        go.send(()).unwrap();
        t.rt.block_on(work).unwrap().unwrap();
    }
    assert!(
        took < Duration::from_secs(1),
        "a worker that never runs is answered at once, not after {took:?}"
    );
    seen
}

/// Row 3: The worker claims its COMMIT, and its session is ended before it reads
/// the transaction's id: the read fails, nothing is committed.
fn the_transaction_id_read_fails_after_the_claim(t: &Table) -> Seen {
    let observation = observed(None, &[Hold::AfterClaim]);
    let task = spawned_first_vote(&t.rt, &t.app, 7, &observation);
    assert!(
        eventually(|| reached(&observation, Hold::AfterClaim)),
        "the worker claimed its COMMIT"
    );
    let ended: Vec<bool> = t
        .stage
        .db
        .connect()
        .query(
            "select pg_terminate_backend(pid, 5000) from pg_stat_activity
             where datname = current_database() and pid <> pg_backend_pid()
             and state like 'idle in transaction%'",
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(ended, vec![true], "the claimed transaction's session ended");
    observation.lock().unwrap().let_go.push(Hold::AfterClaim);
    let out = t.rt.block_on(task).unwrap();
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 4: Nothing goes wrong.
fn no_fault(t: &Table) -> Seen {
    answered(t, 7, None)
}

/// Row 5: The worker claims its COMMIT late and is held after the claim until
/// the request's wait has run out: the request waits for the commit.
fn held_after_the_claim_past_the_wait(t: &Table) -> Seen {
    let started = std::time::Instant::now();
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::PauseBeforeCommit);
    observation.lock().unwrap().hold.push(Hold::AfterClaim);
    std::thread::sleep(
        (crate::post_votes::FIRST_CONTACT_WAIT - Duration::from_millis(500))
            .saturating_sub(started.elapsed()),
    );
    observation.lock().unwrap().worker_released = true;
    assert!(
        eventually(|| reached(&observation, Hold::AfterClaim)),
        "the worker claimed its COMMIT"
    );
    assert!(
        eventually(|| reached(&observation, Hold::AfterRequestWait)),
        "the request's wait ran out"
    );
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !task.is_finished(),
        "no answer while the claimed COMMIT is unsent"
    );
    observation.lock().unwrap().let_go.push(Hold::AfterClaim);
    let out = t.rt.block_on(task).unwrap();
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 6: The COMMIT lands, its acknowledgement lost: the second look finds it
/// committed.
fn lost_acknowledgement_found_committed(t: &Table) -> Seen {
    answered(t, 7, Some(Fault::AckLostAfterCommit))
}

/// Row 7: The COMMIT refused at its end (a deferred trigger): the second look
/// finds it aborted.
fn commit_refused_found_aborted(t: &Table) -> Seen {
    answered(t, 9, None)
}

/// Row 7b: The session ended during COMMIT: the second look finds it aborted.
/// On a writer of its own: the ended session's connection can stay in the
/// first contact's pool, and the next first vote that takes it fails before
/// its transaction, which would make the rows after this one about that.
fn session_ended_during_commit_found_aborted(t: &Table) -> Seen {
    let own = app(&t.stage, &t.rt, true);
    let (out, _, observation) = first_vote_with(&t.rt, &own, on_statement(10), None);
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 8: The COMMIT lands, its acknowledgement lost, and the second look's read
/// fails.
fn lost_acknowledgement_read_fails(t: &Table) -> Seen {
    answered(t, 7, Some(Fault::StatusReadFails))
}

/// Row 8b: As 8, and every read finds the transaction still in progress.
fn lost_acknowledgement_still_in_progress(t: &Table) -> Seen {
    answered(t, 7, Some(Fault::StatusInProgress))
}

/// Row 8c: As 8, and the second look's read stalls past the look's bound.
fn lost_acknowledgement_look_past_its_bound(t: &Table) -> Seen {
    answered(t, 7, Some(Fault::StatusReadStalls))
}

/// Row 9: The task aborted while the second look's read is stalled; the read let
/// go at once, inside the look's bound: it finds the COMMIT committed.
fn task_aborted_look_finds_committed(t: &Table) -> Seen {
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::StatusReadStalls);
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    observation.lock().unwrap().worker_released = true;
    let out = t.rt.block_on(task).unwrap();
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 10: The task aborted, and the second look's read stalls past its bound.
fn task_aborted_look_past_its_bound(t: &Table) -> Seen {
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::StatusReadStalls);
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    let out = t.rt.block_on(task).unwrap();
    observation.lock().unwrap().worker_released = true;
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 11: The request cancelled and the task aborted while the second look's
/// read stalls past its bound: nobody is told, and the look counts.
fn request_and_task_gone_look_past_its_bound(t: &Table) -> Seen {
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::StatusReadStalls);
    task.abort();
    assert!(matches!(t.rt.block_on(task), Err(error) if error.is_cancelled()));
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    assert!(
        eventually(|| !observation.lock().unwrap().counted.is_empty()),
        "the second look counted its outcome"
    );
    observation.lock().unwrap().worker_released = true;
    Seen {
        answer: None,
        observation,
    }
}

/// Row 12: The request cancelled and the task aborted while the worker waits
/// inside its transaction; let go, it commits with nobody to tell.
fn request_and_task_gone_during_creation(t: &Table) -> Seen {
    let (observation, task) = paused_first_vote(&t.rt, &t.app, Fault::PauseInTransaction);
    task.abort();
    assert!(matches!(t.rt.block_on(task), Err(error) if error.is_cancelled()));
    observation.lock().unwrap().task.as_ref().unwrap().abort();
    assert!(eventually(|| observation.lock().unwrap().finished));
    observation.lock().unwrap().worker_released = true;
    Seen {
        answer: None,
        observation,
    }
}

/// Row 13: The COMMIT lands, its acknowledgement lost, and the second look's
/// confirmation is written only after the request's wait has run out.
fn confirmed_after_the_request_began_waiting(t: &Table) -> Seen {
    let observation = observed(
        Some(Fault::AckLostAfterCommit),
        &[Hold::BeforeLookSettles, Hold::AfterRequestWait],
    );
    let task = spawned_first_vote(&t.rt, &t.app, 7, &observation);
    assert!(eventually(|| reached(
        &observation,
        Hold::BeforeLookSettles
    )));
    assert!(eventually(|| reached(&observation, Hold::AfterRequestWait)));
    observation
        .lock()
        .unwrap()
        .let_go
        .push(Hold::BeforeLookSettles);
    assert!(eventually(|| observation.lock().unwrap().finished));
    assert!(
        observation.lock().unwrap().counted.is_empty(),
        "counted by the request that answers with it, not before"
    );
    observation
        .lock()
        .unwrap()
        .let_go
        .push(Hold::AfterRequestWait);
    let out = t.rt.block_on(task).unwrap();
    Seen {
        answer: Some(out),
        observation,
    }
}

/// Row 14: The runtime stopped while the second look's read stalls: the look,
/// the task and the request are dropped with it, and nobody is told.
fn runtime_stopped_during_the_look(t: &Table) -> Seen {
    let stopping = runtime();
    let app = app(&t.stage, &stopping, true);
    let (observation, task) = paused_first_vote(&stopping, &app, Fault::StatusReadStalls);
    stopping.shutdown_background();
    assert!(
        eventually(|| !observation.lock().unwrap().counted.is_empty()),
        "the stopped look's outcome was counted"
    );
    observation.lock().unwrap().worker_released = true;
    drop(task);
    Seen {
        answer: None,
        observation,
    }
}

/// Every way a first vote can end, from which side claims its fate first and
/// where its worker, its second look and its request are held or dropped.
/// For each: the person and the vote both exist or neither does (users,
/// participants, participants_extended, votes, votes_latest_unique); the
/// request's answer, if a request is left (its status, the pre-dispatch
/// marker, a token that verifies for the person whose vote was stored); and
/// exactly what the vote's outcome was counted as, across the first
/// contact's five counters (`counted`, recorded per vote; the process-wide
/// counters, which the module's other tests also raise, rise by at least as
/// much). And, for every row in one place: a marked hand-back never comes
/// with the person and the vote committed. A COMMIT whose acknowledgement
/// was lost and whose second look cannot tell returns an unmarked error,
/// counted unresolved exactly once.
#[test]
fn every_way_a_first_vote_ends_is_answered_once_and_counted_once() {
    let stage = stage("first_contact_table");
    // The vote on statement 9 is refused at COMMIT; on statement 10 the
    // session ends during COMMIT.
    stage
        .db
        .connect()
        .batch_execute(
            "CREATE FUNCTION refuse_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'fixture'; END $$;
             CREATE CONSTRAINT TRIGGER refuse_at_commit AFTER INSERT ON votes
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.tid = 9) EXECUTE FUNCTION refuse_vote();
             CREATE FUNCTION end_session() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); RETURN NULL; END $$;
             CREATE CONSTRAINT TRIGGER end_at_commit AFTER INSERT ON votes
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW
             WHEN (NEW.tid = 10) EXECUTE FUNCTION end_session();",
        )
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true);
    let t = Table { app, rt, stage };
    let neither = false;
    let both = true;
    let table = [
        Case {
            name: "1. the request claims first: the worker paused before its transaction, past the wait",
            drive: abandoned_before_the_transaction,
            both: neither,
            heard: Heard::Marked,
            counted: &["handed_back"],
            accepted: false,
        },
        Case {
            name: "2. the request claims first: the worker never runs (its pool's connections held)",
            drive: the_worker_never_runs,
            both: neither,
            heard: Heard::Marked,
            counted: &["handed_back"],
            accepted: false,
        },
        Case {
            name: "3. the worker claims: the transaction's id read fails after the claim",
            drive: the_transaction_id_read_fails_after_the_claim,
            both: neither,
            heard: Heard::Marked,
            counted: &["aborted"],
            accepted: false,
        },
        Case {
            name: "4. the worker claims: acknowledged",
            drive: no_fault,
            both,
            heard: Heard::Served,
            counted: &[],
            accepted: false,
        },
        Case {
            name: "5. the worker claims late and is held after the claim past the wait: acknowledged on release",
            drive: held_after_the_claim_past_the_wait,
            both,
            heard: Heard::Degraded,
            counted: &[],
            accepted: false,
        },
        Case {
            name: "6. the worker claims: acknowledgement lost, the look finds it committed",
            drive: lost_acknowledgement_found_committed,
            both,
            heard: Heard::Degraded,
            counted: &["confirmed"],
            accepted: false,
        },
        Case {
            name: "7. the worker claims: COMMIT refused, the look finds it aborted",
            drive: commit_refused_found_aborted,
            both: neither,
            heard: Heard::Marked,
            counted: &["aborted"],
            accepted: false,
        },
        Case {
            name: "7b. the worker claims: the session ended during COMMIT, the look finds it aborted",
            drive: session_ended_during_commit_found_aborted,
            both: neither,
            heard: Heard::Marked,
            counted: &["aborted"],
            accepted: false,
        },
        Case {
            name: "8. the worker claims: acknowledgement lost, the look's read fails",
            drive: lost_acknowledgement_read_fails,
            both,
            heard: Heard::Failed,
            counted: UNRESOLVED_ONCE,
            accepted: false,
        },
        Case {
            name: "8b. the worker claims: acknowledgement lost, the look finds it still in progress",
            drive: lost_acknowledgement_still_in_progress,
            both,
            heard: Heard::Failed,
            counted: UNRESOLVED_ONCE,
            accepted: false,
        },
        Case {
            name: "8c. the worker claims: acknowledgement lost, the look stalls past its bound",
            drive: lost_acknowledgement_look_past_its_bound,
            both,
            heard: Heard::Failed,
            counted: UNRESOLVED_ONCE,
            accepted: false,
        },
        Case {
            name: "9. the worker claims: the task aborted during the look, which finds it committed",
            drive: task_aborted_look_finds_committed,
            both,
            heard: Heard::Degraded,
            counted: &["confirmed"],
            accepted: false,
        },
        Case {
            name: "10. the worker claims: the task aborted, the look stalls past its bound",
            drive: task_aborted_look_past_its_bound,
            both,
            heard: Heard::Failed,
            counted: UNRESOLVED_ONCE,
            accepted: false,
        },
        Case {
            name: "11. the worker claims: the request and the task gone, the look stalls past its bound",
            drive: request_and_task_gone_look_past_its_bound,
            both,
            heard: Heard::Nothing,
            counted: UNRESOLVED_ONCE,
            accepted: false,
        },
        Case {
            name: "12. the worker claims: the request and the task gone during creation, acknowledged",
            drive: request_and_task_gone_during_creation,
            both,
            heard: Heard::Nothing,
            counted: &[],
            accepted: false,
        },
        Case {
            name: "13. the worker claims: acknowledgement lost, confirmed after the request began waiting",
            drive: confirmed_after_the_request_began_waiting,
            both,
            heard: Heard::Degraded,
            counted: &["confirmed"],
            accepted: false,
        },
        Case {
            name: "14. the worker claims: the runtime stopped during the look",
            drive: runtime_stopped_during_the_look,
            both,
            heard: Heard::Nothing,
            counted: &["unknown"],
            accepted: false,
        },
    ];
    let mut failures = vec![];
    for case in &table {
        let before = person_and_vote(&t.stage);
        let counters = first_contact_counters();
        let seen = (case.drive)(&t);
        // Nothing of the vote is left waiting: every place let go, the task
        // ended, and its blocking work and second look given time to finish.
        {
            let mut state = seen.observation.lock().unwrap();
            state.worker_released = true;
            state.let_go = vec![
                Hold::AfterClaim,
                Hold::BeforeLookSettles,
                Hold::AfterRequestWait,
            ];
        }
        assert!(
            eventually(|| seen.observation.lock().unwrap().finished),
            "{}: the first-contact task never ended",
            case.name
        );
        std::thread::sleep(Duration::from_millis(500));
        let now = person_and_vote(&t.stage);
        let committed = if now == after(before, true) {
            true
        } else {
            assert_eq!(
                now, before,
                "{}: the person and the vote together or neither \
                 (users, participants, participants_extended, votes, votes_latest_unique)",
                case.name
            );
            false
        };
        let counted = seen.observation.lock().unwrap().counted.clone();
        let (heard, body) = match &seen.answer {
            None => (Heard::Nothing, String::new()),
            Some(out) => {
                let body = text_of(out);
                (heard_of(out, &body), body)
            }
        };
        // The property the table exists for, for every row.
        if heard == Heard::Marked && committed {
            if !(case.accepted && counted == UNRESOLVED_ONCE) {
                failures.push(format!(
                    "{}: a marked hand-back with the person and the vote committed, \
                     outside the accepted case (counted {counted:?})",
                    case.name
                ));
            }
        } else if case.accepted {
            failures.push(format!(
                "{}: the accepted case was {heard:?}, committed {committed}",
                case.name
            ));
        }
        if committed != case.both {
            failures.push(format!(
                "{}: committed {committed}, expected {}",
                case.name, case.both
            ));
        }
        if heard != case.heard {
            failures.push(format!(
                "{}: heard {heard:?}, expected {:?}: {body}",
                case.name, case.heard
            ));
        }
        if counted != case.counted {
            failures.push(format!(
                "{}: counted {counted:?}, expected {:?}",
                case.name, case.counted
            ));
        }
        let raised = first_contact_counters();
        for (i, name) in FIRST_CONTACT_COUNTERS.iter().enumerate() {
            let expected = case.counted.iter().filter(|c| *c == name).count() as u64;
            if raised[i] < counters[i] + expected {
                failures.push(format!(
                    "{}: the process's {name} counter rose {} for {expected} counted",
                    case.name,
                    raised[i] - counters[i]
                ));
            }
        }
        if matches!(heard, Heard::Served | Heard::Degraded) {
            // The token names the person whose vote was stored.
            let pid = i32::try_from(claims(&t.stage, reply_token(&body)).2).unwrap();
            if stored_votes(&t.stage, pid, 7) != vec![agree()] {
                failures.push(format!(
                    "{}: the token's participant {pid} has no stored vote",
                    case.name
                ));
            }
        }
        eprintln!(
            "first vote table: {}: heard {heard:?}, committed {committed}, counted {counted:?}",
            case.name
        );
    }
    assert!(failures.is_empty(), "rows failed:\n{}", failures.join("\n"));
}

// The conversation list with the production revocation snapshot installed, as
// `revocation::configure` installs it at startup: the list limits Rust vote
// writes, and the shared route checks a session's revocation before writer
// admission. An unlisted vote that is not revoked is handed on to Node once,
// marked, before the writer verifies membership or takes a connection; a
// revoked one is refused with the 401 for any conversation and writes nothing.

/// The writer's every pool, as their acquisitions stand.
fn writer_pool_evidence(app: &Arc<App>) -> Vec<[usize; 6]> {
    let writer = app.post_votes.as_ref().unwrap();
    let lane = writer.first_contact.as_ref().unwrap();
    [
        &writer.pool,
        &writer.reads,
        &writer.background.pool,
        writer.identity_reads.as_ref().unwrap(),
        &lane.pool,
        &lane.looks,
    ]
    .iter()
    .map(|pool| pool.evidence.snapshot())
    .collect()
}

/// A vote for `2plain` through the whole route, and the one access line it
/// printed.
fn listed_route_vote(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    token: Option<&str>,
) -> (Outgoing, Value) {
    let request = unlisted_request(token);
    let (out, lines) = rt.block_on(crate::route::db_connect_tests::access_lines(
        crate::route::handle(app.clone(), request),
    ));
    assert_eq!(lines.len(), 1, "one request, one access line: {lines:?}");
    (out, serde_json::from_str(&lines[0]).unwrap())
}

fn unlisted_request(token: Option<&str>) -> Request {
    let mut request = req(&ballot("2plain").to_string());
    let bearer = token.map(|t| format!("Bearer {t}"));
    let mut headers = vec![
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(bearer) = &bearer {
        headers.push(("authorization", bearer));
    }
    request.headers = Headers::from_raw(headers);
    request
}

fn body_text(out: &Outgoing) -> String {
    match &out.body {
        Body::Empty => String::new(),
        Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
        Body::Chunked(chunks) => String::from_utf8(chunks.concat()).unwrap(),
    }
}

/// An app whose writer lists only `2other` (so `2plain`'s votes are
/// unlisted), with identity and first contact on, and the revocation snapshot
/// loaded from the database and installed as at startup. Participant 2 of
/// `2plain` (user 4) has a revoked session.
fn revocations_installed(
    label: &str,
    rt: &tokio::runtime::Runtime,
) -> (Stage, Arc<App>, Arc<crate::revocation::Refresh>) {
    let stage = stage(label);
    let mut c = stage.db.connect();
    c.batch_execute(include_str!(
        "../../../server/postgres/migrations/000013_create_treevite.sql"
    ))
    .unwrap();
    c.batch_execute(
        "INSERT INTO users(uid) VALUES (4);
         ALTER TABLE participants DISABLE TRIGGER USER;
         INSERT INTO participants(zid,pid,uid,nsli) VALUES (1,2,4,0);
         ALTER TABLE participants ENABLE TRIGGER USER;
         INSERT INTO treevite_login_codes(zid,pid,login_code_hash,login_code_fingerprint,revoked)
           VALUES (1,2,'fixture','fixture',true);",
    )
    .unwrap();
    let mut app = app_listing(
        &stage,
        rt,
        true,
        Duration::from_secs(300),
        crate::post_votes::Conversations::parse(Some("2other")).unwrap(),
    );
    let refresh = rt
        .block_on(crate::revocation::Refresh::load(db::Pool::new(
            Connector::Plain(Box::new(stage.db.config.clone())),
            crate::revocation::limits(),
        )))
        .unwrap();
    assert!(refresh.snapshot.contains("2plain", 2));
    assert!(!refresh.snapshot.contains("2plain", 0));
    let state = Arc::get_mut(&mut app).unwrap();
    state
        .post_votes
        .as_mut()
        .unwrap()
        .set_revocations(refresh.snapshot.clone());
    state.revocations = Some(refresh.clone());
    (stage, app, refresh)
}

#[test]
fn with_revocations_installed_unlisted_votes_are_handed_on_once_and_a_revoked_one_refused() {
    let rt = runtime();
    let (stage, app, _refresh) = revocations_installed("list_revocations", &rt);
    let before = (rows(&stage), writer_pool_evidence(&app));
    // An ordinary member's vote, and a first vote (no token): each is handed
    // on once, marked for Node, for its conversation not being listed.
    let member = member_token(&stage, 2, 0);
    for (case, token) in [("member", Some(member.as_str())), ("first vote", None)] {
        let (out, line) = listed_route_vote(&rt, &app, token);
        assert_eq!(out.status, 502, "{case}");
        assert!(marked_for_node(&out), "{case}: handed on unmarked");
        assert_eq!(
            line["handback"],
            crate::post_votes::UNLISTED,
            "{case}: {line}"
        );
        assert_eq!(line["http"]["status_code"], 502, "{case}");
    }
    // A revoked session: the shared route's 401, for a conversation the list
    // does not name, never handed on.
    let revoked = member_token(&stage, 4, 2);
    let (out, lines) = rt.block_on(crate::route::db_connect_tests::access_lines(
        crate::route::AFTER_SERVE.scope(
            Box::new(|status, reason| {
                assert_eq!(
                    (status, reason),
                    (401, None),
                    "the entry check precedes classification"
                );
            }),
            crate::route::handle(app.clone(), unlisted_request(Some(&revoked))),
        ),
    ));
    assert_eq!(lines.len(), 1);
    let line: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(out.status, 401);
    assert!(!marked_for_node(&out), "a revoked vote was handed on");
    assert_eq!(
        serde_json::from_str::<Value>(&body_text(&out)).unwrap()["error"],
        "polis_err_treevite_session_revoked"
    );
    assert!(line.get("handback").is_none(), "{line}");
    // Nothing written, and no pool of the writer's touched by any of them.
    assert_eq!(
        (rows(&stage), writer_pool_evidence(&app)),
        before,
        "an unlisted or revoked vote wrote a row or took a writer connection"
    );
}

#[test]
fn a_refresh_between_entry_and_return_keeps_an_unlisted_votes_hand_on() {
    let rt = runtime();
    let (stage, app, refresh) = revocations_installed("list_revocations_refresh", &rt);
    let before = (rows(&stage), writer_pool_evidence(&app));
    // Refreshes land while the votes are in the route: the snapshot is
    // replaced again and again, between a loaded one and an empty one, as a
    // refresh replaces it, on another worker of the same runtime.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let refreshes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let refreshing = rt.spawn({
        let (refresh, stop, refreshes) = (refresh.clone(), stop.clone(), refreshes.clone());
        async move {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                refresh.refresh().await;
                refresh
                    .snapshot
                    .replace(polis_auth::revocation::Snapshot::default());
                refreshes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }
    });
    let member = member_token(&stage, 2, 0);
    for round in 0..200 {
        for token in [Some(member.as_str()), None] {
            let (out, line) = listed_route_vote(&rt, &app, token);
            assert_eq!(out.status, 502, "round {round} {}", token.is_some());
            assert!(
                marked_for_node(&out),
                "round {round}: the hand-on lost its mark"
            );
            assert_eq!(line["handback"], crate::post_votes::UNLISTED, "{line}");
        }
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    rt.block_on(refreshing).unwrap();
    assert!(refreshes.load(std::sync::atomic::Ordering::SeqCst) > 0);
    assert_eq!((rows(&stage), writer_pool_evidence(&app)), before);
}

/// Health counters are process-wide. Run this pair alone so exact deltas
/// belong to the two final responses even in a parallel cargo test run.
#[test]
fn unlisted_exit_revocation_counts_final_handbacks() {
    const CHILD: &str = "POLIS_TEST_UNLISTED_EXIT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success(), "exit-check child failed");
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with("test result: ok. 1 passed;")),
            "exit-check child did not report one passing test"
        );
        return;
    }
    let rt = runtime();
    let (stage, mut app, refresh) = revocations_installed("exit_revocation", &rt);
    // The loopback conformance proxy serves HTTP, as on a network host.
    Arc::get_mut(&mut app).unwrap().use_network_host = true;
    let before = (rows(&stage), writer_pool_evidence(&app));
    for (uid, pid, status) in [(4, 2, 401), (2, 0, 502)] {
        let replacement = polis_auth::revocation::Snapshot::load(&mut stage.db.connect()).unwrap();
        assert!(replacement.contains(1, 2));
        refresh.snapshot.replace(Default::default());
        let mut request = unlisted_request(Some(&member_token(&stage, uid, pid)));
        // A JSON reserialization would lose these bytes on the hand-back.
        request.body.extend_from_slice(b" \n");
        let snapshot = refresh.snapshot.clone();
        let replacement = Arc::new(Mutex::new(Some(replacement)));
        let app_for_route = app.clone();
        let handler = Arc::new(move |request| {
            let (snapshot, replacement, app) =
                (snapshot.clone(), replacement.clone(), app_for_route.clone());
            async move {
                let publish = move |status, reason| {
                    assert_eq!((status, reason), (502, Some(UNLISTED)));
                    assert!(!snapshot.contains("2plain", pid as i32));
                    snapshot.replace(replacement.lock().unwrap().take().unwrap());
                };
                let (out, lines) = crate::route::db_connect_tests::access_lines(
                    crate::route::AFTER_SERVE
                        .scope(Box::new(publish), crate::route::handle(app, request)),
                )
                .await;
                assert_eq!(out.status, status);
                assert_eq!(lines.len(), 1);
                let line: Value = serde_json::from_str(&lines[0]).unwrap();
                assert_eq!(line["http"]["status_code"], status);
                if status == 401 {
                    assert!(
                        !out.headers
                            .iter()
                            .any(|(name, _)| name.eq_ignore_ascii_case("X-Polis-Vote-Dispatch"))
                    );
                    assert_eq!(
                        serde_json::from_str::<Value>(&body_text(&out)).unwrap()["error"],
                        "polis_err_treevite_session_revoked"
                    );
                } else {
                    assert!(marked_for_node(&out));
                    assert_eq!(line["handback"], UNLISTED);
                }
                out
            }
        });
        let live_snapshot = std::env::var_os("POLIS_TEST_UNLISTED_PROXY_DIR")
            .map(|_| polis_auth::revocation::Snapshot::load(&mut stage.db.connect()).unwrap());
        let unlisted = UNLISTED_HANDED_BACK.load(Ordering::Relaxed);
        let back = HANDED_BACK.load(Ordering::Relaxed);
        rt.block_on(async {
            if let (Some(dir), Some(live)) = (
                std::env::var_os("POLIS_TEST_UNLISTED_PROXY_DIR"),
                live_snapshot,
            ) {
                refresh.snapshot.replace(live);
                proxy_vote(std::path::Path::new(&dir), app.clone(), &request, status).await;
                refresh.snapshot.replace(Default::default());
            }
            // Also exercise the ordinary route directly to cover AFTER_SERVE
            // mid-request snapshot publication and handback counter deltas.
            handler(request).await;
        });
        assert!(
            refresh.snapshot.contains("2plain", 2),
            "exit hook must publish"
        );
        assert_eq!((rows(&stage), writer_pool_evidence(&app)), before);
        let expected = u64::from(status == 502);
        assert_eq!(HANDED_BACK.load(Ordering::Relaxed) - back, expected);
        assert_eq!(
            UNLISTED_HANDED_BACK.load(Ordering::Relaxed) - unlisted,
            expected
        );
    }
    // A 502 from the route prelude has no unlisted classification.
    let unlisted = UNLISTED_HANDED_BACK.load(Ordering::Relaxed);
    let mut malformed = unlisted_request(None);
    malformed.body.clear();
    assert_eq!(
        rt.block_on(crate::route::handle(app, malformed)).status,
        502
    );
    assert_eq!(UNLISTED_HANDED_BACK.load(Ordering::Relaxed), unlisted);
}

#[test]
fn classify_refuses_revoked_sessions_for_listed_and_unlisted_conversations() {
    use sha2::{Digest, Sha256};

    let rt = runtime();
    let (stage, app, _refresh) = revocations_installed("classify_revocation", &rt);
    // Test revoked participant (uid=4, pid=2, zid=1) under both an unlisted
    // request body and a listed request body ("2other" is the configured code).
    let cfg = format!("{:x}", Sha256::digest(b"1\n1\n0\n2other\n"));
    let token = member_token(&stage, 4, 2);
    for code in ["2plain", "2other"] {
        let body = format!(
            r#"{{"conversation_id":"{code}","tid":0,"vote":{}}}"#,
            crate::votes::WIRE_AGREE
        );
        let head = format!(
            "{}{}POST /api/v3/votes HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nX-Forwarded-Proto: https\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n",
            "0".repeat(32),
            cfg,
            body.len()
        );
        let mut raw = head.into_bytes();
        raw.extend_from_slice(body.as_bytes());
        let expected_hdr = format!("refuse-v1 {:x}", Sha256::digest(&raw));
        let len = raw.len().to_string();
        let req = Request {
            method: "POST".into(),
            target: crate::post_votes::classify::CHECK.into(),
            headers: crate::http::Headers::from_raw([
                ("host", "localhost"),
                ("content-length", len.as_str()),
            ]),
            body: raw,
        };
        let out = rt.block_on(crate::dispatch(app.clone(), None, req));
        assert_eq!(out.status, 401, "{code}");
        assert!(
            out.headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case(crate::post_votes::classify::CLASSIFY_HEADER)
                    && v == &expected_hdr
            }),
            "{code}: {:?}",
            out.headers
        );
        assert_eq!(
            serde_json::from_str::<Value>(&body_text(&out)).unwrap()["error"],
            "polis_err_treevite_session_revoked"
        );
    }
}

/// An unlisted non-revoked vote goes to Node before dispatch, while a revoked
/// session receives a terminal 401 directly through the classify path and never
/// reaches Node.
async fn proxy_vote(dir: &std::path::Path, app: Arc<App>, request: &Request, expected_status: u16) {
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let handler = Arc::new(move |outer: Request| {
        let app = app.clone();
        let sent = sent.clone();
        async move {
            assert_eq!(outer.target, crate::post_votes::classify::CHECK);
            let vote = crate::post_votes::classify::Reader::new(&app)
                .unwrap()
                .unpack(&outer)
                .unwrap();
            let reply = crate::dispatch(app, None, outer).await;
            sent.send((vote, reply.status)).unwrap();
            reply
        }
    });
    let ports = (32000..32128)
        .map(|port| std::net::SocketAddr::from(([127, 0, 0, 1], port)))
        .collect::<Vec<_>>();
    let listener = tokio::net::TcpListener::bind(ports.as_slice())
        .await
        .unwrap();
    std::fs::write(
        dir.join("writer-port"),
        listener.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = crate::http::serve_until(listener, handler, crate::http::Listener::Main, async {
        let _ = stopped.await;
    });
    let client = async {
        let response = reqwest::Client::builder()
            .no_proxy()
            .unix_socket(dir.join("proxy.sock"))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
            .post(format!("http://localhost{PATH}"))
            .header("content-type", "application/json")
            .header(
                "authorization",
                request.headers.get("authorization").unwrap(),
            )
            .body(request.body.clone())
            .send()
            .await
            .unwrap();
        let (vote, status) = tokio::time::timeout(Duration::from_secs(5), received.recv())
            .await
            .unwrap()
            .unwrap();
        if expected_status == 401 {
            assert_eq!(response.status(), 401);
            assert!(response.headers().get("X-Polis-Vote-Dispatch").is_none());
            let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
            assert_eq!(body["error"], "polis_err_treevite_session_revoked");
            assert_eq!(status, 401);
        } else {
            assert_eq!(response.status(), 200);
            assert_eq!(response.bytes().await.unwrap().as_ref(), request.body);
            assert_eq!(status, 204);
        }
        assert_eq!(vote.body, request.body);
        assert_eq!(
            vote.headers.get("authorization"),
            request.headers.get("authorization")
        );
        stop.send(()).unwrap();
    };
    let (served, ()) = tokio::join!(server, client);
    served.unwrap();
}
