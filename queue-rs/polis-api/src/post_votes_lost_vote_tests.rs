#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Regression tests for Brief 017:
//! - `votes/member/slow_commit` (poisoned `FATAL 25P03` socket returned to `pool.idle`)
//! - `votes/member/db_refused` (dead idle socket inside `IDLE_CHECK_AFTER` 5 s window)
//! - At-most-once write proof (post-write failure stays 202 and NEVER runs SQL twice)
//! - Sibling first-contact and comment writer recovery (`votes/first/db_refused`,
//!   `votes/first/slow_commit`, `comments/first/slow_commit`, and warm comment pools).

use super::{database::Database, *};
use crate::http::Headers;
use crate::post_comments;
use crate::votes::{VoteChoice, WIRE_AGREE};
use polis_queue_adapter::jobs::transport::Connector;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

/// Minimal PostgreSQL wire proxy for fault injection in database tests.
/// - `HoldCommit`: delays a frontend `Q COMMIT` message for `delay`, triggering
///   PostgreSQL's 1 s `idle_in_transaction_session_timeout` (`FATAL 25P03`).
/// - `DropAfterCommitAck`: drops the connection right after Postgres sends
///   `C COMMIT\0` (so the commit succeeded, but the acknowledgement is lost).
/// - `DropOnNextFrontend`: drops the next frontend message on an already-open
///   connection (simulating a hard TCP drop on a warm idle socket).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyFault {
    None,
    HoldCommit(Duration),
    DropAfterCommitAck,
    DropOnNextFrontend,
    DropOnInsertVotes,
}

struct WireProxy {
    port: u16,
    fault: Arc<Mutex<ProxyFault>>,
    stop: Arc<AtomicBool>,
}

impl WireProxy {
    fn start(upstream_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let fault = Arc::new(Mutex::new(ProxyFault::None));
        let stop = Arc::new(AtomicBool::new(false));
        let f_clone = fault.clone();
        let s_clone = stop.clone();
        std::thread::spawn(move || {
            while !s_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((client, _)) => {
                        // macOS inherits O_NONBLOCK from the listener; restore blocking I/O.
                        let _ = client.set_nonblocking(false);
                        let _ = client.set_nodelay(true);
                        let fault = f_clone.clone();
                        std::thread::spawn(move || proxy_conn(client, upstream_port, fault));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { port, fault, stop }
    }

    fn arm(&self, mode: ProxyFault) {
        *self.fault.lock().unwrap() = mode;
    }

    fn config_for(&self, base: &postgres::Config) -> postgres::Config {
        let dbname = base.get_dbname().unwrap_or("postgres");
        format!(
            "postgres://postgres@127.0.0.1:{}/{dbname}?sslmode=disable",
            self.port
        )
        .parse()
        .unwrap()
    }
}

impl Drop for WireProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn proxy_conn(mut client: TcpStream, upstream_port: u16, fault: Arc<Mutex<ProxyFault>>) {
    let Ok(mut server) = TcpStream::connect(("127.0.0.1", upstream_port)) else {
        return;
    };
    let _ = server.set_nodelay(true);
    // Startup message: 4-byte length + body (sslmode=disable -> plain startup).
    let mut len_buf = [0u8; 4];
    if client.read_exact(&mut len_buf).is_err() {
        return;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(4..65536).contains(&len) {
        return;
    }
    let mut body = vec![0u8; len - 4];
    if client.read_exact(&mut body).is_err() {
        return;
    }
    if server.write_all(&len_buf).is_err() || server.write_all(&body).is_err() {
        return;
    }
    let Ok(mut client_w) = client.try_clone() else {
        return;
    };
    let Ok(mut server_r) = server.try_clone() else {
        return;
    };
    let fault_back = fault.clone();
    let back = std::thread::spawn(move || {
        let mut hdr = [0u8; 5];
        while server_r.read_exact(&mut hdr).is_ok() {
            let plen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if plen < 4 {
                break;
            }
            let mut payload = vec![0u8; plen - 4];
            if server_r.read_exact(&mut payload).is_err() {
                break;
            }
            if hdr[0] == b'C' && payload == b"COMMIT\0" {
                let mut mode = fault_back.lock().unwrap();
                if *mode == ProxyFault::DropAfterCommitAck {
                    *mode = ProxyFault::None;
                    drop(mode);
                    let _ = client_w.shutdown(std::net::Shutdown::Both);
                    let _ = server_r.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
            if client_w.write_all(&hdr).is_err() || client_w.write_all(&payload).is_err() {
                break;
            }
        }
        let _ = client_w.shutdown(std::net::Shutdown::Both);
    });

    let mut hdr = [0u8; 5];
    while client.read_exact(&mut hdr).is_ok() {
        let plen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if plen < 4 {
            break;
        }
        let mut payload = vec![0u8; plen - 4];
        if client.read_exact(&mut payload).is_err() {
            break;
        }
        let action = {
            let mut mode = fault.lock().unwrap();
            match *mode {
                ProxyFault::DropOnNextFrontend => {
                    *mode = ProxyFault::None;
                    ProxyFault::DropOnNextFrontend
                }
                ProxyFault::DropOnInsertVotes
                    if hdr[0] == b'P'
                        && payload
                            .windows(b"insert into votes(".len())
                            .any(|w| w.eq_ignore_ascii_case(b"insert into votes(")) =>
                {
                    *mode = ProxyFault::None;
                    ProxyFault::DropOnInsertVotes
                }
                ProxyFault::HoldCommit(d)
                    if hdr[0] == b'Q'
                        && payload
                            .split(|&b| b == 0)
                            .next()
                            .unwrap_or(&[])
                            .trim_ascii()
                            .eq_ignore_ascii_case(b"COMMIT") =>
                {
                    *mode = ProxyFault::None;
                    ProxyFault::HoldCommit(d)
                }
                _ => ProxyFault::None,
            }
        };
        match action {
            ProxyFault::DropOnNextFrontend | ProxyFault::DropOnInsertVotes => {
                let _ = client.shutdown(std::net::Shutdown::Both);
                let _ = server.shutdown(std::net::Shutdown::Both);
                break;
            }
            ProxyFault::HoldCommit(delay) => {
                std::thread::sleep(delay);
            }
            _ => {}
        }
        if server.write_all(&hdr).is_err() || server.write_all(&payload).is_err() {
            break;
        }
    }
    let _ = server.shutdown(std::net::Shutdown::Both);
    let _ = back.join();
}

struct Fixture {
    db: Database,
    private: String,
    public: String,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let db = Database::new(label);
        db.connect()
            .batch_execute(
                "CREATE TABLE IF NOT EXISTS oidc_user_mappings(uid integer);
                 INSERT INTO users(uid) VALUES (9),(1);
                 SELECT setval(pg_get_serial_sequence('users','uid'), 100);
                 INSERT INTO conversations(zid,owner,is_active,modified) VALUES (1,9,true,0);
                 INSERT INTO zinvites(zid,zinvite) VALUES (1,'2fixture');
                 ALTER TABLE participants DISABLE TRIGGER USER;
                 INSERT INTO participants(zid,pid,uid,nsli) VALUES (1,0,1,0);
                 ALTER TABLE participants ENABLE TRIGGER USER;",
            )
            .unwrap();
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        Self {
            db,
            private: String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap(),
            public: String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap(),
        }
    }

    fn keys(&self) -> polis_auth::keys::Keys {
        polis_auth::keys::Keys::from_environment(|name| match name {
            "JWT_PRIVATE_KEY" => Some(self.private.clone().into()),
            "JWT_PUBLIC_KEY" => Some(self.public.clone().into()),
            _ => None,
        })
        .unwrap()
    }

    fn member_token(&self) -> String {
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        polis_auth::participant_mint::mint(
            &self.keys(),
            polis_auth::participant_mint::Identity::anonymous(Uid(1)),
            "2fixture",
            polis_auth::Pid(0),
            "fixture",
            "fixture",
            || now,
        )
        .unwrap()
    }

    fn vote_app(&self, writer_cfg: postgres::Config, first_contact: bool) -> Arc<App> {
        let direct = || Connector::Plain(Box::new(self.db.config.clone()));
        let writer_conn = |app_name: &str| {
            let mut c = writer_cfg.clone();
            c.application_name(app_name);
            Connector::Plain(Box::new(c))
        };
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
        let mut app = App::new(&cfg, db::Pool::new(direct(), read_limits()));
        app.post_votes = Some(Writer {
            wait: true,
            pool: db::Pool::writer(writer_conn("polis-api-post-votes/1"), limits.clone()),
            reads: db::Pool::new(direct(), wait::admission_reads(read_limits())),
            background: NotificationPool::new(db::Pool::writer(
                direct(),
                db::Limits { size: 2, ..limits },
            )),
            verifier: participant::Verifier::new(self.public.as_bytes(), "fixture", "fixture")
                .unwrap(),
            admins: vec![],
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
            identity_no_write: true,
            conversations: Conversations::of(&["2fixture"]),
            identity_reads: Some(db::Pool::new(
                direct(),
                wait::admission_reads(identity_read_limits()),
            )),
            first_contact: first_contact.then(|| FirstContact {
                pool: db::Pool::writer(
                    writer_conn("polis-api-vote-first-contact/1"),
                    first_contact_limits(),
                ),
                looks: db::Pool::new(direct(), commit_look_limits()),
                keys: Arc::new(self.keys()),
                issuer: "fixture".into(),
                audience: "fixture".into(),
            }),
        });
        Arc::new(app)
    }

    fn comment_app(&self, writer_cfg: postgres::Config) -> Arc<App> {
        let direct = || Connector::Plain(Box::new(self.db.config.clone()));
        let mut member_cfg = writer_cfg.clone();
        member_cfg.application_name("polis-api-post-comments/1");
        let mut fc_cfg = writer_cfg;
        fc_cfg.application_name("polis-api-comment-first-contact/1");
        let writer = post_comments::tests::database::writer_on(
            &member_cfg,
            self.public.as_bytes(),
            vec![],
            post_comments::tests::database::patient_insert_limits(),
        )
        .with_identity(
            true,
            Some(FirstContact {
                pool: db::Pool::writer(Connector::Plain(Box::new(fc_cfg)), first_contact_limits()),
                looks: db::Pool::new(direct(), commit_look_limits()),
                keys: Arc::new(self.keys()),
                issuer: "fixture".into(),
                audience: "fixture".into(),
            }),
        );
        let mut app = App::new(
            &post_comments::tests::database::app_config(),
            db::Pool::new(direct(), read_limits()),
        );
        app.post_comments = Some(writer);
        Arc::new(app)
    }
}

fn vote_req(tid: i32, token: Option<&str>) -> Request {
    let body = json!({
        "conversation_id": "2fixture",
        "tid": tid,
        "vote": WIRE_AGREE,
    })
    .to_string();
    let mut r = req(&body);
    let bearer = token.map(|t| format!("Bearer {t}"));
    let mut headers = vec![
        ("host", "localhost:5000"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(b) = &bearer {
        headers.push(("authorization", b.as_str()));
    }
    r.headers = Headers::from_raw(headers);
    r
}

fn comment_req(txt: &str, token: Option<&str>) -> Request {
    let body = json!({
        "conversation_id": "2fixture",
        "txt": txt,
        "vote": WIRE_AGREE,
    })
    .to_string();
    let mut r = post_comments::tests::req(&body);
    let bearer = token.map(|t| format!("Bearer {t}"));
    let mut headers = vec![
        ("host", "localhost:5000"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
    ];
    if let Some(b) = &bearer {
        headers.push(("authorization", b.as_str()));
    }
    r.headers = Headers::from_raw(headers);
    r
}

fn body_text(out: &Outgoing) -> String {
    post_comments::tests::database::body_of(out)
}

fn body_json(out: &Outgoing) -> Value {
    serde_json::from_str(&body_text(out)).unwrap_or(Value::Null)
}

fn terminate_app_backends(c: &mut Client, app_name: &str) -> i64 {
    c.query_one(
        "SELECT count(*) FROM (
             SELECT pg_terminate_backend(pid)
             FROM pg_stat_activity
             WHERE datname = current_database()
               AND application_name = $1
               AND pid <> pg_backend_pid()
         ) killed",
        &[&app_name],
    )
    .unwrap()
    .get(0)
}

/// Fix 1 (`votes/member/slow_commit`): backend killed by 1 s in-transaction
/// timeout (`FATAL 25P03`) at COMMIT; retry must NOT land on the poisoned dead
/// connection — it must store the vote once and answer 200.
#[test]
fn member_vote_retry_recovers_after_idle_in_transaction_timeout_at_commit() {
    let f = Fixture::new("lost_vote_slow_commit");
    let proxy = WireProxy::start(f.db.config.get_ports()[0]);
    let app = f.vote_app(proxy.config_for(&f.db.config), false);
    let tok = f.member_token();
    let rt = runtime();

    // Hold COMMIT for 1.5 s so Postgres's 1 s idle_in_transaction_session_timeout
    // kills the backend with FATAL 25P03.
    proxy.arm(ProxyFault::HoldCommit(Duration::from_millis(1500)));
    let first = rt.block_on(route::handle(app.clone(), vote_req(7, Some(&tok))));
    assert_eq!(first.status, 202, "aborted slow commit reports unknown");

    let mut check = f.db.connect();
    let after_first: i64 = check
        .query_one("SELECT count(*) FROM votes WHERE zid=1", &[])
        .unwrap()
        .get(0);
    assert_eq!(after_first, 0, "aborted commit stored nothing");

    // Retry immediately (< 5 s): must discard the dead socket and store once with 200.
    let retry = rt.block_on(route::handle(app.clone(), vote_req(7, Some(&tok))));
    assert_eq!(
        retry.status,
        200,
        "retry after FATAL 25P03 must succeed, got {} {}",
        retry.status,
        body_text(&retry)
    );
    let (hist, latest, sign): (i64, i64, i16) = {
        let row = check
            .query_one(
                "SELECT (SELECT count(*) FROM votes WHERE zid=1),
                        (SELECT count(*) FROM votes_latest_unique WHERE zid=1),
                        (SELECT min(vote) FROM votes WHERE zid=1)",
                &[],
            )
            .unwrap();
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!((hist, latest), (1, 1));
    assert_eq!(i32::from(sign), contract::stored_vote(VoteChoice::Agree));
}

/// Fix 2 (`votes/member/db_refused`): Postgres restarts (or kills idle sessions /
/// drops TCP) inside the 5 s `IDLE_CHECK_AFTER` window after startup/previous use;
/// the vote must be stored once with 200 — never answered 202 with 0 rows.
#[test]
fn member_vote_recovers_when_postgres_restarts_inside_idle_window() {
    let f = Fixture::new("lost_vote_db_refused");
    let proxy = WireProxy::start(f.db.config.get_ports()[0]);
    let app = f.vote_app(proxy.config_for(&f.db.config), false);
    let tok = f.member_token();
    let rt = runtime();

    // Warm 2 concurrent idle connections inside pool.idle (< 5 s old).
    let writer = app.post_votes.as_ref().unwrap();
    rt.block_on(async {
        let p1 = writer.pool.clone();
        let p2 = writer.pool.clone();
        let (r1, r2) = tokio::join!(
            p1.with(|c| Ok(c.simple_query("SELECT pg_sleep(0.05)").map(drop)?)),
            p2.with(|c| Ok(c.simple_query("SELECT pg_sleep(0.05)").map(drop)?)),
        );
        r1.unwrap();
        r2.unwrap();
    });

    // Part A: Terminate idle Postgres backends (exact FATAL 57P01 + close of PG restart)
    // within < 1 s (well inside IDLE_CHECK_AFTER = 5 s).
    let mut check = f.db.connect();
    let killed = terminate_app_backends(&mut check, "polis-api-post-votes/1");
    assert!(
        killed >= 1,
        "expected warmed writer backend, killed={killed}"
    );
    std::thread::sleep(Duration::from_millis(50));

    let out = rt.block_on(route::handle(app.clone(), vote_req(11, Some(&tok))));
    assert_eq!(
        out.status,
        200,
        "member vote after PG restart inside 5 s window must not fail with 202: {} {}",
        out.status,
        body_text(&out)
    );

    // Part B: Hard TCP drop on warm idle socket (without FATAL ErrorResponse).
    proxy.arm(ProxyFault::DropOnNextFrontend);
    let out2 = rt.block_on(route::handle(app.clone(), vote_req(12, Some(&tok))));
    assert_eq!(
        out2.status,
        200,
        "member vote after hard TCP drop on idle socket must recover: {} {}",
        out2.status,
        body_text(&out2)
    );

    let (hist, latest): (i64, i64) = {
        let row = check
            .query_one(
                "SELECT (SELECT count(*) FROM votes WHERE zid=1),
                        (SELECT count(*) FROM votes_latest_unique WHERE zid=1)",
                &[],
            )
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!((hist, latest), (2, 2), "both votes stored exactly once");
}

/// Proof of no double execution: when a failure occurs AFTER the vote write
/// statement has been sent (even on a warm cached connection), Rust MUST stay
/// 202 ("unknown"), NEVER hand back, and NEVER execute the write statement twice.
#[test]
fn post_write_failure_stays_unknown_and_never_executes_write_twice() {
    let f = Fixture::new("lost_vote_no_double");
    let proxy = WireProxy::start(f.db.config.get_ports()[0]);
    let app = f.vote_app(proxy.config_for(&f.db.config), false);
    let tok = f.member_token();
    let rt = runtime();

    // Non-transactional sequence counts every execution of INSERT INTO votes,
    // even when the transaction rolls back.
    let mut check = f.db.connect();
    check
        .batch_execute(
            "CREATE SEQUENCE test_vote_insert_attempts START 1;
             CREATE TABLE test_kill_flag (armed boolean NOT NULL);
             INSERT INTO test_kill_flag VALUES (true);
             CREATE FUNCTION count_and_maybe_kill_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             DECLARE kill_now boolean;
             BEGIN
                 PERFORM nextval('test_vote_insert_attempts');
                 SELECT armed INTO kill_now FROM test_kill_flag;
                 IF kill_now THEN
                     PERFORM pg_terminate_backend(pg_backend_pid());
                     PERFORM pg_sleep(5);
                 END IF;
                 RETURN NEW;
             END $$;
             CREATE TRIGGER count_and_maybe_kill_vote
             BEFORE INSERT ON votes
             FOR EACH ROW EXECUTE FUNCTION count_and_maybe_kill_vote();",
        )
        .unwrap();

    // Warm the writer pool so every case checks out a CACHED idle connection!
    rt.block_on(
        app.post_votes
            .as_ref()
            .unwrap()
            .pool
            .with(|c| Ok(c.simple_query("select 1").map(drop)?)),
    )
    .unwrap();

    // Case A: Backend killed INSIDE `INSERT INTO votes` trigger (post-write failure on warm socket).
    // PostgreSQL returns FATAL 57P01 (mapped to 500 by SQLSTATE) or 202; MUST NEVER retry or hand back!
    let out = rt.block_on(route::handle(app.clone(), vote_req(21, Some(&tok))));
    assert!(
        matches!(out.status, 202 | 500),
        "post-write kill must stay 202/500, got {}",
        out.status
    );
    assert!(
        !out.headers
            .iter()
            .any(|(k, _)| k == "X-Polis-Vote-Dispatch"),
        "post-write failure must never be marked not-started"
    );
    let attempts_a: i64 = check
        .query_one("SELECT last_value FROM test_vote_insert_attempts", &[])
        .unwrap()
        .get(0);
    let stored_a: i64 = check
        .query_one("SELECT count(*) FROM votes WHERE zid=1 AND tid=21", &[])
        .unwrap()
        .get(0);
    assert_eq!(attempts_a, 1, "write statement must execute AT MOST ONCE");
    assert_eq!(stored_a, 0, "rolled back after trigger killed backend");

    // Case B: Connection drops right after `INSERT INTO votes_latest_unique` succeeded and
    // `INSERT INTO votes` is sent on a warm socket -> MUST stay 202 unknown, never retried in place!
    check
        .batch_execute("UPDATE test_kill_flag SET armed = false;")
        .unwrap();
    let warm = rt.block_on(route::handle(app.clone(), vote_req(22, Some(&tok))));
    assert_eq!(warm.status, 200);

    proxy.arm(ProxyFault::DropOnInsertVotes);
    let mid = rt.block_on(route::handle(app.clone(), vote_req(24, Some(&tok))));
    assert_eq!(mid.status, 202, "mid-write TCP drop must stay 202 unknown");
    assert!(
        !mid.headers
            .iter()
            .any(|(k, _)| k == "X-Polis-Vote-Dispatch")
    );
    let stored_mid: i64 = check
        .query_one("SELECT count(*) FROM votes WHERE zid=1 AND tid=24", &[])
        .unwrap()
        .get(0);
    assert_eq!(stored_mid, 0, "dropped before insert executed");

    // Case C: Connection drops AFTER COMMIT ack on a warm socket (lost_ack).
    let warm2 = rt.block_on(route::handle(app.clone(), vote_req(25, Some(&tok))));
    assert_eq!(warm2.status, 200);

    proxy.arm(ProxyFault::DropAfterCommitAck);
    let lost = rt.block_on(route::handle(app.clone(), vote_req(23, Some(&tok))));
    assert_eq!(lost.status, 202, "lost commit ack must stay 202 unknown");
    assert!(
        !lost
            .headers
            .iter()
            .any(|(k, _)| k == "X-Polis-Vote-Dispatch")
    );
    let attempts_c: i64 = check
        .query_one("SELECT last_value FROM test_vote_insert_attempts", &[])
        .unwrap()
        .get(0);
    let stored_c: i64 = check
        .query_one("SELECT count(*) FROM votes WHERE zid=1 AND tid=23", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        attempts_c, 4,
        "exactly 1 attempt each for tid=21, 22, 25, 23 (0 for dropped tid=24) — never retried in place"
    );
    assert_eq!(stored_c, 1, "committed vote stored once");
}

/// Fix 3a & 3b (`votes/first/db_refused` and `votes/first/slow_commit`):
/// first-contact votes recover both from a stale idle socket (< 5 s) and on
/// retry after a 1 s idle-in-transaction timeout at COMMIT.
#[test]
fn first_contact_vote_recovers_after_stale_idle_and_commit_timeout() {
    let f = Fixture::new("lost_vote_first_contact");
    let proxy = WireProxy::start(f.db.config.get_ports()[0]);
    let app = f.vote_app(proxy.config_for(&f.db.config), true);
    let rt = runtime();

    // Warm first_contact.pool inside IDLE_CHECK_AFTER (5 s).
    rt.block_on(
        app.post_votes
            .as_ref()
            .unwrap()
            .first_contact
            .as_ref()
            .unwrap()
            .pool
            .with(|c| Ok(c.simple_query("select 1").map(drop)?)),
    )
    .unwrap();

    // Part A (`votes/first/db_refused`): kill idle first-contact backend inside < 5 s.
    let mut check = f.db.connect();
    let killed = terminate_app_backends(&mut check, "polis-api-vote-first-contact/1");
    assert!(killed >= 1);
    std::thread::sleep(Duration::from_millis(50));

    let out = rt.block_on(route::handle(app.clone(), vote_req(31, None)));
    assert_eq!(
        out.status,
        200,
        "first vote after stale idle socket must succeed with 200: {} {}",
        out.status,
        body_text(&out)
    );
    assert!(
        body_json(&out)["auth"]["token"].as_str().is_some(),
        "first vote must deliver token"
    );

    // Part B (`votes/first/slow_commit`): hold COMMIT past 1 s -> aborted hand-back,
    // then retry must succeed in Rust with 200 + token (not hand-back on dead socket).
    proxy.arm(ProxyFault::HoldCommit(Duration::from_millis(1500)));
    let slow = rt.block_on(route::handle(app.clone(), vote_req(32, None)));
    assert_eq!(slow.status, 502, "aborted first vote hands back marked");
    assert!(
        slow.headers
            .iter()
            .any(|(k, v)| k == "X-Polis-Vote-Dispatch" && v == "not-started")
    );

    let retry = rt.block_on(route::handle(app.clone(), vote_req(32, None)));
    assert_eq!(
        retry.status,
        200,
        "first vote retry after FATAL 25P03 must succeed in Rust: {} {}",
        retry.status,
        body_text(&retry)
    );
    assert!(
        body_json(&retry)["auth"]["token"].as_str().is_some(),
        "first vote retry must deliver token"
    );
    let votes_32: i64 = check
        .query_one("SELECT count(*) FROM votes WHERE zid=1 AND tid=32", &[])
        .unwrap()
        .get(0);
    assert_eq!(votes_32, 1);
}

/// Fix 3c (`comments/first/slow_commit` + warm comment pools under `< 5 s` restart):
/// both member and first-contact comment writers recover from stale idle sockets,
/// and first-contact comment retry recovers after a 1 s COMMIT timeout.
#[test]
fn comment_writers_recover_after_stale_idle_and_first_contact_commit_timeout() {
    let f = Fixture::new("lost_comment_fixes");
    let proxy = WireProxy::start(f.db.config.get_ports()[0]);
    let app = f.comment_app(proxy.config_for(&f.db.config));
    let tok = f.member_token();
    let rt = runtime();

    // Warm both member and first-contact comment pools.
    let w1 = rt.block_on(route::handle(
        app.clone(),
        comment_req("Generated warmup member comment", Some(&tok)),
    ));
    assert_eq!(w1.status, 200);
    let w2 = rt.block_on(route::handle(
        app.clone(),
        comment_req("Generated warmup first comment", None),
    ));
    assert_eq!(w2.status, 200);

    // Part A: Kill idle member comment backends inside < 5 s (just like a PG restart).
    // Because `writer_on` gives both `reads` and `pool` the same app name, the first
    // request drains `reads` (502 hand-back), leaving `pool.idle` with its dead socket;
    // the immediate retry passes admission and MUST recover on `pool` with 200 (never 500).
    let mut check = f.db.connect();
    assert!(terminate_app_backends(&mut check, "polis-api-post-comments/1") >= 1);
    std::thread::sleep(Duration::from_millis(50));
    let _first_drains_reads = rt.block_on(route::handle(
        app.clone(),
        comment_req("Generated member comment after stale idle", Some(&tok)),
    ));
    let m = rt.block_on(route::handle(
        app.clone(),
        comment_req("Generated member comment after stale idle", Some(&tok)),
    ));
    assert_eq!(
        m.status,
        200,
        "member comment after stale idle must succeed: {} {}",
        m.status,
        body_text(&m)
    );

    // Part B: Kill idle first-contact comment backend inside < 5 s -> next first comment gets 200 + token.
    assert!(terminate_app_backends(&mut check, "polis-api-comment-first-contact/1") >= 1);
    std::thread::sleep(Duration::from_millis(50));
    let fc = rt.block_on(route::handle(
        app.clone(),
        comment_req("Generated first comment after stale idle", None),
    ));
    assert_eq!(
        fc.status,
        200,
        "first comment after stale idle must succeed: {} {}",
        fc.status,
        body_text(&fc)
    );
    assert!(body_json(&fc)["auth"]["token"].as_str().is_some());

    // Part C (`comments/first/slow_commit`): hold COMMIT past 1 s so Postgres kills
    // the backend with FATAL 25P03 (under `cfg(test)` FAULT_LOOK caps the second-look
    // window below 1 s so the original answers 500; in release/prod it answers 502
    // refused — either way nothing is stored and the dead socket MUST be evicted).
    // The immediate retry MUST succeed in Rust with 200 + token (never 502 on dead socket).
    let text = "Generated first comment after slow commit";
    proxy.arm(ProxyFault::HoldCommit(Duration::from_millis(1500)));
    let slow = rt.block_on(route::handle(app.clone(), comment_req(text, None)));
    assert!(
        matches!(slow.status, 500 | 502),
        "aborted first comment must not claim 200, got {}",
        slow.status
    );
    let stored_after_slow: i64 = check
        .query_one(
            "SELECT count(*) FROM comments WHERE zid=1 AND txt=$1",
            &[&text],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored_after_slow, 0, "aborted first comment stored nothing");

    let retry = rt.block_on(route::handle(app.clone(), comment_req(text, None)));
    assert_eq!(
        retry.status,
        200,
        "first comment retry after FATAL 25P03 must succeed in Rust: {} {}",
        retry.status,
        body_text(&retry)
    );
    assert!(body_json(&retry)["auth"]["token"].as_str().is_some());
    let stored: i64 = check
        .query_one(
            "SELECT count(*) FROM comments WHERE zid=1 AND txt=$1",
            &[&text],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored, 1);
}
