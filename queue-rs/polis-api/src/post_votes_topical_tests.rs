//! Tests for running the live vote writer beside `TOPICAL_COMMENT_RATIO > 0`:
//! startup parsing (live vs observe), conditional `topic_agenda_selections`
//! privilege checks on both admission pools, resolved-PID admission hand-back,
//! SQL-free classification, and prompt hand-back under table-lock contention
//! alongside concurrent comments and `GET /api/v3/nextComment`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::post_votes::write_check::TOPIC_AGENDA_SELECTIONS;
use polis_queue_adapter::jobs::transport::Connector;

#[test]
fn topical_ratio_parser_accepts_finite_unit_interval_and_refuses_absent_or_malformed() {
    let cases: Vec<(Option<String>, Option<bool>)> =
        serde_json::from_str(include_str!("../tests/topical_ratios.json")).unwrap();
    for (raw, expected) in cases {
        match topical_selection_handback(raw.as_deref()) {
            Ok(enabled) => assert_eq!(Some(enabled), expected),
            Err(error) => {
                assert_eq!(expected, None);
                let message = error.to_string();
                assert!(message.contains("TOPICAL_COMMENT_RATIO"));
                if let Some(value) = raw.filter(|value| value.len() >= 3) {
                    assert!(!message.contains(&value));
                }
            }
        }
    }
}

#[test]
fn live_startup_accepts_valid_ratios_and_still_requires_translation_off() {
    const CHILD: &str = "POLIS_VOTE_TOPICAL_STARTUP_TEST";
    if let Ok(expect) = std::env::var(CHILD) {
        let result = Writer::from_env();
        match expect.as_str() {
            "handback_off" | "handback_on" => {
                let writer = result.unwrap().unwrap();
                assert_eq!(writer.hand_back_topic_selections, expect == "handback_on");
                #[cfg(feature = "db-tests")]
                database::check_configured_read_timeouts(&writer);
            }
            "refuse_ratio" => {
                let err = result.err().expect("must refuse ratio").to_string();
                assert!(err.contains("TOPICAL_COMMENT_RATIO"), "{err}");
            }
            "refuse_translation" => {
                let err = result.err().expect("must refuse translation").to_string();
                assert!(err.contains("SHOULD_USE_TRANSLATION_API"), "{err}");
            }
            other => panic!("unexpected mode: {other}"),
        }
        return;
    }
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let dir = std::env::temp_dir().join(format!("vote-topical-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("public.pem");
    std::fs::write(&key, rsa.public_key_to_pem().unwrap()).unwrap();
    for (ratio, translation, expect) in [
        (Some("0"), "false", "handback_off"),
        (Some("0.36"), "false", "handback_on"),
        (Some("1"), "false", "handback_on"),
        (None, "false", "refuse_ratio"),
        (Some(""), "false", "refuse_ratio"),
        (Some("-0.1"), "false", "refuse_ratio"),
        (Some("1.5"), "false", "refuse_ratio"),
        (Some("NaN"), "false", "refuse_ratio"),
        (Some("0.36"), "true", "refuse_translation"),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "post_votes::tests::topical::live_startup_accepts_valid_ratios_and_still_requires_translation_off",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, expect)
            .env("POLIS_API_POST_VOTES", "1")
            .env("SHOULD_USE_TRANSLATION_API", translation)
            .env(
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "postgres://postgres@127.0.0.1:9/postgres",
            )
            .env("POLIS_API_DB_TRANSPORT", "loopback")
            .env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", &key)
            .env("POLIS_JWT_ISSUER", "fixture")
            .env("POLIS_JWT_AUDIENCE", "fixture");
        #[cfg(feature = "db-tests")]
        child
            .env("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "1")
            .env(
                "POLIS_API_POST_VOTES_DATABASE_URL",
                std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap(),
            );
        if let Some(ratio) = ratio {
            child.env("TOPICAL_COMMENT_RATIO", ratio);
        }
        let output = child.output().unwrap();
        assert!(
            output.status.success(),
            "translation={translation} expect={expect}\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn write_check_plan_requires_topic_agenda_select_only_when_handback_enabled() {
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let public = rsa.public_key_to_pem().unwrap();
    let mut pg_cfg = postgres::Config::new();
    pg_cfg
        .host("127.0.0.1")
        .port(9)
        .user("u")
        .dbname("postgres");
    let connector = || Connector::Plain(Box::new(pg_cfg.clone()));
    for hand_back in [false, true] {
        let writer = Writer {
            slots: Arc::default(),
            pool: db::Pool::writer(connector(), writer_limits()),
            background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
            verifier: participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
            reads: db::Pool::new(connector(), read_limits()),
            admins: vec![],
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
            identity_no_write: true,
            identity_reads: Some(db::Pool::new(connector(), identity_read_limits())),
            first_contact: None,
            wait: false,
            conversations: Conversations::parse(Some("2fixture")).unwrap(),
            hand_back_topic_selections: hand_back,
        };
        for step in writer.write_check_plan() {
            let expected =
                hand_back && matches!(step.pool, "admission reads pool" | "identity reads pool");
            assert_eq!(
                step.rights.contains(&TOPIC_AGENDA_SELECTIONS),
                expected,
                "pool={} hand_back={hand_back}",
                step.pool
            );
        }
    }
}

#[test]
fn classify_stays_sql_free_and_keeps_same_digest_with_topic_handback_enabled() {
    use sha2::{Digest, Sha256};

    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let private = String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap();
    let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
    let keys = polis_auth::keys::Keys::from_environment(|name| match name {
        "JWT_PRIVATE_KEY" => Some(private.clone().into()),
        "JWT_PUBLIC_KEY" => Some(public.clone().into()),
        _ => None,
    })
    .unwrap();
    let mut pg_cfg = postgres::Config::new();
    pg_cfg
        .host("127.0.0.1")
        .port(9)
        .user("u")
        .dbname("postgres");
    let connector = || Connector::Plain(Box::new(pg_cfg.clone()));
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
    let mut app = route::App::new(&cfg, db::Pool::new(connector(), read_limits()));
    app.post_votes = Some(Writer {
        slots: Arc::default(),
        pool: db::Pool::writer(connector(), writer_limits()),
        background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        verifier: keys.verifier("fixture", "fixture").unwrap(),
        reads: db::Pool::new(connector(), read_limits()),
        admins: vec![],
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
        identity_no_write: false,
        identity_reads: None,
        first_contact: None,
        wait: false,
        conversations: Conversations::parse(Some("2listed")).unwrap(),
        hand_back_topic_selections: true,
    });
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let tok = polis_auth::participant_mint::mint(
        &keys,
        polis_auth::participant_mint::Identity::anonymous(polis_auth::Uid(1)),
        "2listed",
        polis_auth::Pid(0),
        "fixture",
        "fixture",
        || now,
    )
    .unwrap();
    // Digest stays bound to the 3 switches + conversation list only (no proxy change).
    let digest = format!("{:x}", Sha256::digest(b"0\n0\n0\n2listed\n"));
    let body = format!(
        r#"{{"conversation_id":"2listed","tid":0,"vote":{}}}"#,
        crate::votes::WIRE_AGREE
    );
    let envelope = format!(
        "{}{}POST /api/v3/votes HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nX-Forwarded-Proto: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAuthorization: Bearer {}\r\n\r\n{}",
        "0".repeat(32),
        digest,
        body.len(),
        tok,
        body
    )
    .into_bytes();
    let len = envelope.len().to_string();
    let check_req = Request {
        method: "POST".into(),
        target: crate::post_votes::classify::CHECK.into(),
        headers: crate::http::Headers::from_raw([
            ("host", "localhost"),
            ("content-length", len.as_str()),
        ]),
        body: envelope,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let out = rt.block_on(crate::dispatch(Arc::new(app), None, check_req));
    assert_eq!(
        out.status, 200,
        "classify must answer 200 without touching DB"
    );
}

#[cfg(feature = "db-tests")]
mod database {
    use super::*;
    use crate::{
        http::Headers,
        post_comments::tests::database as comments,
        post_votes::{tests::database::Database, write_check},
        route::App,
        votes::{StorageConvention, VoteChoice, WIRE_AGREE},
    };
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn mint_member(key: &EncodingKey, uid: i32, pid: u32, code: &str, xid: Option<&str>) -> String {
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        let mut claims = json!({
            "uid": uid,
            "pid": pid,
            "conversation_id": code,
            "sub": format!("anon:{uid}"),
            "iss": "fixture",
            "aud": "fixture",
            "exp": now + 3600,
            "iat": now,
            "anonymous_participant": true,
        });
        if let Some(xid) = xid {
            claims["xid"] = json!(xid);
            claims["sub"] = json!(format!("xid:{xid}"));
            claims
                .as_object_mut()
                .unwrap()
                .remove("anonymous_participant");
            claims["xid_participant"] = json!(true);
        }
        format!(
            "Bearer {}",
            encode(&Header::new(Algorithm::RS256), &claims, key).unwrap()
        )
    }

    fn seeded(label: &str) -> Database {
        let db = Database::exclusive(label);
        db.connect()
            .batch_execute(include_str!(
                "../../../server/postgres/migrations/000012_create_topic_agenda_selections.sql"
            ))
            .unwrap();
        db.connect()
            .batch_execute(
                "CREATE TABLE IF NOT EXISTS oidc_user_mappings(uid integer);
                 INSERT INTO users(uid) VALUES(1),(2),(3);
                 INSERT INTO conversations(zid,owner,is_active,modified) VALUES(1,1,true,0);
                 INSERT INTO zinvites(zid,zinvite) VALUES(1,'2fixture');
                 ALTER TABLE participants DISABLE TRIGGER USER;
                 INSERT INTO participants(zid,pid,uid,nsli) VALUES(1,0,1,3),(1,1,2,3),(1,2,3,3);
                 ALTER TABLE participants ENABLE TRIGGER USER;
                 INSERT INTO xids(uid,xid,owner) VALUES(3,'ext-member-3',1);
                 INSERT INTO comments(zid,pid,uid,txt,mod,created) VALUES
                   (1,0,1,'Seed zero',1,10),(1,0,1,'Seed one',1,11),(1,0,1,'Seed two',1,12);
                 INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,caching_tick,data) VALUES
                   (1,'test',1,100,1,'{\"comment-priorities\":{\"0\":0.5,\"1\":0.5,\"2\":0.5},\"tids\":[0,1,2],\"meta-tids\":[],\"mod-in\":[0,1,2],\"mod-out\":[],\"in-conv\":[0,1,2],\"n\":3,\"n-cmts\":3,\"lastVoteTimestamp\":100}'::jsonb);",
            )
            .unwrap();
        db
    }

    fn build_app(
        db: &Database,
        public: &[u8],
        identity_no_write: bool,
        hand_back_topic_selections: bool,
        with_comments_and_next: bool,
    ) -> Arc<App> {
        let connector = || Connector::Plain(Box::new(db.config.clone()));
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
            pool: db::Pool::writer(connector(), writer_limits()),
            background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
            verifier: participant::Verifier::new(public, "fixture", "fixture").unwrap(),
            reads: db::Pool::new(connector(), read_limits()),
            admins: vec![],
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
            identity_no_write,
            identity_reads: identity_no_write
                .then(|| db::Pool::new(connector(), identity_read_limits())),
            first_contact: None,
            wait: false,
            conversations: Conversations::parse(Some("2fixture")).unwrap(),
            hand_back_topic_selections,
        });
        if with_comments_and_next {
            app.post_comments = Some(comments::writer_on(
                &db.config,
                public,
                vec![],
                comments::patient_insert_limits(),
            ));
            app.next_comment_plain = true;
            app.next_comment_db = Some(db::Pool::new(
                connector(),
                crate::next_comment::pool_limits(),
            ));
        }
        Arc::new(app)
    }

    fn vote_req(token: &str, tid: i32, body_pid_hint: Option<i32>) -> Request {
        let mut body = json!({
            "conversation_id": "2fixture",
            "tid": tid,
            "vote": WIRE_AGREE,
        });
        if let Some(hint) = body_pid_hint {
            body["pid"] = json!(hint);
        }
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: Headers::from_raw([
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("x-forwarded-proto", "https"),
                ("authorization", token),
            ]),
            body: body.to_string().into_bytes(),
        }
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .unwrap()
    }

    // Called in the isolated startup process for both literal zero and enabled ratios.
    pub(super) fn check_configured_read_timeouts(writer: &Writer) {
        fn limits(c: &mut Client) -> Result<(String, String)> {
            let row = c.query_one(
                "SELECT current_setting('lock_timeout'), current_setting('statement_timeout')",
                &[],
            )?;
            Ok((row.try_get(0)?, row.try_get(1)?))
        }
        let url = std::env::var("POLIS_API_POST_VOTES_DATABASE_URL").unwrap();
        let (inherited, _) = limits(&mut Client::connect(&url, postgres::NoTls).unwrap()).unwrap();
        let rt = runtime();
        for pool in [&writer.reads, writer.identity_reads.as_ref().unwrap()] {
            let (lock, statement) = rt.block_on(pool.with(limits)).unwrap();
            assert_eq!(lock, inherited);
            assert_eq!(statement, "100ms");
        }
    }

    #[test]
    fn startup_write_check_enforces_topic_agenda_select_on_both_pools_only_when_needed() {
        let db = seeded("topical_write_check_priv");
        let role = format!("vote_topic_priv_{}", std::process::id());
        let mut admin = db.connect();
        admin
            .batch_execute(&format!(
                "DROP ROLE IF EXISTS {role};
                 CREATE ROLE {role} LOGIN;
                 GRANT USAGE ON SCHEMA public TO {role};
                 GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO {role};
                 GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {role};
                 GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA public TO {role};
                 REVOKE SELECT ON topic_agenda_selections FROM {role};"
            ))
            .unwrap();
        let mut role_cfg = db.config.clone();
        role_cfg.user(&role);
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let public = rsa.public_key_to_pem().unwrap();
        let connector = || Connector::Plain(Box::new(role_cfg.clone()));
        let make_writer = |hand_back: bool| Writer {
            slots: Arc::default(),
            pool: db::Pool::writer(connector(), writer_limits()),
            background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
            verifier: participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
            reads: db::Pool::new(connector(), read_limits()),
            admins: vec![],
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
            identity_no_write: true,
            identity_reads: Some(db::Pool::new(connector(), identity_read_limits())),
            first_contact: None,
            wait: false,
            conversations: Conversations::parse(Some("2fixture")).unwrap(),
            hand_back_topic_selections: hand_back,
        };
        let rt = runtime();
        // Literal 0 (hand_back=false) skips topic_agenda_selections and passes.
        rt.block_on(make_writer(false).check_can_write()).unwrap();
        // Positive ratio (hand_back=true) refuses naming both read pools & missing right.
        let err = rt
            .block_on(make_writer(true).check_can_write())
            .unwrap_err();
        assert_eq!(
            write_check::refusal_name(&err),
            "SELECT on topic_agenda_selections"
        );
        let msg = err.to_string();
        assert!(msg.contains("admission reads pool"), "{msg}");
        assert!(msg.contains("identity reads pool"), "{msg}");
        // Granting SELECT on only (zid, pid) satisfies the check on both pools.
        admin
            .batch_execute(&format!(
                "GRANT SELECT (zid, pid) ON topic_agenda_selections TO {role};"
            ))
            .unwrap();
        rt.block_on(make_writer(true).check_can_write()).unwrap();
        drop(rt);
        let _ = admin.batch_execute(&format!(
            "REVOKE ALL PRIVILEGES ON ALL TABLES IN SCHEMA public FROM {role};
             REVOKE ALL PRIVILEGES ON ALL SEQUENCES IN SCHEMA public FROM {role};
             REVOKE ALL PRIVILEGES ON ALL FUNCTIONS IN SCHEMA public FROM {role};
             REVOKE USAGE ON SCHEMA public FROM {role};"
        ));
        drop(admin);
        let mut clean_cfg = db.config.clone();
        clean_cfg.dbname("postgres");
        drop(db);
        if let Ok(mut c) = clean_cfg.connect(postgres::NoTls) {
            let _ = c.batch_execute(&format!("DROP ROLE IF EXISTS {role};"));
        }
    }

    #[test]
    fn admission_hands_back_saved_agenda_by_resolved_pid_and_skips_sql_at_zero() {
        let db = seeded("topical_admission_read");
        // pid=0 has an empty saved agenda row (still hands back); pid=1 has none; pid=2 (xid) has a row.
        db.connect()
            .batch_execute(
                "INSERT INTO topic_agenda_selections(zid, pid, archetypal_selections) VALUES
                   (1, 0, '[]'::jsonb),
                   (1, 2, '[{\"topic_key\":\"t1\"}]'::jsonb);",
            )
            .unwrap();
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let public = rsa.public_key_to_pem().unwrap();
        let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
        let tok_pid0 = mint_member(&key, 1, 0, "2fixture", None);
        let tok_pid1 = mint_member(&key, 2, 1, "2fixture", None);
        let tok_xid2 = mint_member(&key, 3, 2, "2fixture", Some("ext-member-3"));

        let app_on = build_app(&db, &public, true, true, false);
        let rt = runtime();
        rt.block_on(async {
            // 1. pid=0 WITH agenda row (even sending body hint pid=1) -> 502 not-started, 0 rows written.
            let out = crate::dispatch(app_on.clone(), None, vote_req(&tok_pid0, 0, Some(1))).await;
            assert_eq!(out.status, 502);
            assert!(out.headers.iter().any(
                |(k, v)| k.eq_ignore_ascii_case("x-polis-vote-dispatch") && v == "not-started"
            ));
            // 2. pid=1 WITHOUT agenda row (even sending body hint pid=0!) -> 200 written by Rust!
            let out = crate::dispatch(app_on.clone(), None, vote_req(&tok_pid1, 0, Some(0))).await;
            assert_eq!(out.status, 200);
            // 3. External-id member pid=2 WITH agenda row (identity_reads pool) -> 502 not-started!
            let pool = app_on
                .post_votes
                .as_ref()
                .unwrap()
                .identity_reads
                .as_ref()
                .unwrap();
            let before = pool.evidence.snapshot()[0];
            let out = crate::dispatch(app_on.clone(), None, vote_req(&tok_xid2, 0, Some(1))).await;
            assert_eq!(out.status, 502);
            assert!(out.headers.iter().any(
                |(k, v)| k.eq_ignore_ascii_case("x-polis-vote-dispatch") && v == "not-started"
            ));
            assert_eq!(pool.evidence.snapshot()[0], before + 1);
        });
        let stored: Vec<(i32, i32)> = db
            .connect()
            .query("SELECT pid, vote::int4 FROM votes ORDER BY pid", &[])
            .unwrap()
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        assert_eq!(
            stored,
            vec![(1, StorageConvention::CURRENT.encode(VoteChoice::Agree))]
        );

        // Without the agenda the same token and misleading hint must store under pid 2.
        let mut c = db.connect();
        assert_eq!(
            c.execute(
                "DELETE FROM topic_agenda_selections WHERE zid=1 AND pid=2",
                &[]
            )
            .unwrap(),
            1
        );
        let out = rt.block_on(crate::dispatch(
            app_on,
            None,
            vote_req(&tok_xid2, 0, Some(1)),
        ));
        assert_eq!(out.status, 200);
        let choice: i32 = c
            .query_one(
                "SELECT vote::int4 FROM votes WHERE zid=1 AND pid=2 AND tid=0",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(choice, StorageConvention::CURRENT.encode(VoteChoice::Agree));

        // 4. Literal 0 (hand_back=false) skips topic_agenda_selections SQL completely:
        // even under an ACCESS EXCLUSIVE lock on topic_agenda_selections, pid=0 succeeds in Rust!
        let mut lock_conn = db.connect();
        lock_conn
            .batch_execute("BEGIN; LOCK TABLE topic_agenda_selections IN ACCESS EXCLUSIVE MODE;")
            .unwrap();
        let app_zero = build_app(&db, &public, true, false, false);
        rt.block_on(async {
            let out = crate::dispatch(app_zero.clone(), None, vote_req(&tok_pid0, 0, None)).await;
            assert_eq!(out.status, 200);
        });
        lock_conn.batch_execute("ROLLBACK;").unwrap();
    }

    #[test]
    fn literal_zero_keeps_the_vote_and_next_comment_under_short_lock_contention() {
        let db = seeded("topical_zero_locks");
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
        let token = mint_member(&key, 2, 1, "2fixture", None);
        let app = build_app(&db, &rsa.public_key_to_pem().unwrap(), true, false, false);
        let rt = runtime();
        let mut locker = db.connect();
        // Exercise admission and post-commit selection separately. Start counting
        // only once the reader is queued, then release inside the statement cap.
        for (tid, table) in [(0, "conversations"), (1, "comments")] {
            locker
                .batch_execute(&format!(
                    "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
                ))
                .unwrap();
            let task = rt.spawn(crate::dispatch(
                app.clone(),
                None,
                vote_req(&token, tid, None),
            ));
            let start = Instant::now();
            while !locker.query_one(
                "SELECT EXISTS (SELECT FROM pg_locks WHERE relation=$1::text::regclass
                 AND mode='AccessShareLock' AND NOT granted AND pg_backend_pid()=ANY(pg_blocking_pids(pid)))",
                &[&table],
            ).unwrap().get::<_, bool>(0) {
                assert!(start.elapsed() < Duration::from_secs(2), "no reader waiting on {table}");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(40));
            locker.batch_execute("ROLLBACK").unwrap();
            let out = rt.block_on(task).unwrap();
            assert_eq!(out.status, 200);
            let crate::http::Body::Fixed(bytes) = out.body else {
                panic!("expected a vote reply")
            };
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["vote"]["replayed"], false);
            assert_eq!(body["followOn"]["nextComment"], "complete");
            assert_eq!(body["nextComment"]["remaining"], 2 - tid);
            assert_eq!(body["nextComment"]["total"], 3);
            assert!(body["nextComment"]["randomN"].is_number());
        }
    }

    #[test]
    fn locked_topic_agenda_hands_back_promptly_under_concurrent_votes_comments_and_next_comment() {
        let db = seeded("topical_lock_contention");
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let public = rsa.public_key_to_pem().unwrap();
        let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
        let tok_pid1 = mint_member(&key, 2, 1, "2fixture", None);
        let app = build_app(&db, &public, false, true, true);

        // Hold an ACCESS EXCLUSIVE lock on topic_agenda_selections so admission reads reach the 100 ms statement timeout.
        let mut locker = db.connect();
        locker
            .batch_execute("BEGIN; LOCK TABLE topic_agenda_selections IN ACCESS EXCLUSIVE MODE;")
            .unwrap();

        let rt = runtime();
        let (vote_statuses, vote_elapsed, comment_status, next_status) = rt.block_on(async {
            let started = Instant::now();
            let v1 = {
                let app = app.clone();
                let tok = tok_pid1.clone();
                tokio::spawn(async move {
                    let t0 = Instant::now();
                    let out = route::serve(&app, &vote_req(&tok, 0, None)).await;
                    (out.status, t0.elapsed())
                })
            };
            let v2 = {
                let app = app.clone();
                let tok = tok_pid1.clone();
                tokio::spawn(async move {
                    let t0 = Instant::now();
                    let out = route::serve(&app, &vote_req(&tok, 1, None)).await;
                    (out.status, t0.elapsed())
                })
            };
            let c1 = {
                let app = app.clone();
                let tok = tok_pid1.clone();
                tokio::spawn(async move {
                    let req = Request {
                        method: "POST".into(),
                        target: crate::post_comments::PATH.into(),
                        headers: Headers::from_raw([
                            ("host", "localhost"),
                            ("content-type", "application/json"),
                            ("x-forwarded-proto", "https"),
                            ("authorization", tok.as_str()),
                        ]),
                        body: json!({
                            "conversation_id": "2fixture",
                            "txt": "Concurrent statement under agenda lock",
                            "vote": WIRE_AGREE,
                        })
                        .to_string()
                        .into_bytes(),
                    };
                    route::serve(&app, &req).await.status
                })
            };
            let n1 = {
                let app = app.clone();
                tokio::spawn(async move {
                    let req = Request {
                        method: "GET".into(),
                        target: format!("{}?conversation_id=2fixture", crate::next_comment::PATH),
                        headers: Headers::from_raw([
                            ("host", "localhost"),
                            ("x-forwarded-proto", "https"),
                        ]),
                        body: vec![],
                    };
                    route::serve(&app, &req).await.status
                })
            };
            let (s1, d1) = v1.await.unwrap();
            let (s2, d2) = v2.await.unwrap();
            let cs = c1.await.unwrap();
            let ns = n1.await.unwrap();
            assert!(started.elapsed() < Duration::from_secs(1));
            (vec![s1, s2], vec![d1, d2], cs, ns)
        });

        assert_eq!(vote_statuses, vec![502, 502]);
        for elapsed in &vote_elapsed {
            assert!(
                *elapsed < ADMISSION_DEADLINE,
                "vote hand-back exceeded admission deadline: {elapsed:?}"
            );
        }
        assert_eq!(comment_status, 200, "concurrent POST /comments stalled");
        assert_eq!(next_status, 200, "concurrent GET /nextComment stalled");
        let count_locked: i64 = db
            .connect()
            .query_one("SELECT count(*) FROM votes WHERE tid IN (0, 1)", &[])
            .unwrap()
            .get(0);
        assert_eq!(count_locked, 0, "no vote written when admission failed");

        // Release the table lock; next vote stores cleanly.
        locker.batch_execute("ROLLBACK;").unwrap();
        let after = rt.block_on(route::serve(&app, &vote_req(&tok_pid1, 0, None)));
        assert_eq!(after.status, 200);
        let count_after: i64 = db
            .connect()
            .query_one("SELECT count(*) FROM votes WHERE tid IN (0, 1)", &[])
            .unwrap()
            .get(0);
        assert_eq!(count_after, 1);
    }
}
