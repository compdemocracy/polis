//! The live writer's conversation list (`POLIS_API_POST_VOTES_CONVERSATIONS`):
//! what it answers, what stops startup, and that a vote it does not answer is
//! handed back before its token is read or any connection is taken.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::http::Headers;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use polis_queue_adapter::jobs::transport::Connector;
use std::{
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

/// A value a malformed list carries in these tests: no message may repeat it.
const PRIVATE: &str = "privatecode";

/// The word an earlier draft of the list read as every conversation. It is a
/// spelling Node can look up as a conversation code, so the list takes no such
/// word: it stops startup like any value that is not a list of codes.
const RESERVED: &str = "all-conversations";

fn listed(codes: &[&str]) -> Conversations {
    Conversations::Listed(codes.iter().map(|code| (*code).to_owned()).collect())
}

#[test]
fn an_absent_or_empty_list_answers_no_conversation() {
    for value in [None, Some("")] {
        let conversations = Conversations::parse(value).unwrap();
        assert_eq!(conversations, listed(&[]), "{value:?}");
        for code in ["2fixture", "a", ""] {
            assert!(!conversations.answers(code), "{value:?} {code}");
        }
    }
}

#[test]
fn a_list_answers_exactly_its_codes() {
    let conversations = Conversations::parse(Some("2fixture,abc123")).unwrap();
    assert_eq!(conversations, listed(&["2fixture", "abc123"]));
    assert!(conversations.answers("2fixture"));
    assert!(conversations.answers("abc123"));
    // Another spelling, a longer or shorter code, or a code the list does
    // not name is not answered.
    for code in ["2FIXTURE", "2fixture2", "2fixtur", "abc", "", RESERVED] {
        assert!(!conversations.answers(code), "{code}");
    }
    let longest = "a".repeat(CONVERSATION_CODE_MAX);
    assert!(
        Conversations::parse(Some(&longest))
            .unwrap()
            .answers(&longest)
    );
}

#[test]
fn no_value_answers_every_conversation() {
    // The reserved spelling is refused at startup, naming the setting.
    let error =
        Conversations::parse(Some(RESERVED)).expect_err("the reserved spelling must stop startup");
    assert!(format!("{error:#}").contains(CONVERSATIONS_SETTING));
    // Words that could be read as everybody are codes like any other, and
    // answer only a conversation of that code.
    for word in ["all", "everybody", "ALL", "true", "1", "allconversations"] {
        let conversations = Conversations::parse(Some(word)).unwrap();
        assert_eq!(conversations, listed(&[word]), "{word}");
        assert!(!conversations.answers("2fixture"), "{word}");
    }
}

#[test]
fn a_malformed_list_is_refused_naming_the_setting_and_never_its_value() {
    let long = PRIVATE.repeat(10);
    let malformed = [
        " ".to_owned(),
        ",".to_owned(),
        format!("{PRIVATE},"),
        format!(",{PRIVATE}"),
        format!("{PRIVATE},,2fixture"),
        format!("{PRIVATE} "),
        format!(" {PRIVATE}"),
        format!("{PRIVATE}, 2fixture"),
        format!("{PRIVATE};2fixture"),
        format!("{PRIVATE}-x"),
        format!("{PRIVATE}é"),
        format!("{PRIVATE},{PRIVATE}"),
        long.clone() + &long,
        RESERVED.to_owned(),
        format!("{PRIVATE},{RESERVED}"),
        format!("{RESERVED},{RESERVED}"),
        format!("{RESERVED} "),
        RESERVED.to_uppercase(),
        "*".to_owned(),
    ];
    for value in malformed {
        let error = Conversations::parse(Some(&value))
            .err()
            .unwrap_or_else(|| panic!("must be refused: {value:?}"));
        let message = format!("{error:#}");
        assert!(message.contains(CONVERSATIONS_SETTING), "{message}");
        assert!(!message.contains(PRIVATE), "the value leaked: {message}");
    }
}

/// The environment a live writer starts with in these tests: a database no
/// test connects to and a participant key of its own.
fn writer_environment(child: &mut std::process::Command, key: &std::path::Path) {
    child
        .env_clear()
        .env("TOPICAL_COMMENT_RATIO", "0")
        .env("SHOULD_USE_TRANSLATION_API", "false")
        .env(
            "POLIS_API_POST_VOTES_DATABASE_URL",
            "postgres://postgres@127.0.0.1:9/postgres",
        )
        .env("POLIS_API_DB_TRANSPORT", "loopback")
        .env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", key)
        .env("POLIS_JWT_ISSUER", "fixture")
        .env("POLIS_JWT_AUDIENCE", "fixture");
}

#[test]
fn the_list_is_read_only_by_the_live_writer_and_a_malformed_one_stops_startup() {
    const CHILD: &str = "POLIS_VOTE_CONVERSATIONS_STARTUP_TEST";
    if let Ok(expect) = std::env::var(CHILD) {
        let main = || configure(crate::shadow::Role::Main, None);
        match expect.as_str() {
            "refused" => {
                let error = main().err().expect("a malformed list must stop startup");
                let message = format!("{error:#}");
                assert!(message.contains(CONVERSATIONS_SETTING), "{message}");
                assert!(!message.contains(PRIVATE), "the value leaked: {message}");
            }
            "none" | "listed" => {
                let Configured::Live(writer) = main().unwrap() else {
                    panic!("the live writer must start");
                };
                let expected = match expect.as_str() {
                    "none" => listed(&[]),
                    _ => listed(&["2fixture", "abc123"]),
                };
                assert_eq!(writer.conversations, expected);
            }
            "off" => assert!(matches!(main().unwrap(), Configured::Off)),
            "observe" => assert!(matches!(
                configure(crate::shadow::Role::Shadow, None).unwrap(),
                Configured::Observe(_)
            )),
            other => panic!("unknown case {other}"),
        }
        return;
    }
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let dir =
        std::env::temp_dir().join(format!("vote-conversations-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("public.pem");
    std::fs::write(&key, rsa.public_key_to_pem().unwrap()).unwrap();
    let malformed = format!("{PRIVATE},,2fixture");
    let not_unicode = {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(b"privatecode\xff").to_owned()
    };
    // (POLIS_API_POST_VOTES, the list, what startup does)
    let cases: [(Option<&str>, Option<std::ffi::OsString>, &str); 10] = [
        (Some("1"), None, "none"),
        (Some("1"), Some("".into()), "none"),
        (Some("1"), Some("2fixture,abc123".into()), "listed"),
        (Some("1"), Some(RESERVED.into()), "refused"),
        (Some("1"), Some(malformed.clone().into()), "refused"),
        (Some("1"), Some(not_unicode), "refused"),
        // With the writer off, or in observe mode, the list is never read.
        (None, Some(malformed.clone().into()), "off"),
        (Some("0"), Some(malformed.clone().into()), "off"),
        (Some(""), Some(malformed.clone().into()), "off"),
        (Some("observe"), Some(malformed.clone().into()), "observe"),
    ];
    for (switch, list, expect) in cases {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args([
            "--exact",
            "post_votes::tests::conversations::the_list_is_read_only_by_the_live_writer_and_a_malformed_one_stops_startup",
            "--nocapture",
        ]);
        writer_environment(&mut child, &key);
        child.env(CHILD, expect);
        if let Some(switch) = switch {
            child.env("POLIS_API_POST_VOTES", switch);
        }
        if let Some(list) = &list {
            child.env(CONVERSATIONS_SETTING, list);
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "switch={switch:?} expect={expect}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A database address that answers nothing: every connection it is offered
/// is counted and closed at once, so a pool that tries to connect fails fast
/// and the attempt is seen.
struct Listener {
    port: u16,
    accepted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listener {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (accepted, stop) = (accepted.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            accepted.fetch_add(1, Ordering::SeqCst);
                            drop(stream);
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(1)),
                    }
                }
            })
        };
        Self {
            port,
            accepted,
            stop,
            thread: Some(thread),
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

/// An app whose live writer answers `conversations`, its every pool on
/// `listener`, and a member token for the fixture conversation.
fn app(listener: &Listener, conversations: Conversations) -> (Arc<App>, String) {
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let public = rsa.public_key_to_pem().unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let token = encode(
        &Header::new(Algorithm::RS256),
        &serde_json::json!({
            "uid":1,"pid":0,"conversation_id":"2fixture","sub":"anon:1",
            "iss":"fixture","aud":"fixture","exp":now+3600,"iat":now,
            "anonymous_participant":true
        }),
        &key,
    )
    .unwrap();
    let mut database = postgres::Config::new();
    database
        .host("127.0.0.1")
        .port(listener.port)
        .user("postgres")
        .dbname("postgres")
        .connect_timeout(Duration::from_millis(200));
    let connector = || Connector::Plain(Box::new(database.clone()));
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
    app.post_votes = Some(Writer {
        slots: Arc::default(),
        wait: false,
        pool: db::Pool::writer(connector(), writer_limits()),
        reads: db::Pool::new(connector(), read_limits()),
        background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        verifier: participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
        admins: vec![],
        identity_no_write: false,
        identity_reads: None,
        first_contact: None,
        conversations,
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
        hand_back_topic_selections: false,
    });
    (Arc::new(app), token)
}

/// A vote for the fixture conversation, as nginx forwards one; `token` None
/// sends none.
fn vote(token: Option<&str>) -> Request {
    let mut request = req(&serde_json::json!({
        "conversation_id": "2fixture",
        "tid": 7,
        "vote": crate::votes::WIRE_AGREE,
    })
    .to_string());
    let bearer = token.map(|token| format!("Bearer {token}"));
    let mut headers = vec![
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(bearer) = &bearer {
        headers.push(("authorization", bearer));
    }
    let length = request.body.len().to_string();
    headers.push(("content-length", &length));
    request.headers = Headers::from_raw(headers);
    request
}

/// The answer and the one access line `route::handle` printed for it.
async fn handled(app: &Arc<App>, request: Request) -> (Outgoing, serde_json::Value) {
    let (out, lines) =
        crate::route::db_connect_tests::access_lines(crate::route::handle(app.clone(), request))
            .await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    (out, serde_json::from_str(&lines[0]).unwrap())
}

fn assert_marked_handback(out: &Outgoing) {
    assert_eq!(out.status, 502);
    assert!(
        out.headers.iter().any(
            |(name, value)| name.eq_ignore_ascii_case("x-polis-vote-dispatch")
                && value == "not-started"
        ),
        "an unlisted vote is handed back marked, so nginx gives it to Node"
    );
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn an_unlisted_vote_is_handed_back_before_its_token_or_any_connection() {
    let listener = Listener::new();
    for conversations in [listed(&[]), listed(&["other"]), listed(&["2FIXTURE"])] {
        let (app, token) = app(&listener, conversations.clone());
        runtime().block_on(async {
            // A valid member token, a token that is not one, and none: the
            // list is read first, so each is handed back for the same reason.
            for token in [Some(token.as_str()), Some("invalid"), None] {
                let (out, line) = handled(&app, vote(token)).await;
                assert_marked_handback(&out);
                assert_eq!(line["handback"], UNLISTED, "{conversations:?} {token:?}");
                assert_eq!(line["db_connect"]["count"], 0, "{line}");
                assert_eq!(line["http"]["status_code"], 502);
            }
        });
        assert_eq!(
            listener.accepted(),
            0,
            "an unlisted vote opened a connection: {conversations:?}"
        );
    }
}

#[test]
fn a_listed_conversation_vote_goes_on_to_admission() {
    for conversations in [listed(&["2fixture"]), listed(&["abc", "2fixture"])] {
        let listener = Listener::new();
        let (app, token) = app(&listener, conversations.clone());
        runtime().block_on(async {
            let (out, line) = handled(&app, vote(Some(&token))).await;
            // No database answers here: admission cannot read, and the vote is
            // handed back as before the list existed, for that reason.
            assert_marked_handback(&out);
            assert!(line.get("handback").is_none(), "{line}");
        });
        assert!(
            listener.accepted() > 0,
            "a listed vote must reach admission's pool: {conversations:?}"
        );
    }
}

/// What an unlisted vote costs in this process: the route prelude and the
/// handler, measured around `route::handle` (the access line included). The
/// hop to Node is nginx's. Printed for the record; the only bound asserted is
/// the admission deadline the writer already holds every vote to.
#[test]
fn an_unlisted_vote_costs_the_handler_no_database_time() {
    const VOTES: usize = 2000;
    let listener = Listener::new();
    let (app, token) = app(&listener, listed(&["other"]));
    let mut took = runtime().block_on(async {
        let mut took = Vec::with_capacity(VOTES);
        for _ in 0..VOTES {
            let request = vote(Some(&token));
            let started = std::time::Instant::now();
            let (out, _) = handled(&app, request).await;
            took.push(started.elapsed());
            assert_marked_handback(&out);
        }
        took
    });
    assert_eq!(listener.accepted(), 0);
    took.sort_unstable();
    let at = |q: f64| took[((VOTES as f64 * q) as usize).min(VOTES - 1)];
    let message = format!(
        "unlisted vote handler time: votes={VOTES}; p50_us={}; p99_us={}; max_us={}\n",
        at(0.50).as_micros(),
        at(0.99).as_micros(),
        took[VOTES - 1].as_micros()
    );
    std::io::Write::write_all(&mut std::io::stdout(), message.as_bytes()).unwrap();
    assert!(took[VOTES - 1] < ADMISSION_DEADLINE, "{message}");
}
