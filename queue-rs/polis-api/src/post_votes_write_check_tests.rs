//! The live writer's startup check (`post_votes::write_check`) and what
//! `/health` says of the live writer: its switches, its conversation list's
//! mode and count, that the check passed, and the votes handed back because
//! their conversation is not listed.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::post_votes::write_check::{self, Right};
use polis_queue_adapter::jobs::transport::Connector;
use std::time::Duration;

/// A login and a password the unreachable database is offered: no message
/// may repeat either, or the address.
const LOGIN: &str = "privatelogin";
const PASSWORD: &str = "private-password-value";

fn keys() -> polis_auth::keys::Keys {
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let private = String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap();
    let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
    polis_auth::keys::Keys::from_environment(|name| match name {
        "JWT_PRIVATE_KEY" => Some(private.clone().into()),
        "JWT_PUBLIC_KEY" => Some(public.clone().into()),
        _ => None,
    })
    .unwrap()
}

/// A live writer whose every pool uses `connector`, with the identity and
/// first-contact switches as asked.
fn writer(
    connector: impl Fn() -> Connector,
    identity: bool,
    first_contact: bool,
    conversations: Conversations,
) -> Writer {
    let keys = keys();
    let verifier = keys.verifier("fixture", "fixture").unwrap();
    Writer {
        slots: Arc::default(),
        wait: false,
        pool: db::Pool::writer(connector(), writer_limits()),
        reads: db::Pool::new(connector(), read_limits()),
        background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        verifier,
        admins: vec![],
        identity_no_write: identity,
        identity_reads: identity.then(|| db::Pool::new(connector(), identity_read_limits())),
        first_contact: first_contact.then(|| FirstContact {
            pool: db::Pool::writer(connector(), first_contact_limits()),
            looks: db::Pool::new(connector(), commit_look_limits()),
            keys: Arc::new(keys),
            issuer: "fixture".into(),
            audience: "fixture".into(),
        }),
        conversations,
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
        hand_back_topic_selections: false,
    }
}

fn listed(codes: &[&str]) -> Conversations {
    Conversations::Listed(codes.iter().map(|code| (*code).to_owned()).collect())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// An address on which nothing answers as a database: a listener that closes
/// every connection it is offered, and the login and password above.
fn unreachable() -> (std::net::TcpListener, impl Fn() -> Connector) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut config = postgres::Config::new();
    config
        .host("127.0.0.1")
        .port(port)
        .user(LOGIN)
        .password(PASSWORD)
        .dbname("postgres")
        .connect_timeout(Duration::from_millis(200));
    (listener, move || Connector::Plain(Box::new(config.clone())))
}

fn plan(writer: &Writer) -> Vec<(&'static str, Vec<Right>)> {
    writer
        .write_check_plan()
        .into_iter()
        .map(|step| (step.pool, step.rights))
        .collect()
}

#[test]
fn only_stored_weights_adds_the_vote_time_to_the_post_commit_reads() {
    let (_listener, connector) = unreachable();
    let live = writer(connector, true, true, listed(&["2example00"]));
    let ordinary = plan(&live);
    let right = Right::Column("math_main", "last_vote_timestamp", "SELECT");
    assert!(ordinary.iter().all(|(_, rights)| !rights.contains(&right)));
    assert!(ordinary[2].1.contains(&Right::Columns(
        "math_main",
        "SELECT",
        "zid,math_env,math_tick,data",
    )));
    let stored = polis_routing_draw::ParamSet::StoredWeights1.to_plain();
    let uniform = polis_routing_draw::ParamSet::Uniform1.to_plain();
    for (switch, rule, expected) in [
        (None, None, false),
        (Some("0"), Some(stored.as_str()), false),
        (Some("1"), Some(uniform.as_str()), false),
        (Some("1"), Some("uniform/1"), false),
        (Some("1"), None, true),
        (Some("1"), Some("stored-weights/1"), true),
        (Some("1"), Some(stored.as_str()), true),
    ] {
        let needed = write_check::needs_vote_time(|name| match name {
            "POLIS_API_POST_VOTES_STORED_WEIGHTS" => switch.map(str::to_owned),
            "POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE" => rule.map(str::to_owned),
            _ => panic!("unexpected setting"),
        });
        let mut wanted = ordinary.clone();
        if expected {
            wanted[2].1.push(right);
        }
        let actual: Vec<_> = live
            .write_check_plan_for(needed)
            .into_iter()
            .map(|step| (step.pool, step.rights))
            .collect();
        assert_eq!(actual, wanted, "{switch:?} {rule:?}");
    }
}

#[test]
fn a_missing_vote_time_right_refuses_only_the_stored_vote_reply() {
    use crate::routing_weights::{deploy, start};
    for (scores, granted, allowed) in [
        (start::tests::single(), true, true),
        (start::tests::single(), false, false),
        (
            start::StoredScores::waiting_with_rule(polis_routing_draw::ParamSet::Uniform1),
            false,
            true,
        ),
    ] {
        let counts = replies::Counts::default();
        let (log, lines) = start::tests::lines();
        assert_eq!(
            deploy::allow_vote_reply(&scores, granted, &counts, log),
            allowed
        );
        let lines = lines.lock().unwrap();
        if allowed {
            assert!(lines.is_empty());
            assert!(counts.refusal().is_none());
        } else {
            let reason = "missing_last_vote_timestamp_select";
            assert_eq!(
                *lines,
                [serde_json::json!({
                    "event": "routing_weights_not_started", "reason": reason
                })]
            );
            assert_eq!(
                js::stringify(&counts.refusal().unwrap()),
                serde_json::json!({"reason": reason}).to_string()
            );
        }
    }
}

#[test]
fn the_check_asks_each_pool_for_what_its_statements_need() {
    let (_listener, connector) = unreachable();
    // The switches off: the three pools the writer always has.
    let off = writer(&connector, false, false, listed(&[]));
    assert_eq!(
        plan(&off),
        vec![
            ("vote append pool", write_check::VOTE.to_vec()),
            ("notification pool", write_check::NOTIFICATIONS.to_vec()),
            (
                "admission reads pool",
                [write_check::READS, write_check::PRIORITIES].concat()
            ),
        ]
    );
    // Each pool in the plan is the writer's own.
    let steps = off.write_check_plan();
    assert!(Arc::ptr_eq(steps[0].connections, &off.pool));
    assert!(Arc::ptr_eq(steps[1].connections, &off.background.pool));
    assert!(Arc::ptr_eq(steps[2].connections, &off.reads));
    // The identity switch adds its reads; first contact adds its own pool
    // (the person, then the vote) and the commit look's, and the notification
    // lane's extended row.
    let identity = writer(&connector, true, false, listed(&[]));
    assert_eq!(
        plan(&identity)[3],
        (
            "identity reads pool",
            [write_check::IDENTITY_READS, write_check::PRIORITIES].concat()
        )
    );
    assert_eq!(plan(&identity).len(), 4);
    let first = writer(&connector, true, true, listed(&[]));
    let steps = plan(&first);
    assert_eq!(steps.len(), 6);
    assert_eq!(
        steps[1].1,
        [write_check::NOTIFICATIONS, write_check::EXTENDED_INFO].concat()
    );
    assert_eq!(
        steps[4],
        (
            "first contact pool",
            [write_check::FIRST_CONTACT, write_check::VOTE].concat()
        )
    );
    assert_eq!(
        steps[5],
        ("commit look pool", write_check::COMMIT_LOOK.to_vec())
    );
    // The pools whose statements write are asked whether they can.
    let writes: Vec<(&str, bool)> = first
        .write_check_plan()
        .iter()
        .map(|step| (step.pool, step.writes))
        .collect();
    assert_eq!(
        writes,
        [
            ("vote append pool", true),
            ("notification pool", true),
            ("admission reads pool", false),
            ("identity reads pool", false),
            ("first contact pool", true),
            ("commit look pool", false),
        ]
    );
    // The statements' own rights, by name: the latest row is locked FOR
    // UPDATE; a first vote's open check is FOR SHARE and its new user takes a
    // number from the sequence.
    for right in [
        Right::Columns(
            "votes",
            "INSERT",
            "pid,zid,tid,vote,weight_x_32767,high_priority",
        ),
        Right::Columns(
            "votes_latest_unique",
            "INSERT",
            "zid,pid,tid,vote,weight_x_32767,modified",
        ),
        Right::AnyColumn("votes_latest_unique", "UPDATE"),
        Right::Columns("stars", "INSERT", "pid,zid,tid,starred,created"),
    ] {
        assert!(write_check::VOTE.contains(&right), "{right:?}");
    }
    for right in [
        Right::AnyColumn("conversations", "UPDATE"),
        Right::Sequence("users", "uid"),
        Right::Columns("users", "INSERT", "created"),
        Right::Columns("participants", "INSERT", "pid,zid,uid,created"),
    ] {
        assert!(write_check::FIRST_CONTACT.contains(&right), "{right:?}");
    }
    // The functions and the rights the statements reach beyond their
    // tables: every vote's `now_as_millis()`, a new user's defaults, the
    // participant-number trigger's count, the transaction's id before COMMIT
    // and the second look; an external id's account and the logging settings.
    let helper = Right::Function("now_as_millis()");
    assert!(write_check::VOTE.contains(&helper));
    assert!(write_check::NOTIFICATIONS.contains(&helper));
    for right in [
        Right::Function("pg_catalog.txid_current()"),
        Right::Function("random_polis_site_id()"),
        Right::Function("random_string(integer)"),
        Right::Column("conversations", "participant_count", "UPDATE"),
    ] {
        assert!(write_check::FIRST_CONTACT.contains(&right), "{right:?}");
    }
    assert_eq!(
        write_check::COMMIT_LOOK,
        [Right::Function("pg_catalog.txid_status(bigint)")]
    );
    let settings = Right::Column("pg_catalog.pg_settings", "setting", "SELECT");
    assert!(write_check::IDENTITY_READS.contains(&Right::Column(
        "oidc_user_mappings",
        "uid",
        "SELECT"
    )));
    assert!(write_check::IDENTITY_READS.contains(&settings));
    assert!(write_check::EXTENDED_INFO.contains(&settings));
}

#[test]
fn an_unreachable_database_stops_the_writer_naming_its_pools_and_no_value() {
    let (listener, connector) = unreachable();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let closer = {
        let (stop, accepted) = (stop.clone(), accepted.clone());
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        accepted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        drop(stream);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        })
    };
    let first = writer(&connector, true, true, listed(&["2fixture"]));
    let error = runtime().block_on(first.check_can_write()).unwrap_err();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    closer.join().unwrap();
    let message = format!("{error:#}");
    // A fixed start that names no setting and no value.
    assert!(
        message.starts_with("vote writer startup check failed: "),
        "{message}"
    );
    assert!(!message.contains("=1"), "{message}");
    assert!(
        message.contains("POLIS_API_POST_VOTES_DATABASE_URL"),
        "{message}"
    );
    for pool in [
        "vote append pool",
        "notification pool",
        "admission reads pool",
        "identity reads pool",
        "first contact pool",
        "commit look pool",
    ] {
        assert!(message.contains(pool), "{pool}: {message}");
    }
    for value in [LOGIN, PASSWORD, "127.0.0.1"] {
        assert!(!message.contains(value), "a value leaked: {message}");
    }
    assert!(
        accepted.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the check must try to connect"
    );
}

/// An address that accepts every connection and never answers on it: a
/// database that has gone silent. The connections stay open until `stop`.
fn silent() -> (
    Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<()>,
    impl Fn() -> Connector,
) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let holder = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut held = vec![];
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => held.push(stream),
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        })
    };
    let mut config = postgres::Config::new();
    config
        .host("127.0.0.1")
        .port(port)
        .user(LOGIN)
        .password(PASSWORD)
        .dbname("postgres");
    (stop, holder, move || {
        Connector::Plain(Box::new(config.clone()))
    })
}

#[test]
fn queued_checkout_expires_without_opening_a_connection() {
    let (listener, connector) = unreachable();
    listener.set_nonblocking(true).unwrap();
    let writer = writer(connector, false, false, listed(&[]));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (release, held) = std::sync::mpsc::channel();
    let (entered, ready) = std::sync::mpsc::channel();
    rt.spawn_blocking(move || {
        entered.send(()).unwrap();
        held.recv().unwrap();
    });
    ready.recv().unwrap();
    let start = std::time::Instant::now();
    let result =
        rt.block_on(writer.check_can_write_until((start + Duration::from_millis(150)).into()));
    release.send(()).unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(write_check::refusal_name(&result.unwrap_err()), "deadline");
    drop(rt);
    assert!(listener.accept().is_err(), "expired checkout connected");
}

#[test]
fn a_silent_database_ends_the_check_at_its_one_deadline() {
    // Six pools, each allowed five seconds to set up a connection: without
    // one bound on the whole check, it would take half a minute.
    assert_eq!(write_check::DEADLINE, Duration::from_secs(20));
    let (stop, holder, connector) = silent();
    let first = writer(&connector, true, true, listed(&["2fixture"]));
    let rt = runtime();
    let started = std::time::Instant::now();
    let error = rt
        .block_on(
            first.check_can_write_until(tokio::time::Instant::now() + Duration::from_millis(400)),
        )
        .unwrap_err();
    let took = started.elapsed();
    let refused = error.downcast_ref::<write_check::Refused>().unwrap();
    assert_eq!(refused.0, vec![write_check::Refusal::Deadline]);
    assert!(took < Duration::from_secs(2), "the check took {took:?}");
    let message = format!("{error:#}");
    assert!(
        message.starts_with("vote writer startup check failed: "),
        "{message}"
    );
    for value in [LOGIN, PASSWORD, "127.0.0.1"] {
        assert!(!message.contains(value), "a value leaked: {message}");
    }
    assert_eq!(write_check::refusal_name(&error), "deadline");
    // The connection the deadline cut is not waited for.
    rt.shutdown_background();
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    holder.join().unwrap();
}

#[test]
fn a_refusal_is_named_by_a_pool_a_right_or_a_setting_and_nothing_else() {
    use write_check::{Refusal, Refused};
    let refused = |refusals: Vec<Refusal>| anyhow::Error::new(Refused(refusals));
    assert_eq!(
        write_check::refusal_name(&refused(vec![
            Refusal::Lacks(
                "vote append pool",
                vec![(Right::Function("now_as_millis()"), true)]
            ),
            Refusal::Unreachable("notification pool"),
        ])),
        "EXECUTE on now_as_millis()"
    );
    assert_eq!(
        write_check::refusal_name(&refused(vec![Refusal::Lacks(
            "first contact pool",
            vec![(
                Right::Columns("stars", "INSERT", "pid,zid,tid,starred,created"),
                false
            )]
        )])),
        "INSERT on stars"
    );
    assert_eq!(
        write_check::refusal_name(&refused(vec![Refusal::NotWritable("vote append pool")])),
        "vote append pool"
    );
    assert_eq!(
        write_check::refusal_name(&refused(vec![Refusal::Unreachable("commit look pool")])),
        "commit look pool"
    );
    let error = anyhow::anyhow!("invalid value containing POLIS_API_ROLE")
        .context(crate::config::Setting("ADMIN_UIDS"));
    assert_eq!(write_check::refusal_name(&error), "ADMIN_UIDS");
}

fn app_with(writer: Option<Writer>) -> Arc<App> {
    let (_listener, connector) = unreachable();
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
    app.post_votes = writer;
    Arc::new(app)
}

fn health_of(app: &App) -> serde_json::Value {
    serde_json::from_str(&js::stringify(&health(app))).unwrap()
}

const LIVE_ONLY: [&str; 9] = [
    "switches",
    "handBackTopicSelections",
    "conversations",
    "startupCheck",
    "handedBackUnlisted",
    "classifyYes",
    "classifyFallback",
    "classifyRefused401",
    "classifyShed",
];

#[test]
fn health_says_what_the_live_writer_runs_and_nothing_more_when_it_is_off() {
    let (_listener, connector) = unreachable();
    // Off: none of the live writer's keys, as before.
    let off = health_of(&app_with(None));
    for key in LIVE_ONLY {
        assert!(off.get(key).is_none(), "{key}: {off}");
    }
    assert_eq!(off["mode"], "off");
    for (identity, first, wait) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
        (true, true, true),
    ] {
        for (conversations, expected) in [
            (listed(&[]), serde_json::json!({"mode": "none", "count": 0})),
            (
                listed(&["2demo1"]),
                serde_json::json!({"mode": "list", "count": 1}),
            ),
            (
                listed(&["2demo1", "7samplecode", "abc"]),
                serde_json::json!({"mode": "list", "count": 3}),
            ),
        ] {
            let mut live = writer(&connector, identity, first, conversations);
            live.wait = wait;
            let body = health_of(&app_with(Some(live)));
            assert_eq!(body["mode"], "live");
            assert_eq!(
                body["switches"],
                serde_json::json!({"identityNoWrite": identity, "firstContact": first, "wait": wait})
            );
            assert_eq!(body["handBackTopicSelections"], false);
            assert_eq!(body["conversations"], expected);
            // The codes are never said.
            for code in ["2demo1", "7samplecode", "abc"] {
                assert!(!body.to_string().contains(code), "{body}");
            }
            // `passed` once a check in this process has passed (the
            // database tests run one), `not run` before.
            assert!(
                matches!(body["startupCheck"].as_str(), Some("passed" | "not run")),
                "{body}"
            );
            for key in [
                "handedBackUnlisted",
                "classifyYes",
                "classifyFallback",
                "classifyRefused401",
                "classifyShed",
            ] {
                assert!(body[key].as_u64().is_some(), "{key}: {body}");
            }
        }
    }
}

#[test]
fn classify_needs_no_database_supports_first_contact_and_marks_write_skew() {
    use sha2::{Digest, Sha256};

    let (_listener, connector) = unreachable();
    let keys = keys();
    let mut w = writer(&connector, true, true, listed(&["2listed"]));
    w.verifier = keys.verifier("fixture", "fixture").unwrap();
    let app = app_with(Some(w));

    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let mint = |uid: i32, pid: u32, code: &str| {
        format!(
            "Bearer {}",
            polis_auth::participant_mint::mint(
                &keys,
                polis_auth::participant_mint::Identity::anonymous(polis_auth::Uid(uid)),
                code,
                polis_auth::Pid(pid),
                "fixture",
                "fixture",
                || now,
            )
            .unwrap()
        )
    };
    let cfg = format!("{:x}", Sha256::digest(b"1\n1\n0\n2listed\n"));
    let envelope = |code: &str, auth: Option<&str>| {
        let body = format!(
            r#"{{"conversation_id":"{code}","tid":3,"vote":{}}}"#,
            crate::votes::WIRE_AGREE
        );
        let mut head = format!(
            "{}{}POST /api/v3/votes HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nX-Forwarded-Proto: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            "0".repeat(32),
            cfg,
            body.len()
        );
        if let Some(auth) = auth {
            head.push_str(&format!("Authorization: {auth}\r\n"));
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(body.as_bytes());
        bytes
    };
    let call_check = |bytes: Vec<u8>| {
        let len = bytes.len().to_string();
        Request {
            method: "POST".into(),
            target: crate::post_votes::classify::CHECK.into(),
            headers: crate::http::Headers::from_raw([
                ("host", "localhost"),
                ("content-length", len.as_str()),
            ]),
            body: bytes,
        }
    };
    let call_write = |bytes: Vec<u8>, writer_gen: Option<&str>| {
        let len = bytes.len().to_string();
        let mut hdrs = vec![
            ("host", "localhost"),
            ("content-length", len.as_str()),
            (
                "content-type",
                crate::post_votes::classify::ENVELOPE_CONTENT_TYPE,
            ),
        ];
        if let Some(g) = writer_gen {
            hdrs.push(("x-polis-vote-writer-gen", g));
        }
        Request {
            method: "POST".into(),
            target: crate::post_votes::PATH.into(),
            headers: crate::http::Headers::from_raw(hdrs),
            body: bytes,
        }
    };
    fn fixed(out: &Outgoing) -> &[u8] {
        match &out.body {
            crate::http::Body::Fixed(bytes) => bytes.as_slice(),
            _ => panic!("expected fixed body"),
        }
    }
    fn has_not_started(out: &Outgoing) -> bool {
        out.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("X-Polis-Vote-Dispatch") && v == "not-started")
    }

    let rt = runtime();
    // 1. Listed member succeeds with an unreachable database (zero SQL) and names generation.
    let listed_env = envelope("2listed", Some(&mint(2, 1, "2listed")));
    let expected_yes = format!("yes-v1 {:x}", Sha256::digest(&listed_env));
    let out = rt.block_on(crate::dispatch(
        app.clone(),
        None,
        call_check(listed_env.clone()),
    ));
    assert_eq!(out.status, 200);
    assert_eq!(fixed(&out), expected_yes.as_bytes());
    let writer_gen = out
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(crate::post_votes::classify::GEN_HEADER))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("classify yes must return writer generation header"));
    assert_eq!(writer_gen.len(), 64);
    assert!(writer_gen.bytes().all(|b| b.is_ascii_hexdigit()));

    // 2. FIRST_CONTACT=1 tokenless listed vote returns 200 yes-v1 (zero SQL).
    let fc_env = envelope("2listed", None);
    let expected_fc = format!("yes-v1 {:x}", Sha256::digest(&fc_env));
    let out = rt.block_on(crate::dispatch(app.clone(), None, call_check(fc_env)));
    assert_eq!(out.status, 200);
    assert_eq!(fixed(&out), expected_fc.as_bytes());

    // 3. Unlisted vote declines with 204 (zero SQL).
    let unlisted_env = envelope("2other", Some(&mint(2, 1, "2other")));
    let out = rt.block_on(crate::dispatch(app.clone(), None, call_check(unlisted_env)));
    assert_eq!(out.status, 204);

    // 4. Write envelope config digest mismatch (list skew) returns marked not-started 502.
    let mut skew_env = listed_env.clone();
    skew_env[32..96].copy_from_slice(&[b'f'; 64]);
    let out = rt.block_on(crate::dispatch(
        app.clone(),
        None,
        call_write(skew_env, Some(&writer_gen)),
    ));
    assert_eq!(out.status, 502);
    assert!(has_not_started(&out));

    // 5. Write envelope generation mismatch (different build/process) returns marked not-started 502.
    let wrong_gen = "a".repeat(64);
    assert_ne!(wrong_gen, writer_gen);
    let out = rt.block_on(crate::dispatch(
        app,
        None,
        call_write(listed_env.clone(), Some(&wrong_gen)),
    ));
    assert_eq!(out.status, 502);
    assert!(has_not_started(&out));

    // 6. Write envelope hitting a current binary with votes disabled returns marked not-started 502.
    let off_app = app_with(None);
    let out = rt.block_on(crate::dispatch(
        off_app,
        None,
        call_write(listed_env, Some(&writer_gen)),
    ));
    assert_eq!(out.status, 502);
    assert!(has_not_started(&out));
}

#[test]
fn an_unlisted_vote_is_counted_apart_as_well_as_handed_back() {
    let (_listener, connector) = unreachable();
    let app = app_with(Some(writer(&connector, false, false, listed(&["other"]))));
    let before = health_of(&app);
    let request = {
        let body = serde_json::json!({
            "conversation_id": "2fixture",
            "tid": 7,
            "vote": crate::votes::WIRE_AGREE,
        })
        .to_string();
        let length = body.len().to_string();
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: crate::http::Headers::from_raw([
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("x-forwarded-proto", "https"),
                ("content-length", length.as_str()),
            ]),
            body: body.into_bytes(),
        }
    };
    let out = runtime().block_on(crate::route::handle(app.clone(), request));
    assert_eq!(out.status, 502);
    let after = health_of(&app);
    // Other tests in this process count too: each count rose by at least one.
    for key in ["handedBackUnlisted", "handedBack"] {
        assert!(
            after[key].as_u64().unwrap() > before[key].as_u64().unwrap(),
            "{key}: {before} {after}"
        );
    }
}

#[cfg(feature = "db-tests")]
pub(super) use database::ordinary_math_login;

#[cfg(feature = "db-tests")]
mod database {
    use super::super::database::Database;
    use super::*;
    use write_check::{Refusal, Refused};

    /// This file's databases: the vote tables, and the account mappings an
    /// external id's account check reads (`IDENTITY_READS`).
    fn database(label: &str) -> Database {
        let db = Database::new(label);
        let mut client = db.connect();
        for migration in [
            include_str!(
                "../../../server/postgres/migrations/000003_add_origin_permanent_cookie_columns.sql"
            ),
            include_str!(
                "../../../server/postgres/migrations/000010_create_oidc_user_mappings.sql"
            ),
        ] {
            client.batch_execute(migration).unwrap();
        }
        db
    }

    /// Every row count a vote or a first contact could change, and where the
    /// user number sequence stands.
    fn written(db: &Database) -> Vec<i64> {
        let mut c = db.connect();
        let mut counts: Vec<i64> = vec![];
        for table in [
            "votes",
            "votes_latest_unique",
            "stars",
            "users",
            "participants",
            "participants_extended",
            "event_ptpt_no_more_comments",
            "xids",
        ] {
            // A table a test has dropped counts as -1.
            let exists: bool = c
                .query_one("select to_regclass($1) is not null", &[&table])
                .unwrap()
                .get(0);
            counts.push(if exists {
                c.query_one(&format!("select count(*) from {table}"), &[])
                    .unwrap()
                    .get(0)
            } else {
                -1
            });
        }
        let sequence: String = c
            .query_one("select pg_get_serial_sequence('users','uid')", &[])
            .unwrap()
            .get(0);
        let row = c
            .query_one(
                &format!("select last_value, is_called::int::int8 from {sequence}"),
                &[],
            )
            .unwrap();
        counts.extend([row.get::<_, i64>(0), row.get::<_, i64>(1)]);
        counts
    }

    #[test]
    fn a_login_with_every_right_passes_and_writes_nothing() {
        let db = database("write_check_held");
        let before = written(&db);
        let connector = || Connector::Plain(Box::new(db.config.clone()));
        let rt = runtime();
        for (identity, first) in [(false, false), (true, false), (true, true)] {
            let live = writer(connector, identity, first, Conversations::of(&["2fixture"]));
            rt.block_on(live.check_can_write()).unwrap();
        }
        assert!(write_check::PASSED.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(written(&db), before, "the check wrote something");
        // Nothing it asked holds a lock afterwards.
        let held: i64 = db
            .connect()
            .query_one(
                "select count(*) from pg_locks l join pg_stat_activity a on a.pid = l.pid
                 where a.datname = current_database() and a.pid <> pg_backend_pid()
                   and l.locktype in ('relation', 'advisory', 'tuple', 'transactionid')",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(held, 0);
    }

    /// A login of its own on the test cluster, dropped at the end.
    struct Login {
        name: String,
    }

    impl Login {
        fn new(db: &Database, label: &str) -> Self {
            let name = format!("vote_check_{label}_{}", std::process::id());
            let mut c = db.connect();
            c.batch_execute(&format!(
                "CREATE ROLE {name} LOGIN PASSWORD '{PASSWORD}';
                 GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO {name};
                 GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {name};"
            ))
            .unwrap();
            Self { name }
        }

        fn config(&self, db: &Database) -> postgres::Config {
            let mut config = db.config.clone();
            config.user(&self.name).password(PASSWORD);
            config
        }

        fn connector(&self, db: &Database) -> impl Fn() -> Connector + use<> {
            let config = self.config(db);
            move || Connector::Plain(Box::new(config.clone()))
        }
    }

    impl Drop for Login {
        fn drop(&mut self) {
            let url = std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap();
            let mut admin = postgres::Client::connect(&url, postgres::NoTls).unwrap();
            // Its database, and the rights in it, are gone by now.
            let _ = admin.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.name));
        }
    }

    // Declare the returned login before the database so the database and
    // its grants are gone when the login is dropped.
    pub(in crate::post_votes::tests) fn ordinary_math_login(
        db: &Database,
        label: &str,
    ) -> (impl Drop + use<>, postgres::Config) {
        let login = Login::new(db, label);
        db.connect()
            .batch_execute(&format!(
                "REVOKE SELECT ON math_main FROM {0};
                 GRANT SELECT (zid,math_env,math_tick,data) ON math_main TO {0}",
                login.name
            ))
            .unwrap();
        let config = login.config(db);
        (login, config)
    }

    #[test]
    fn the_writer_serves_ordinary_choices_until_its_login_can_read_vote_time() {
        use super::super::stored_reply::fixtures::{CODE, UNIT, admitted, fixture, member};
        use crate::routing_weights::{deploy, start};

        let login;
        let (db, keys, token) = fixture("stored_right");
        let config;
        (login, config) = ordinary_math_login(&db, "stored_right");
        let live = writer(
            || Connector::Plain(Box::new(config.clone())),
            false,
            false,
            listed(&[CODE]),
        );
        let rt = runtime();
        let check = || {
            rt.block_on(
                live.check_rights_until(tokio::time::Instant::now() + write_check::DEADLINE, true),
            )
        };
        let scores = start::tests::single();
        let allowed = || {
            let counts = replies::Counts::default();
            let (log, _) = start::tests::lines();
            let on = deploy::allow_vote_reply(&scores, check().unwrap(), &counts, log);
            (on.then_some(scores.as_ref()), counts.refusal())
        };
        let (selection, refusal) = allowed();
        assert!(selection.is_none());
        assert_eq!(
            js::stringify(&refusal.unwrap()),
            r#"{"reason":"missing_last_vote_timestamp_select"}"#
        );
        let mut c = config.connect(postgres::NoTls).unwrap();
        let identity = member(&keys, &token);
        let a = admitted(&mut c, &identity, selection);
        assert!(a.stored_plan.is_none());
        let vote = append(
            &mut c,
            &a,
            &ParsedFields {
                tid: 1.,
                ..super::super::database::fields(VoteChoice::Pass)
            },
        )
        .unwrap();
        assert!(!vote.replayed);
        let (reply, draw) = complete_reply(&mut c, &a, "test", UNIT, None).unwrap();
        assert_eq!(draw, None);
        assert!(reply.next_comment.is_some());
        let off = admitted(&mut c, &identity, None);
        let ordinary = complete(&mut c, &off, "test", UNIT, None).unwrap();
        assert_eq!(
            serde_json::to_vec(&reply).unwrap(),
            serde_json::to_vec(&ordinary).unwrap()
        );

        let name = config.get_user().unwrap();
        db.connect()
            .batch_execute(&format!(
                "GRANT SELECT (last_vote_timestamp) ON math_main TO {name}"
            ))
            .unwrap();
        let (selection, refusal) = allowed();
        assert!(refusal.is_none());
        let a = admitted(&mut c, &identity, selection);
        let (_, draw) = complete_reply(&mut c, &a, "test", UNIT, None).unwrap();
        assert_eq!(draw, Some(Draw::Stored));

        // A missing ordinary right on that same pool must still stop startup.
        db.connect()
            .batch_execute(&format!(
                "REVOKE SELECT (last_vote_timestamp, data) ON math_main FROM {name}"
            ))
            .unwrap();
        assert_eq!(
            write_check::refusal_name(&check().unwrap_err()),
            "SELECT on math_main"
        );
        drop(c);
        drop(live);
        drop(db);
        drop(login);
    }

    #[test]
    fn a_login_missing_a_right_is_refused_naming_it_and_no_value() {
        let login;
        {
            let db = database("write_check_missing");
            login = Login::new(&db, "missing");
            db.connect()
                .batch_execute(&format!(
                    "REVOKE INSERT ON votes FROM {0};
                     REVOKE UPDATE ON votes_latest_unique FROM {0};
                     DROP TABLE stars CASCADE;",
                    login.name
                ))
                .unwrap();
            let before = written(&db);
            let live = writer(
                login.connector(&db),
                true,
                true,
                Conversations::of(&["2fixture"]),
            );
            let error = runtime().block_on(live.check_can_write()).unwrap_err();
            let message = format!("{error:#}");
            for named in [
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "vote append pool",
                "first contact pool",
                "INSERT on votes",
                "UPDATE on a column of votes_latest_unique",
                "INSERT on stars (it does not exist)",
            ] {
                assert!(message.contains(named), "{named}: {message}");
            }
            // The pools whose statements need none of those are not named.
            for fine in [
                "notification pool",
                "admission reads pool",
                "identity reads pool",
                "commit look pool",
            ] {
                assert!(!message.contains(fine), "{fine}: {message}");
            }
            for value in [login.name.as_str(), PASSWORD] {
                assert!(!message.contains(value), "a value leaked: {message}");
            }
            assert_eq!(written(&db), before);
            drop(live);
        }
        drop(login);
    }

    /// `startup` itself, in a process of its own: the live writer whose login
    /// cannot insert a vote stops it, naming the right; with every right it
    /// starts and `/health` says the check passed. Before the check existed,
    /// both started.
    #[test]
    fn startup_refuses_a_writer_whose_login_cannot_write_a_vote() {
        const CHILD: &str = "POLIS_VOTE_WRITE_CHECK_STARTUP_TEST";
        if let Ok(expect) = std::env::var(CHILD) {
            let started = runtime().block_on(crate::startup(None));
            match expect.as_str() {
                "refused" => {
                    let message = format!("{:#}", started.err().expect("startup must refuse"));
                    assert!(message.contains("INSERT on votes"), "{message}");
                    assert!(!message.contains(PASSWORD), "{message}");
                }
                "started" => {
                    let startup = started.unwrap();
                    let body = health_of(&startup.app);
                    assert_eq!(body["startupCheck"], "passed", "{body}");
                    assert_eq!(body["conversations"]["mode"], "list", "{body}");
                    assert_eq!(body["conversations"]["count"], 1, "{body}");
                }
                other => panic!("unknown case {other}"),
            }
            return;
        }
        let db = database("write_check_startup");
        // `startup` also loads the participant revocation snapshot, from the
        // table the stop tests give it.
        db.connect()
            .batch_execute(
                "CREATE TABLE treevite_login_codes(zid integer, pid integer, revoked boolean)",
            )
            .unwrap();
        let login = Login::new(&db, "startup");
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
        let url = |user: Option<&str>| {
            let mut url =
                url::Url::parse(&std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap()).unwrap();
            url.set_path(&format!("/{}", db.config.get_dbname().unwrap()));
            if let Some(user) = user {
                url.set_username(user).unwrap();
                url.set_password(Some(PASSWORD)).unwrap();
            }
            url.to_string()
        };
        let run = |writer_url: String, expect: &str| {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "post_votes::tests::write_check::database::startup_refuses_a_writer_whose_login_cannot_write_a_vote",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, expect)
                .envs([
                    ("POLIS_API_DB_TRANSPORT", "loopback"),
                    ("POLIS_API_LISTEN", "127.0.0.1:0"),
                    ("MATH_ENV", "test"),
                    ("NODE_ENV", "production"),
                    ("TZ", "UTC"),
                    ("POLIS_API_POST_VOTES", "1"),
                    ("POLIS_API_POST_VOTES_CONVERSATIONS", "2fixture"),
                    ("TOPICAL_COMMENT_RATIO", "0"),
                    ("SHOULD_USE_TRANSLATION_API", "false"),
                    ("POLIS_JWT_ISSUER", "fixture"),
                    ("POLIS_JWT_AUDIENCE", "fixture"),
                ])
                .env("JWT_PUBLIC_KEY", &public)
                .env("POLIS_API_DATABASE_URL", url(None))
                .env("DATABASE_URL", url(None))
                .env("POLIS_API_POST_VOTES_DATABASE_URL", writer_url)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "startup child failed");
            assert!(
                stdout
                    .lines()
                    .any(|line| line.starts_with("test result: ok. 1 passed;")),
                "startup child did not report one passing test"
            );
        };
        run(url(Some(&login.name)), "started");
        db.connect()
            .batch_execute(&format!("REVOKE INSERT ON votes FROM {}", login.name))
            .unwrap();
        run(url(Some(&login.name)), "refused");
        drop(db);
        drop(login);
    }

    /// The pools whose statements write, and only those, name what they lack.
    fn lacking_pools(error: &anyhow::Error) -> Vec<&'static str> {
        error
            .downcast_ref::<Refused>()
            .unwrap()
            .0
            .iter()
            .map(|refusal| match refusal {
                Refusal::Lacks(pool, missing) => {
                    assert_eq!(missing, &vec![(Right::Function("now_as_millis()"), true)]);
                    *pool
                }
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// Every table right the plan lists, and no EXECUTE on `now_as_millis()`,
    /// which every vote calls: refused at startup, naming the right on each
    /// pool whose statements call it. Before the check asked for functions a
    /// vote calls, this login passed and every vote it took failed.
    #[test]
    fn a_login_without_execute_on_the_vote_helper_is_refused_and_writes_nothing() {
        let login;
        {
            let db = database("write_check_helper");
            login = Login::new(&db, "helper");
            db.connect()
                .batch_execute("REVOKE EXECUTE ON FUNCTION now_as_millis() FROM PUBLIC")
                .unwrap();
            let before = written(&db);
            let live = writer(
                login.connector(&db),
                true,
                true,
                Conversations::of(&["2fixture"]),
            );
            let error = runtime().block_on(live.check_can_write()).unwrap_err();
            let message = format!("{error:#}");
            assert_eq!(
                lacking_pools(&error),
                [
                    "vote append pool",
                    "notification pool",
                    "first contact pool"
                ],
                "{message}"
            );
            assert_eq!(
                write_check::refusal_name(&error),
                "EXECUTE on now_as_millis()"
            );
            assert!(
                message.starts_with("vote writer startup check failed: "),
                "{message}"
            );
            for value in [login.name.as_str(), PASSWORD] {
                assert!(!message.contains(value), "a value leaked: {message}");
            }
            // What a vote would have met: the login cannot call it.
            let denied = login
                .config(&db)
                .connect(postgres::NoTls)
                .unwrap()
                .query_one("select now_as_millis()", &[])
                .unwrap_err();
            assert_eq!(
                denied.code(),
                Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
            );
            assert_eq!(written(&db), before, "the check wrote something");
            drop(live);
        }
        drop(login);
    }

    /// A pool whose statements write, on sessions whose default transaction
    /// mode is read-only (the read pools' session setup): refused, naming
    /// each such pool; the pools that only read pass.
    #[test]
    fn a_read_only_session_in_a_pool_that_writes_is_refused_and_writes_nothing() {
        let db = database("write_check_read_only");
        let before = written(&db);
        let connector = || Connector::Plain(Box::new(db.config.clone()));
        let mut live = writer(connector, true, true, Conversations::of(&["2fixture"]));
        live.pool = db::Pool::new(connector(), writer_limits());
        live.background = NotificationPool::new(db::Pool::new(connector(), writer_limits()));
        live.first_contact.as_mut().unwrap().pool =
            db::Pool::new(connector(), first_contact_limits());
        let error = runtime().block_on(live.check_can_write()).unwrap_err();
        let message = format!("{error:#}");
        assert_eq!(
            error.downcast_ref::<Refused>().unwrap().0,
            vec![
                Refusal::NotWritable("vote append pool"),
                Refusal::NotWritable("notification pool"),
                Refusal::NotWritable("first contact pool"),
            ],
            "{message}"
        );
        assert!(
            message.contains("is on a database in recovery, or its transactions are read-only"),
            "{message}"
        );
        assert_eq!(write_check::refusal_name(&error), "vote append pool");
        assert_eq!(written(&db), before, "the check wrote something");
        drop(live);
    }

    /// A hot standby of the test database, with the writer's login and every
    /// right replicated to it: its sessions accept the writer's session setup
    /// and answer the rights query, and every transaction on them is
    /// read-only. Refused, naming each pool whose statements write.
    #[test]
    #[ignore = "needs a hot standby of the test database in POLIS_API_TEST_STANDBY_DATABASE_URL"]
    fn a_hot_standby_is_refused_and_writes_nothing() {
        let standby: postgres::Config = std::env::var("POLIS_API_TEST_STANDBY_DATABASE_URL")
            .expect("POLIS_API_TEST_STANDBY_DATABASE_URL names a hot standby of the test database")
            .parse()
            .unwrap();
        let login;
        {
            let db = database("write_check_standby");
            login = Login::new(&db, "standby");
            let before = written(&db);
            let mut config = standby.clone();
            config
                .dbname(db.config.get_dbname().unwrap())
                .user(&login.name)
                .password(PASSWORD)
                .connect_timeout(Duration::from_secs(2));
            // The standby has replayed the database, the login and its rights.
            let replayed = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                let ready = config.connect(postgres::NoTls).ok().and_then(|mut c| {
                    c.query_one(
                        "select pg_is_in_recovery() and has_table_privilege('votes', 'INSERT')
                         and to_regclass('oidc_user_mappings') is not null",
                        &[],
                    )
                    .ok()
                    .map(|row| row.get::<_, bool>(0))
                });
                if ready == Some(true) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < replayed,
                    "the standby never replayed"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
            let live = writer(
                move || Connector::Plain(Box::new(config.clone())),
                true,
                true,
                Conversations::of(&["2fixture"]),
            );
            let error = runtime().block_on(live.check_can_write()).unwrap_err();
            let message = format!("{error:#}");
            assert_eq!(
                error.downcast_ref::<Refused>().unwrap().0,
                vec![
                    Refusal::NotWritable("vote append pool"),
                    Refusal::NotWritable("notification pool"),
                    Refusal::NotWritable("first contact pool"),
                ],
                "{message}"
            );
            assert_eq!(written(&db), before, "the check wrote something");
            drop(live);
        }
        drop(login);
    }
}
