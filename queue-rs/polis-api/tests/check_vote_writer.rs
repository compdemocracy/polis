//! `polis-api --check-vote-writer`: with the settings the process would start
//! with, whether the main role's live vote writer would start. It prints one
//! line, `vote writer check: off`, `vote writer check: ok` or `vote writer
//! check: refused: <name>` (a pool, a setting's name, a right, or
//! `deadline`), exits 0, 0 or 3, binds no listener, writes nothing, and ends
//! within one deadline. Each test runs the real binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

/// Values the settings carry that no line may ever print.
const LOGIN: &str = "sentinellogin";
const PASSWORD: &str = "sentinel-password-value";
const CODE: &str = "7sentinelcode";

/// The check's own deadline, and the watchdog past which a run is a failure.
const DEADLINE: Duration = Duration::from_secs(20);
const WATCHDOG: Duration = Duration::from_secs(40);

struct Ran {
    status: Option<i32>,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// The real binary with `--check-vote-writer` and exactly `settings`.
fn check(settings: &[(&str, String)]) -> Ran {
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_polis-api"))
        .arg("--check-vote-writer")
        .env_clear()
        .envs(settings.iter().map(|(k, v)| (*k, v.as_str())))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > WATCHDOG {
            let _ = child.kill();
            panic!("the check did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let took = started.elapsed();
    let output = child.wait_with_output().unwrap();
    let ran = Ran {
        status: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
        took,
    };
    for value in [LOGIN, PASSWORD, CODE] {
        assert!(
            !ran.stdout.contains(value) && !ran.stderr.contains(value),
            "a value was printed: {} {}",
            ran.stdout,
            ran.stderr
        );
    }
    ran
}

/// Exactly one line on standard output, and the exit status.
fn answered(ran: &Ran, line: &str, status: i32) {
    assert_eq!(ran.stdout, format!("{line}\n"), "{}", ran.stderr);
    assert_eq!(ran.status, Some(status), "{}", ran.stderr);
}

/// A participant key pair, as PEM.
fn key_pair() -> (String, String) {
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    (
        String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap(),
        String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap(),
    )
}

/// A loopback port with nothing listening on it.
fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn url(port: u16, database: &str) -> String {
    format!("postgres://{LOGIN}:{PASSWORD}@127.0.0.1:{port}/{database}")
}

/// What the live writer needs, on `writer_url`, with its switches off.
fn writer(writer_url: &str, public: &str) -> Vec<(&'static str, String)> {
    let unreachable = url(closed_port(), "main");
    vec![
        ("TZ", "UTC".into()),
        ("NODE_ENV", "production".into()),
        ("MATH_ENV", "test".into()),
        ("POLIS_API_DB_TRANSPORT", "loopback".into()),
        // The process's other databases answer nothing: the check never
        // touches them (a start would, for the revocation snapshot).
        ("POLIS_API_DATABASE_URL", unreachable.clone()),
        ("DATABASE_URL", unreachable.clone()),
        ("POLIS_API_REVOCATION_DATABASE_URL", unreachable),
        ("POLIS_API_POST_VOTES", "1".into()),
        (
            "POLIS_API_POST_VOTES_CONVERSATIONS",
            format!("2fixture,{CODE}"),
        ),
        ("TOPICAL_COMMENT_RATIO", "0".into()),
        ("SHOULD_USE_TRANSLATION_API", "false".into()),
        ("POLIS_JWT_ISSUER", "fixture".into()),
        ("POLIS_JWT_AUDIENCE", "fixture".into()),
        ("JWT_PUBLIC_KEY", public.into()),
        ("POLIS_API_POST_VOTES_DATABASE_URL", writer_url.into()),
    ]
}

/// `settings` with `name` set to `value`.
fn with(
    mut settings: Vec<(&'static str, String)>,
    name: &'static str,
    value: &str,
) -> Vec<(&'static str, String)> {
    settings.retain(|(k, _)| *k != name);
    settings.push((name, value.into()));
    settings
}

/// The identity and first-contact switches on, with the signing key.
fn every_switch(
    settings: Vec<(&'static str, String)>,
    private: &str,
) -> Vec<(&'static str, String)> {
    let settings = with(settings, "POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "1");
    let settings = with(settings, "POLIS_API_POST_VOTES_FIRST_CONTACT", "1");
    with(settings, "JWT_PRIVATE_KEY", private)
}

#[test]
fn off_when_the_main_role_builds_no_writer() {
    let (_, public) = key_pair();
    let settings = writer(&url(closed_port(), "votes"), &public);
    // A listener on the address a start would bind: the check never binds.
    let held = TcpListener::bind("127.0.0.1:0").unwrap();
    held.set_nonblocking(true).unwrap();
    let listen = held.local_addr().unwrap().to_string();
    for off in [
        settings
            .iter()
            .filter(|(k, _)| *k != "POLIS_API_POST_VOTES")
            .cloned()
            .collect(),
        with(settings.clone(), "POLIS_API_POST_VOTES", "0"),
        with(settings.clone(), "POLIS_API_POST_VOTES", ""),
        // The shadow role never builds the live writer.
        with(
            with(settings.clone(), "POLIS_API_ROLE", "shadow"),
            "POLIS_API_POST_VOTES",
            "observe",
        ),
    ] {
        let ran = check(&with(off, "POLIS_API_LISTEN", &listen));
        answered(&ran, "vote writer check: off", 0);
    }
    assert!(
        held.accept().is_err(),
        "the check connected to the listen address"
    );
}

#[test]
fn refused_for_a_malformed_list_naming_the_setting() {
    let (_, public) = key_pair();
    let settings = writer(&url(closed_port(), "votes"), &public);
    for list in [
        format!("{CODE},{CODE}"),
        format!("{CODE}-x"),
        "all-conversations".into(),
    ] {
        let ran = check(&with(
            settings.clone(),
            "POLIS_API_POST_VOTES_CONVERSATIONS",
            &list,
        ));
        answered(
            &ran,
            "vote writer check: refused: POLIS_API_POST_VOTES_CONVERSATIONS",
            3,
        );
    }
    let ran = check(&with(settings, "POLIS_API_POST_VOTES", "yes"));
    answered(&ran, "vote writer check: refused: POLIS_API_POST_VOTES", 3);
}

#[test]
fn refused_without_the_signing_key_the_first_contact_needs() {
    let (private, public) = key_pair();
    let settings = every_switch(writer(&url(closed_port(), "votes"), &public), &private);
    let ran = check(
        &settings
            .into_iter()
            .filter(|(k, _)| *k != "JWT_PRIVATE_KEY")
            .collect::<Vec<_>>(),
    );
    answered(
        &ran,
        "vote writer check: refused: POLIS_API_POST_VOTES_FIRST_CONTACT",
        3,
    );
}

#[test]
fn refused_when_the_database_does_not_answer_naming_the_pool() {
    let (_, public) = key_pair();
    let ran = check(&writer(&url(closed_port(), "votes"), &public));
    answered(&ran, "vote writer check: refused: vote append pool", 3);
}

#[test]
fn refused_at_its_one_deadline_when_the_database_goes_silent() {
    // A database that takes every connection and never answers: six pools,
    // each allowed five seconds to connect, end at the one deadline.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let holder = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            silent.set_nonblocking(true).unwrap();
            let mut held = vec![];
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok((stream, _)) = silent.accept() {
                    held.push(stream);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            held.len()
        })
    };
    let (private, public) = key_pair();
    let ran = check(&every_switch(
        writer(&url(port, "votes"), &public),
        &private,
    ));
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    answered(&ran, "vote writer check: refused: deadline", 3);
    assert!(
        ran.took >= DEADLINE - Duration::from_millis(500)
            && ran.took < DEADLINE + Duration::from_secs(5),
        "the check took {:?}",
        ran.took
    );
    assert!(
        holder.join().unwrap() > 0,
        "the check never tried to connect"
    );
}

#[cfg(feature = "db-tests")]
mod database {
    use super::*;

    /// A database of its own, from the migrations the vote writer's tests
    /// use, and a login holding every right the writer's statements need.
    struct Database {
        admin: postgres::Client,
        name: String,
        url: url::Url,
        login: String,
    }

    impl Database {
        fn new(label: &str) -> Self {
            let base = std::env::var("POLIS_API_TEST_DATABASE_URL")
                .expect("db-tests requires POLIS_API_TEST_DATABASE_URL");
            let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
            let name = format!("check_writer_{label}_{}", std::process::id());
            let login = format!("{LOGIN}_{label}_{}", std::process::id());
            admin
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .unwrap();
            let mut url = url::Url::parse(&base).expect("POLIS_API_TEST_DATABASE_URL is a URL");
            url.set_path(&format!("/{name}"));
            let db = Self {
                admin,
                name,
                url,
                login,
            };
            let mut c = db.connect();
            for migration in [
                include_str!("../../../server/postgres/migrations/000000_initial.sql"),
                include_str!("../../../server/postgres/migrations/000006_update_votes_rule.sql"),
                include_str!("../../../server/postgres/migrations/000008_add_comment_priority.sql"),
                include_str!(
                    "../../../server/postgres/migrations/000010_create_oidc_user_mappings.sql"
                ),
                include_str!("../../../server/postgres/migrations/000016_add_orig_id.sql"),
            ] {
                c.batch_execute(migration).unwrap();
            }
            c.batch_execute(&format!(
                "ALTER TABLE conversations ADD treevite_enabled boolean DEFAULT false;
                 ALTER TABLE conversations ADD xid_required boolean DEFAULT false;
                 CREATE ROLE {0} LOGIN PASSWORD '{PASSWORD}';
                 GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA public TO {0};
                 GRANT USAGE ON ALL SEQUENCES IN SCHEMA public TO {0};",
                db.login
            ))
            .unwrap();
            db
        }

        fn connect(&self) -> postgres::Client {
            postgres::Client::connect(self.url.as_str(), postgres::NoTls).unwrap()
        }

        /// The writer's login on this database.
        fn writer_url(&self) -> String {
            let mut url = self.url.clone();
            url.set_username(&self.login).unwrap();
            url.set_password(Some(PASSWORD)).unwrap();
            url.to_string()
        }

        /// Every row count a vote or a first contact could change, and where
        /// the user number sequence stands.
        fn written(&self) -> Vec<i64> {
            let mut c = self.connect();
            let mut counts: Vec<i64> = [
                "votes",
                "votes_latest_unique",
                "stars",
                "users",
                "participants",
                "participants_extended",
                "event_ptpt_no_more_comments",
                "xids",
            ]
            .iter()
            .map(|table| {
                c.query_one(&format!("select count(*) from {table}"), &[])
                    .unwrap()
                    .get(0)
            })
            .collect();
            let row = c
                .query_one(
                    "select last_value, is_called::int::int8 from users_uid_seq",
                    &[],
                )
                .unwrap();
            counts.extend([row.get::<_, i64>(0), row.get::<_, i64>(1)]);
            counts
        }
    }

    impl Drop for Database {
        fn drop(&mut self) {
            let _ = self
                .admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS {}", self.login));
        }
    }

    #[test]
    fn ok_with_every_right_writing_nothing_and_binding_nothing() {
        let db = Database::new("ok");
        let before = db.written();
        let held = TcpListener::bind("127.0.0.1:0").unwrap();
        held.set_nonblocking(true).unwrap();
        let listen = held.local_addr().unwrap().to_string();
        let (private, public) = key_pair();
        let plain = writer(&db.writer_url(), &public);
        for settings in [plain.clone(), every_switch(plain, &private)] {
            let ran = check(&with(settings, "POLIS_API_LISTEN", &listen));
            answered(&ran, "vote writer check: ok", 0);
            assert!(!ran.stdout.contains(&db.login) && !ran.stderr.contains(&db.login));
        }
        assert!(
            held.accept().is_err(),
            "the check connected to the listen address"
        );
        assert_eq!(db.written(), before, "the check wrote something");
    }

    #[test]
    fn refused_for_a_login_that_cannot_write_a_vote_naming_the_right() {
        let db = Database::new("refused");
        db.connect()
            .batch_execute(&format!("REVOKE INSERT ON votes FROM {}", db.login))
            .unwrap();
        let before = db.written();
        let (_, public) = key_pair();
        let ran = check(&writer(&db.writer_url(), &public));
        answered(&ran, "vote writer check: refused: INSERT on votes", 3);
        assert!(!ran.stdout.contains(&db.login) && !ran.stderr.contains(&db.login));
        assert_eq!(db.written(), before, "the check wrote something");
    }
}
