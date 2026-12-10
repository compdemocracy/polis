//! The live comment handler's identity switches, asked through the whole
//! route against a database built from the published migrations, with the
//! vote writer's first contact underneath: a comment with no token creates
//! its author and returns a token, or is refused first with nothing written
//! in a closed conversation; an anonymous member token whose row is gone gets
//! a new participant and a new token (the maintainers' rulings); a
//! Treevite member whose row is the token's is admitted. With each switch
//! off, the request is handed back exactly as before.
use super::{database::Database, *};
use crate::http::Headers;
use crate::post_comments;
use polis_auth::Pid;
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

/// The live comment handler with the identity switch and the first-contact
/// switch each on or off.
fn app(
    stage: &Stage,
    rt: &tokio::runtime::Runtime,
    identity: bool,
    first_contact: bool,
) -> Arc<App> {
    let writer = post_comments::tests::database::writer_on(
        &stage.db.config,
        stage.public.as_bytes(),
        vec![],
        post_comments::tests::database::patient_insert_limits(),
    );
    let app = comment_app(
        stage,
        writer.with_identity(
            identity,
            first_contact.then(|| first_contact_lane(stage, first_contact_limits())),
        ),
    );
    // Every pool's first connection, before anything is timed.
    rt.block_on(async {
        if let Some(lane) = &app.post_comments.as_ref().unwrap().first_contact_pool() {
            lane.with(|c| Ok(c.simple_query("select 1").map(drop)?))
                .await
                .unwrap();
        }
    });
    app
}

fn first_contact_lane(stage: &Stage, limits: db::Limits) -> FirstContact {
    let connector = || Connector::Plain(Box::new(stage.db.config.clone()));
    FirstContact {
        pool: db::Pool::writer(connector(), limits),
        looks: db::Pool::new(connector(), crate::post_votes::commit_look_limits()),
        keys: Arc::new(keys(stage)),
        issuer: "fixture".into(),
        audience: "fixture".into(),
    }
}

fn comment_app(stage: &Stage, writer: post_comments::Writer) -> Arc<App> {
    let mut app = App::new(
        &post_comments::tests::database::app_config(),
        db::Pool::new(
            Connector::Plain(Box::new(stage.db.config.clone())),
            read_limits(),
        ),
    );
    app.post_comments = Some(writer);
    Arc::new(app)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// A comment through the whole route, and its notification work settled.
fn comment(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    token: Option<&str>,
) -> (u16, String) {
    let (status, body, _) = comment_with(rt, app, body, token, &[]);
    (status, body)
}

/// A comment with headers of its own: its status, its body and the
/// hand-back's dispatch mark.
fn comment_with(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    body: Value,
    token: Option<&str>,
    extra: &[(&str, &str)],
) -> (u16, String, Option<String>) {
    let r = comment_request(body, token, extra);
    let out = rt.block_on(route::handle(app.clone(), r));
    post_comments::tests::database::settle(rt, app);
    let mark = out
        .headers
        .iter()
        .find(|(name, _)| name == "X-Polis-Comment-Dispatch")
        .map(|(_, value)| value.to_string());
    (
        out.status,
        post_comments::tests::database::body_of(&out),
        mark,
    )
}

fn comment_request(body: Value, token: Option<&str>, extra: &[(&str, &str)]) -> Request {
    let mut r = post_comments::tests::req(&body.to_string());
    let bearer = token.map(|token| format!("Bearer {token}"));
    let mut headers = vec![
        ("host", "localhost:5000"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(bearer) = &bearer {
        headers.push(("authorization", bearer.as_str()));
    }
    headers.extend_from_slice(extra);
    r.headers = Headers::from_raw(headers);
    r
}

fn now() -> u64 {
    (crate::clock::now_ms() / 1000.0) as u64
}

/// An anonymous member's token for `2plain`.
fn member_token(stage: &Stage, uid: i32, pid: u32) -> String {
    polis_auth::participant_mint::mint(
        &keys(stage),
        polis_auth::participant_mint::Identity::anonymous(Uid(uid)),
        "2plain",
        Pid(pid),
        "fixture",
        "fixture",
        now,
    )
    .unwrap()
}

/// Who a token the reply carried names, as the writer verifies it.
fn holder(stage: &Stage, token: &str) -> (participant::Kind, i32) {
    let verifier =
        participant::Verifier::new(stage.public.as_bytes(), "fixture", "fixture").unwrap();
    let identity = verifier
        .verify(&format!("Bearer {token}"), "2plain", now())
        .expect("the reply's token verifies");
    (identity.kind, identity.uid().0)
}

/// Users, participants, extended rows and comments.
fn rows(stage: &Stage) -> [i64; 4] {
    let mut c = stage.db.connect();
    let mut count = |table: &str| -> i64 {
        c.query_one(&format!("select count(*) from {table}"), &[])
            .unwrap()
            .get(0)
    };
    [
        count("users"),
        count("participants"),
        count("participants_extended"),
        count("comments"),
    ]
}

fn author_of(stage: &Stage, text: &str) -> Option<(i32, i32)> {
    stage
        .db
        .connect()
        .query_opt(
            "select pid, uid from comments where zid=1 and txt=$1",
            &[&text],
        )
        .unwrap()
        .map(|row| (row.get(0), row.get(1)))
}

fn pid_of(stage: &Stage, uid: i32) -> Option<i32> {
    stage
        .db
        .connect()
        .query_opt(
            "select pid from participants where zid=1 and uid=$1",
            &[&uid],
        )
        .unwrap()
        .map(|row| row.get(0))
}

#[test]
fn a_first_comment_with_no_token_creates_its_author_and_returns_a_token() {
    let stage = stage("comment_first_contact");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let text = "A generated first comment from nobody yet";
    let (status, body) = comment(
        &rt,
        &app,
        json!({"conversation_id":"2plain","txt":text}),
        None,
    );
    assert_eq!(status, 200, "{body}");
    // A user, a participant, its extended row and the comment.
    assert_eq!(
        rows(&stage),
        [before[0] + 1, before[1] + 1, before[2] + 1, before[3] + 1]
    );
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["currentPid"], json!(2));
    let token = value["auth"]["token"].as_str().unwrap().to_owned();
    assert_eq!(value["auth"]["token_type"], json!("Bearer"));
    let (kind, uid) = holder(&stage, &token);
    assert_eq!(kind, participant::Kind::Anonymous);
    assert_eq!(author_of(&stage, text), Some((2, uid)));
    assert_eq!(pid_of(&stage, uid), Some(2));
    // Its token makes it a member: no token in the reply, nobody new.
    let after = rows(&stage);
    let (status, body) = comment(
        &rt,
        &app,
        json!({"conversation_id":"2plain","txt":"A generated second comment"}),
        Some(&token),
    );
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(r#""auth""#), "{body}");
    assert_eq!(rows(&stage)[..3], after[..3]);
    assert_eq!(
        author_of(&stage, "A generated second comment"),
        Some((2, uid))
    );
}

#[test]
fn a_first_comment_is_refused_first_or_handed_back_with_nothing_written() {
    let stage = stage("comment_first_contact_not");
    let rt = runtime();
    let on = app(&stage, &rt, true, true);
    // A member's comment, for the duplicate below.
    let said = "A generated comment already said";
    let (status, body) = comment(
        &rt,
        &on,
        json!({"conversation_id":"2plain","txt":said}),
        Some(&member_token(&stage, 3, 1)),
    );
    assert_eq!(status, 200, "{body}");
    let before = rows(&stage);
    // Closed: Node's 403, nobody created, no token.
    let (status, body) = comment(
        &rt,
        &on,
        json!({"conversation_id":"2closed","txt":"A generated closed comment"}),
        None,
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("polis_err_conversation_is_closed"), "{body}");
    assert!(!body.contains(r#""auth""#), "{body}");
    // A duplicate: Node creates the person before its 409. Handed back.
    let (status, _) = comment(
        &rt,
        &on,
        json!({"conversation_id":"2plain","txt":said}),
        None,
    );
    assert_eq!(status, 502);
    // The first-contact switch off: handed back, as before it existed.
    let off = app(&stage, &rt, true, false);
    let (status, _) = comment(
        &rt,
        &off,
        json!({"conversation_id":"2plain","txt":"A generated comment, switch off"}),
        None,
    );
    assert_eq!(status, 502);
    assert_eq!(rows(&stage), before);
}

/// Drops uid 3's row (participant 1) and gives participant number 1 to
/// another person, uid 5, as the highest plus one would after it was removed.
fn stage_with_row_gone(label: &str) -> Stage {
    let stage = stage(label);
    stage
        .db
        .connect()
        .batch_execute(
            "INSERT INTO users(uid) VALUES (5);
             DELETE FROM participants WHERE zid=1 AND uid=3;
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid,pid,uid,nsli) VALUES (1,1,5,0);
             ALTER TABLE participants ENABLE TRIGGER USER;",
        )
        .unwrap();
    stage
}

#[test]
fn a_member_whose_row_is_gone_gets_a_new_row_and_a_new_token() {
    let stage = stage_with_row_gone("comment_rejoin");
    let rt = runtime();
    let stale = member_token(&stage, 3, 1);
    // The first-contact switch off: handed back, nothing written.
    let off = app(&stage, &rt, true, false);
    let before = rows(&stage);
    let (status, _) = comment(
        &rt,
        &off,
        json!({"conversation_id":"2plain","txt":"A generated stale comment"}),
        Some(&stale),
    );
    assert_eq!(status, 502);
    assert_eq!(rows(&stage), before);
    // On: no user; a participant, its extended row and the comment, under the
    // new number, never under uid 5's.
    let on = app(&stage, &rt, true, true);
    let text = "A generated comment from a stale token";
    let (status, body) = comment(
        &rt,
        &on,
        json!({"conversation_id":"2plain","txt":text}),
        Some(&stale),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        rows(&stage),
        [before[0], before[1] + 1, before[2] + 1, before[3] + 1]
    );
    assert_eq!(pid_of(&stage, 3), Some(2));
    assert_eq!(author_of(&stage, text), Some((2, 3)));
    let value: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["currentPid"], json!(2));
    assert_eq!(
        holder(&stage, value["auth"]["token"].as_str().unwrap()),
        (participant::Kind::Anonymous, 3)
    );
}

#[test]
fn a_treevite_member_whose_row_is_the_tokens_comments_with_the_identity_switch() {
    let stage = stage("comment_treevite_member");
    stage
        .db
        .connect()
        .batch_execute("UPDATE conversations SET treevite_enabled=true WHERE zid=1")
        .unwrap();
    let rt = runtime();
    let token = member_token(&stage, 3, 1);
    let off = app(&stage, &rt, false, false);
    let before = rows(&stage);
    let (status, _) = comment(
        &rt,
        &off,
        json!({"conversation_id":"2plain","txt":"A generated Treevite comment"}),
        Some(&token),
    );
    assert_eq!(status, 502);
    assert_eq!(rows(&stage), before);
    let on = app(&stage, &rt, true, false);
    let (status, body) = comment(
        &rt,
        &on,
        json!({"conversation_id":"2plain","txt":"A generated Treevite comment"}),
        Some(&token),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        author_of(&stage, "A generated Treevite comment"),
        Some((1, 3))
    );
    assert!(!body.contains(r#""auth""#), "{body}");
}

/// A first comment with a fault: its status, its body and its dispatch mark.
fn faulted(
    rt: &tokio::runtime::Runtime,
    app: &Arc<App>,
    text: &str,
    token: Option<&str>,
    fault: &str,
) -> (u16, String, Option<String>) {
    comment_with(
        rt,
        app,
        json!({"conversation_id":"2plain","txt":text}),
        token,
        &[(post_comments::FIRST_CONTACT_FAULT_HEADER, fault)],
    )
}

/// The reply's token names the comment's author, who is new.
fn answered_with_its_author(stage: &Stage, before: [i64; 4], text: &str, body: &str) {
    assert_eq!(
        rows(stage),
        [before[0] + 1, before[1] + 1, before[2] + 1, before[3] + 1]
    );
    let value: Value = serde_json::from_str(body).unwrap();
    let pid = value["currentPid"].as_i64().unwrap() as i32;
    let (kind, uid) = holder(stage, value["auth"]["token"].as_str().unwrap());
    assert_eq!(kind, participant::Kind::Anonymous);
    assert_eq!(author_of(stage, text), Some((pid, uid)));
    assert!(value["tid"].as_i64().is_some(), "{body}");
}

#[test]
fn a_tokenless_first_comment_shortens_its_wait_after_slow_admission() {
    let stage = stage("comment_slow_admission");
    check_wait_after_slow_admission(&stage, None);
}

#[test]
fn a_rejoining_first_comment_shortens_its_wait_after_slow_admission() {
    let stage = stage_with_row_gone("comment_rejoin_slow_admission");
    check_wait_after_slow_admission(&stage, Some(&member_token(&stage, 3, 1)));
}

fn check_wait_after_slow_admission(stage: &Stage, token: Option<&str>) {
    use std::sync::atomic::Ordering::SeqCst;
    use tokio::time::{advance, timeout};

    async fn wait_for(count: &std::sync::atomic::AtomicUsize) {
        let start = std::time::Instant::now();
        while count.load(SeqCst) == 0 {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "pool operation never reached"
            );
            tokio::task::yield_now().await;
        }
    }

    let writer = post_comments::tests::database::waiting_writer_on(
        &stage.db.config,
        stage.public.as_bytes(),
    );
    let reads = writer.startup_pools()[1].clone();
    // Keep the worker before its claim. Its pool must outwait either reply
    // deadline so a pool timeout cannot supply the hand-back under test.
    let lane = first_contact_lane(
        stage,
        db::Limits {
            acquire_timeout: Duration::from_secs(5),
            ..first_contact_limits()
        },
    );
    let writes = lane.pool.clone();
    let app = comment_app(stage, writer.with_identity(true, Some(lane)));
    let req = comment_request(
        json!({"conversation_id":"2plain","txt":"A generated first comment after slow admission"}),
        token,
        &[],
    );
    let before = rows(stage);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap();
    rt.block_on(async {
        let admission = reads.hold_all_slots().unwrap();
        let worker = writes.hold_all_slots().unwrap();
        let mut request = tokio::spawn(route::handle(app, req));
        // Yield without advancing the clock while real database work runs.
        wait_for(&reads.evidence.pending).await;
        advance(Duration::from_millis(1250)).await;
        drop(admission);
        wait_for(&writes.evidence.pending).await;
        // Of the 2200 ms wait, slow admission used 1000 ms beyond its
        // usual 250 ms. Check both sides of the remaining 1200 ms.
        assert!(
            timeout(Duration::from_millis(1190), &mut request)
                .await
                .is_err(),
            "handed back early"
        );
        let out = timeout(Duration::from_millis(20), request)
            .await
            .expect("the handler must hand back after 1200 ms of waiting")
            .unwrap();
        assert_eq!(out.status, 502);
        assert!(
            out.headers
                .iter()
                .any(|(k, v)| k == "X-Polis-Comment-Dispatch" && v == "refused")
        );
        drop(worker);
        wait_for(&writes.evidence.completed).await;
    });
    assert_eq!(rows(stage), before);
}

#[test]
fn past_its_wait_a_first_comment_not_yet_claimed_is_handed_back_and_never_written() {
    let stage = stage("comment_first_contact_abandoned");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let abandoned = post_comments::first_contact_counts()[0];
    let text = "A generated first comment whose worker starts late";
    // The worker starts after the request's wait: the request abandons the
    // comment and hands it back, marked as not stored.
    let (status, body, mark) = faulted(&rt, &app, text, None, "hold_before_start");
    assert_eq!(status, 502, "{body}");
    assert_eq!(mark.as_deref(), Some("refused"));
    assert!(post_comments::first_contact_counts()[0] > abandoned);
    // The worker then runs its transaction and rolls back at its claim:
    // nobody and nothing, then or later.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(rows(&stage), before);
    assert_eq!(author_of(&stage, text), None);
}

#[test]
fn past_its_wait_a_first_comment_already_claimed_is_answered_from_its_commit() {
    let stage = stage("comment_first_contact_claimed");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let text = "A generated first comment whose commit is slow";
    // The worker claims its COMMIT and holds past the request's wait: the
    // request may not hand it back, and waits for the commit.
    let (status, body, _) = faulted(&rt, &app, text, None, "hold_after_claim");
    assert_eq!(status, 200, "{body}");
    answered_with_its_author(&stage, before, text, &body);
}

#[test]
fn a_lost_acknowledgement_of_a_commit_is_looked_up_and_answered_with_the_token() {
    let stage = stage("comment_first_contact_confirmed");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let confirmed = post_comments::first_contact_counts()[2];
    let text = "A generated first comment whose commit was not acknowledged";
    let (status, body, _) = faulted(&rt, &app, text, None, "lose_ack_committed");
    assert_eq!(status, 200, "{body}");
    answered_with_its_author(&stage, before, text, &body);
    assert!(post_comments::first_contact_counts()[2] > confirmed);
}

#[test]
fn a_lost_acknowledgement_of_a_rollback_is_handed_to_node_with_nothing_written() {
    let stage = stage("comment_first_contact_aborted");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let text = "A generated first comment that rolled back unacknowledged";
    let (status, body, mark) = faulted(&rt, &app, text, None, "lose_ack_aborted");
    // Nothing was stored: handed back, marked, for Node to store once.
    assert_eq!(status, 502, "{body}");
    assert_eq!(mark.as_deref(), Some("refused"), "{body}");
    assert_eq!(rows(&stage), before);
}

#[test]
fn a_lost_acknowledgement_the_second_look_cannot_resolve_answers_nodes_error_and_is_counted() {
    let stage = stage("comment_first_contact_unresolved");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let before = rows(&stage);
    let [_, unknown, _, unresolved] = post_comments::first_contact_counts();
    let text = "A generated first comment nobody can tell about";
    // The write had begun: Node's error, counted, never handed back.
    let (status, body, mark) = faulted(&rt, &app, text, None, "lose_ack_unresolved");
    // Never handed to Node, which could create the author a second time.
    assert_eq!(status, 500, "{body}");
    assert!(body.contains("polis_err_post_comment"), "{body}");
    assert_eq!(mark, None);
    let [_, unknown_after, _, unresolved_after] = post_comments::first_contact_counts();
    assert!(unknown_after > unknown);
    assert!(unresolved_after > unresolved);
    // The test's transaction really rolled back.
    assert_eq!(rows(&stage), before);
}

/// Two lost acknowledgements at once, while both connections of the second
/// look's pool are held, as two looks stalled on a database that stopped
/// answering would hold them: a first comment and a member's comment are
/// still admitted and stored, and the two lost acknowledgements, whose looks
/// cannot read, are Node's error for a failed write, never handed back. Had
/// the looks read on the comment writer's read pool (which admits every
/// comment), they would have found their COMMITs and answered 200.
#[test]
fn two_lost_acknowledgements_at_once_leave_comments_admitted() {
    let stage = stage("comment_first_contact_two_looks");
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let looks = app
        .post_comments
        .as_ref()
        .unwrap()
        .first_contact_looks()
        .unwrap()
        .clone();
    let mut release = Vec::new();
    for _ in 0..crate::post_votes::commit_look_limits().size {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (entered, seen) = std::sync::mpsc::channel::<()>();
        let looks = looks.clone();
        rt.spawn(async move {
            looks
                .with(move |_| {
                    entered.send(()).unwrap();
                    let _ = wait.recv();
                    Ok(())
                })
                .await
                .unwrap();
        });
        seen.recv_timeout(std::time::Duration::from_secs(5))
            .expect("a connection of the look pool held");
        release.push(go);
    }
    let first_pool = app
        .post_comments
        .as_ref()
        .unwrap()
        .first_contact_pool()
        .unwrap()
        .clone();
    let first_completed = first_pool.evidence.snapshot()[3];
    let looks_pending = looks.evidence.snapshot()[1];
    let [_, unknown, _, unresolved] = post_comments::first_contact_counts();
    let lost = [
        "A generated first comment whose acknowledgement was lost, one",
        "A generated first comment whose acknowledgement was lost, two",
    ];
    let first = "A generated first comment while two looks ask";
    let member = "A generated member comment while two looks ask";
    let token = member_token(&stage, 2, 0);
    let (looked, admitted) = std::thread::scope(|s| {
        let looked: Vec<_> = lost
            .iter()
            .map(|text| {
                let (rt, app) = (&rt, &app);
                s.spawn(move || faulted(rt, app, text, None, "lose_ack_committed"))
            })
            .collect();
        // Wait until both lost-acknowledgement workers have released the
        // first-contact write pool and are actively blocked asking on the look
        // pool, rather than sleeping a fixed 50 ms that can send a third first
        // comment while both first-contact slots are still held.
        let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while post_comments::first_contact_counts()[1] < unknown + 2
            || first_pool.evidence.snapshot()[3] < first_completed + 2
            || looks.evidence.snapshot()[1] < looks_pending + 2
        {
            assert!(
                std::time::Instant::now() < ready_deadline,
                "both lost acknowledgements did not enter their second looks in time"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            post_comments::first_contact_counts()[3],
            unresolved,
            "both second looks must still be asking when admitted comments are sent"
        );
        let admitted = [
            comment(
                &rt,
                &app,
                json!({"conversation_id":"2plain","txt":first}),
                None,
            ),
            comment(
                &rt,
                &app,
                json!({"conversation_id":"2plain","txt":member}),
                Some(&token),
            ),
        ];
        let looked: Vec<_> = looked.into_iter().map(|h| h.join().unwrap()).collect();
        (looked, admitted)
    });
    for (status, body) in &admitted {
        assert_eq!(*status, 200, "admitted while two looks ask: {body}");
    }
    assert!(author_of(&stage, first).is_some());
    assert_eq!(author_of(&stage, member).map(|(pid, _)| pid), Some(0));
    for ((status, body, mark), text) in looked.iter().zip(lost) {
        assert_eq!(*status, 500, "{body}");
        assert!(body.contains("polis_err_post_comment"), "{body}");
        assert_eq!(*mark, None, "never handed back");
        assert!(author_of(&stage, text).is_some(), "its COMMIT landed");
    }
    assert!(post_comments::first_contact_counts()[3] >= unresolved + 2);
    drop(release);
}

#[test]
fn a_stale_tokens_new_participant_records_where_it_came_from() {
    let stage = stage_with_row_gone("comment_rejoin_origin");
    // The column Node's extended row carries the origin in.
    stage
        .db
        .connect()
        .batch_execute(include_str!(
            "../../../server/postgres/migrations/000003_add_origin_permanent_cookie_columns.sql"
        ))
        .unwrap();
    let rt = runtime();
    let app = app(&stage, &rt, true, true);
    let stale = member_token(&stage, 3, 1);
    let (status, body, _) = comment_with(
        &rt,
        &app,
        json!({"conversation_id":"2plain","txt":"A generated comment with a referrer"}),
        Some(&stale),
        &[
            ("referer", "https://example.org/a-page"),
            ("origin", "https://example.org"),
        ],
    );
    assert_eq!(status, 200, "{body}");
    let row = stage
        .db
        .connect()
        .query_one(
            "select referrer, origin from participants_extended where zid=1 and uid=3",
            &[],
        )
        .unwrap();
    assert_eq!(
        row.get::<_, Option<String>>(0).as_deref(),
        Some("https://example.org/a-page")
    );
    assert_eq!(
        row.get::<_, Option<String>>(1).as_deref(),
        Some("https://example.org")
    );
}
