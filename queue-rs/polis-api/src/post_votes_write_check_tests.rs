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
fn the_check_asks_each_pool_for_what_its_statements_need() {
    let (_listener, connector) = unreachable();
    // The switches off: the three pools the writer always has.
    let off = writer(&connector, false, false, listed(&[]));
    assert_eq!(
        plan(&off),
        vec![
            ("vote append pool", write_check::VOTE.to_vec()),
            ("notification pool", write_check::NOTIFICATIONS.to_vec()),
            ("admission reads pool", write_check::READS.to_vec()),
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
        ("identity reads pool", write_check::IDENTITY_READS.to_vec())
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
    assert_eq!(steps[5], ("commit look pool", vec![]));
    // The statements' own rights, by name: the latest row is locked FOR
    // UPDATE; a first vote's open check is FOR SHARE and its new user takes a
    // number from the sequence.
    for right in [
        Right::Table("votes", "INSERT"),
        Right::Table("votes_latest_unique", "INSERT"),
        Right::Table("votes_latest_unique", "UPDATE"),
        Right::Table("stars", "INSERT"),
    ] {
        assert!(write_check::VOTE.contains(&right), "{right:?}");
    }
    for right in [
        Right::AnyColumn("conversations", "UPDATE"),
        Right::Sequence("users", "uid"),
        Right::Table("users", "INSERT"),
        Right::Table("participants", "INSERT"),
    ] {
        assert!(write_check::FIRST_CONTACT.contains(&right), "{right:?}");
    }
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
    assert!(message.contains("POLIS_API_POST_VOTES=1"), "{message}");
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

const LIVE_ONLY: [&str; 4] = [
    "switches",
    "conversations",
    "startupCheck",
    "handedBackUnlisted",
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
            assert!(body["handedBackUnlisted"].as_u64().is_some(), "{body}");
        }
    }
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
mod database {
    use super::super::database::Database;
    use super::*;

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
        let db = Database::new("write_check_held");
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

        fn connector(&self, db: &Database) -> impl Fn() -> Connector + use<> {
            let mut config = db.config.clone();
            config.user(&self.name).password(PASSWORD);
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

    #[test]
    fn a_login_missing_a_right_is_refused_naming_it_and_no_value() {
        let login;
        {
            let db = Database::new("write_check_missing");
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
                "UPDATE on votes_latest_unique",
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
            let started = runtime().block_on(crate::startup());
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
        let db = Database::new("write_check_startup");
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
            assert!(
                output.status.success(),
                "{expect}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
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
}
