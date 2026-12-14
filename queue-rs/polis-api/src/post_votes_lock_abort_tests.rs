#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Live PostgreSQL tests for bounded, per-ballot-serialized lock recovery on
//! `POST /api/v3/votes`:
//! 1. Cross-writer retry after COMMIT acknowledgement loss under a 600 ms
//!    `FOR UPDATE` lock on the second Rust writer returns `HTTP 200` with
//!    `vote.replayed == true`, zero hand-backs, and exact 2-row history
//!    `[Agree, Disagree]` (never a duplicate third row); post-commit star
//!    `55P03` returns degraded `200` with one row and no marker.
//! 2. Genuine choice changes (`Agree -> Disagree`, `Disagree -> Agree`,
//!    `Agree -> Pass`, plus Statement 1 `55P03` on a brand-new key) wait out a
//!    600 ms `FOR UPDATE` holder inside Rust (`wait = true` and `wait = false`)
//!    and store the new choice with zero hand-backs and zero lost changes.
//! 3. A wedged lock outlasting the bounded contention budget fails closed
//!    with unmarked `500 polis_err_vote`, zero rows added, and no hand-back.
//! 4. A dropped `ROLLBACK` reply after pre-commit `55P03` evicts the broken
//!    socket and fails closed with unmarked `202` without claiming rollback
//!    acknowledgement, while the next vote opens a healthy connection.
//! 5. `COMMIT`-phase faults (including a deferred trigger raising `55P03` at
//!    `COMMIT`, `DropAfterCommitAck`, `HoldCommit`, and mid-statement `FATAL`)
//!    never retry inside Rust and never emit `X-Polis-Vote-Dispatch`.
//! 6. Four contending requests on one locked ballot serialize in memory onto
//!    at most one append-pool slot so twelve unrelated votes, `GET /api/v3/comments`,
//!    and `GET /api/v3/nextComment` complete while the 600 ms lock is still
//!    held, with zero acquire alarms and empty per-ballot lock state afterward.

use super::{database::Database, *};
use crate::http::Headers;
use crate::votes::VoteChoice;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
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

fn body_bytes(out: &Outgoing) -> Vec<u8> {
    match &out.body {
        crate::http::Body::Empty => Vec::new(),
        crate::http::Body::Fixed(bytes) => bytes.clone(),
        crate::http::Body::Chunked(chunks) => chunks.concat(),
    }
}

fn body_json(out: &Outgoing) -> Value {
    serde_json::from_slice(&body_bytes(out)).unwrap()
}

fn has_dispatch_header(out: &Outgoing) -> bool {
    out.headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("X-Polis-Vote-Dispatch"))
}

struct LockFixture {
    db: Database,
    public_pem: Vec<u8>,
    signing_key: EncodingKey,
}

impl LockFixture {
    fn new(label: &str) -> Self {
        let db = Database::new(label);
        let mut c = db.connect();
        c.batch_execute(
            "INSERT INTO users(uid) SELECT g FROM generate_series(1, 20) g;
             INSERT INTO conversations(zid,is_active,modified) VALUES(1,true,0);
             INSERT INTO zinvites(zid,zinvite) VALUES(1,'2fixture');
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid,pid,uid,nsli)
               SELECT 1, u - 1, u, 3 FROM generate_series(1, 20) u;
             ALTER TABLE participants ENABLE TRIGGER USER;
             ALTER TABLE comments DISABLE TRIGGER USER;
             INSERT INTO comments(zid,tid,pid,uid,txt,lang,created,mod,active)
               SELECT 1, t, 0, 1, 'Statement ' || t, 'en', 1700000000000 + t, 1, true
               FROM generate_series(1, 25) t;
             ALTER TABLE comments ENABLE TRIGGER USER;
             INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
               VALUES(1,'test',1,0,'{\"comment-priorities\":{\"1\":2,\"2\":2}}');",
        )
        .unwrap();
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let public_pem = rsa.public_key_to_pem().unwrap();
        let signing_key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
        Self {
            db,
            public_pem,
            signing_key,
        }
    }

    fn app_on(&self, pg_cfg: postgres::Config, wait_on: bool, with_reads: bool) -> Arc<App> {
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
        let mut app = App::new(&cfg, db::Pool::new(connector(), read_limits()));
        if with_reads {
            app.comments_db = Some(db::Pool::new(connector(), read_limits()));
            app.comments_count_db = Some(db::Pool::new(connector(), read_limits()));
            app.next_comment_db = Some(db::Pool::new(connector(), next_comment::pool_limits()));
            app.next_comment_plain = true;
        }
        let read_pool_limits = if wait_on {
            wait::admission_reads(read_limits())
        } else {
            read_limits()
        };
        let identity_pool = if wait_on {
            Some(db::Pool::new(
                connector(),
                wait::admission_reads(identity_read_limits()),
            ))
        } else {
            None
        };
        app.post_votes = Some(Writer {
            pool: db::Pool::writer(connector(), writer_limits()),
            background: NotificationPool::new(db::Pool::writer(
                connector(),
                db::Limits {
                    size: 2,
                    acquire_timeout: Duration::from_millis(100),
                    statement_timeout: Duration::from_secs(1),
                    max_lifetime: Duration::from_secs(300),
                },
            )),
            verifier: participant::Verifier::new(&self.public_pem, "fixture", "fixture").unwrap(),
            reads: db::Pool::new(connector(), read_pool_limits),
            admins: Vec::new(),
            priorities: Arc::new(writer_priorities::Cache::default()),
            follow_on: Arc::new(FollowOnLane::default()),
            ballots: Arc::new(BallotLocks::default()),
            identity_no_write: wait_on,
            identity_reads: identity_pool,
            first_contact: None,
            wait: wait_on,
            conversations: Conversations::of(&["2fixture"]),
        });
        Arc::new(app)
    }

    fn token_for(&self, pid: i32) -> String {
        let uid = pid + 1;
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        encode(
            &Header::new(Algorithm::RS256),
            &json!({
                "uid": uid,
                "pid": pid,
                "conversation_id": "2fixture",
                "sub": format!("anon:{uid}"),
                "iss": "fixture",
                "aud": "fixture",
                "exp": now + 3600,
                "iat": now,
                "anonymous_participant": true
            }),
            &self.signing_key,
        )
        .unwrap()
    }

    fn vote_request(&self, pid: i32, tid: i32, choice: VoteChoice) -> Request {
        let token = self.token_for(pid);
        let body = json!({
            "conversation_id": "2fixture",
            "tid": tid,
            "vote": choice.wire(),
        })
        .to_string();
        let len = body.len().to_string();
        Request {
            method: "POST".into(),
            target: PATH.into(),
            headers: Headers::from_raw([
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("x-forwarded-proto", "https"),
                ("content-length", len.as_str()),
                ("authorization", &format!("Bearer {token}")),
            ]),
            body: body.into_bytes(),
        }
    }

    fn get_request(&self, target: &str) -> Request {
        Request {
            method: "GET".into(),
            target: target.into(),
            headers: Headers::from_raw([("host", "localhost"), ("x-forwarded-proto", "https")]),
            body: Vec::new(),
        }
    }
}

/// Holds the existing `votes_latest_unique` row `(zid, pid, tid)` `FOR UPDATE`
/// for `hold_secs` on a dedicated connection, returning once PostgreSQL has
/// acquired the row lock and entered `pg_sleep`.
fn spawn_latest_row_holder(
    db: &Database,
    zid: i32,
    pid: i32,
    tid: i32,
    hold_secs: f64,
) -> std::thread::JoinHandle<()> {
    let mut holder = db.connect();
    let backend_pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let handle = std::thread::spawn(move || {
        let mut tx = holder.transaction().unwrap();
        let locked: i32 = tx
            .query_one(
                "SELECT 1 FROM votes_latest_unique WHERE zid=$1 AND pid=$2 AND tid=$3 FOR UPDATE",
                &[&zid, &pid, &tid],
            )
            .unwrap()
            .get(0);
        assert_eq!(locked, 1);
        tx.execute("SELECT pg_sleep($1)", &[&hold_secs]).unwrap();
        tx.commit().unwrap();
    });
    let mut observer = db.connect();
    let started = std::time::Instant::now();
    loop {
        let sleeping: bool = observer
            .query_one(
                "SELECT COALESCE(wait_event = 'PgSleep', false)
                 FROM pg_stat_activity WHERE pid = $1",
                &[&backend_pid],
            )
            .unwrap()
            .get(0);
        if sleeping {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "lock holder never entered pg_sleep"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    handle
}

fn latest_vote(c: &mut Client, zid: i32, pid: i32, tid: i32) -> i16 {
    c.query_one(
        "SELECT vote FROM votes_latest_unique WHERE zid=$1 AND pid=$2 AND tid=$3",
        &[&zid, &pid, &tid],
    )
    .unwrap()
    .get(0)
}

fn history_votes(c: &mut Client, zid: i32, pid: i32, tid: i32) -> Vec<i16> {
    c.query(
        "SELECT vote FROM votes WHERE zid=$1 AND pid=$2 AND tid=$3 ORDER BY created, ctid",
        &[&zid, &pid, &tid],
    )
    .unwrap()
    .into_iter()
    .map(|row| row.get(0))
    .collect()
}

/// Minimal PostgreSQL wire proxy to inject `COMMIT` and `ROLLBACK` reply faults.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitProxyFault {
    None,
    HoldCommit(Duration),
    DropAfterCommitAck,
    DropOnRollback,
}

struct CommitProxy {
    port: u16,
    fault: Arc<Mutex<CommitProxyFault>>,
    stop: Arc<AtomicBool>,
}

impl CommitProxy {
    fn start(upstream_port: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let fault = Arc::new(Mutex::new(CommitProxyFault::None));
        let stop = Arc::new(AtomicBool::new(false));
        let f = fault.clone();
        let s = stop.clone();
        std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((client, _)) => {
                        let _ = client.set_nonblocking(false);
                        let _ = client.set_nodelay(true);
                        let fault = f.clone();
                        std::thread::spawn(move || run_commit_proxy(client, upstream_port, fault));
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

    fn arm(&self, mode: CommitProxyFault) {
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

impl Drop for CommitProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run_commit_proxy(
    mut client: TcpStream,
    upstream_port: u16,
    fault: Arc<Mutex<CommitProxyFault>>,
) {
    let Ok(mut server) = TcpStream::connect(("127.0.0.1", upstream_port)) else {
        return;
    };
    let _ = server.set_nodelay(true);
    let mut len_buf = [0u8; 4];
    if client.read_exact(&mut len_buf).is_err() {
        return;
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if !(4..65536).contains(&len) {
        return;
    }
    let mut startup = vec![0u8; len - 4];
    if client.read_exact(&mut startup).is_err() {
        return;
    }
    if server.write_all(&len_buf).is_err() || server.write_all(&startup).is_err() {
        return;
    }
    let c_read = client.try_clone().unwrap();
    let s_write = server.try_clone().unwrap();
    let fault_f = fault.clone();
    let f2b = std::thread::spawn(move || {
        let (mut cr, mut sw) = (c_read, s_write);
        let mut hdr = [0u8; 5];
        while cr.read_exact(&mut hdr).is_ok() {
            let mlen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if mlen < 4 {
                break;
            }
            let mut payload = vec![0u8; mlen - 4];
            if cr.read_exact(&mut payload).is_err() {
                break;
            }
            if hdr[0] == b'Q'
                && let Ok(query) = std::str::from_utf8(&payload)
            {
                let trimmed = query.trim_end_matches('\0');
                if trimmed.eq_ignore_ascii_case("COMMIT") {
                    let delay = {
                        let mut mode = fault_f.lock().unwrap();
                        if let CommitProxyFault::HoldCommit(d) = *mode {
                            *mode = CommitProxyFault::None;
                            Some(d)
                        } else {
                            None
                        }
                    };
                    if let Some(d) = delay {
                        std::thread::sleep(d);
                    }
                } else if trimmed.eq_ignore_ascii_case("ROLLBACK") {
                    let drop_rb = {
                        let mut mode = fault_f.lock().unwrap();
                        if *mode == CommitProxyFault::DropOnRollback {
                            *mode = CommitProxyFault::None;
                            true
                        } else {
                            false
                        }
                    };
                    if drop_rb {
                        let _ = cr.shutdown(std::net::Shutdown::Both);
                        let _ = sw.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                }
            }
            if sw.write_all(&hdr).is_err() || sw.write_all(&payload).is_err() {
                break;
            }
        }
        let _ = sw.shutdown(std::net::Shutdown::Both);
    });
    let mut hdr = [0u8; 5];
    while server.read_exact(&mut hdr).is_ok() {
        let mlen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        if mlen < 4 {
            break;
        }
        let mut payload = vec![0u8; mlen - 4];
        if server.read_exact(&mut payload).is_err() {
            break;
        }
        if hdr[0] == b'C' && payload.starts_with(b"COMMIT\0") {
            let drop_now = {
                let mut mode = fault.lock().unwrap();
                if *mode == CommitProxyFault::DropAfterCommitAck {
                    *mode = CommitProxyFault::None;
                    true
                } else {
                    false
                }
            };
            if drop_now {
                let _ = client.shutdown(std::net::Shutdown::Both);
                let _ = server.shutdown(std::net::Shutdown::Both);
                break;
            }
        }
        if client.write_all(&hdr).is_err() || client.write_all(&payload).is_err() {
            break;
        }
    }
    let _ = client.shutdown(std::net::Shutdown::Both);
    let _ = f2b.join();
}

#[test]
fn retry_on_second_live_writer_after_ack_loss_with_ballot_locked() {
    let f = LockFixture::new("retrylock");
    let proxy = CommitProxy::start(f.db.config.get_ports()[0]);
    let box_a = f.app_on(proxy.config_for(&f.db.config), true, false);
    let box_b = f.app_on(f.db.config.clone(), true, false);
    let rt = runtime();
    let mut check = f.db.connect();

    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let s_disagree = i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap();

    // Box A stores Agree, then commits Disagree whose COMMIT reply is dropped
    // (`202` unknown, history `[Agree, Disagree]`). After the client's 300 ms
    // retry delay, the identical request lands on Box B while `(1, 0, tid)` is
    // free (tid=10) or held `FOR UPDATE` for 600 ms (tid=11, 12). Box B must
    // wait inside Rust, never hand back to Node, answer `200` `replayed: true`,
    // and keep EXACTLY two history rows `[Agree, Disagree]` on every trial.
    for tid in [10, 11, 12] {
        let init = rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, tid, VoteChoice::Agree),
        ));
        assert_eq!(init.status, 200);

        proxy.arm(CommitProxyFault::DropAfterCommitAck);
        let req = f.vote_request(0, tid, VoteChoice::Disagree);
        let auth = req.headers.get("authorization").unwrap().to_owned();
        let mut retry = f.vote_request(0, tid, VoteChoice::Disagree);
        assert_eq!(req.body, retry.body);
        retry.headers = Headers::from_raw([
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            ("content-length", &retry.body.len().to_string()),
            ("authorization", &auth),
        ]);

        let unknown = rt.block_on(route::handle(box_a.clone(), req));
        assert_eq!(unknown.status, 202);
        assert!(!has_dispatch_header(&unknown));
        assert_eq!(history_votes(&mut check, 1, 0, tid), [s_agree, s_disagree]);

        std::thread::sleep(Duration::from_millis(300));
        let handed_before = HANDED_BACK.load(Ordering::Relaxed);
        if tid == 10 {
            let reply = rt.block_on(route::handle(box_b.clone(), retry));
            assert_eq!(reply.status, 200);
            assert!(!has_dispatch_header(&reply));
            assert_eq!(body_json(&reply)["vote"]["replayed"], true);
        } else {
            let holder = spawn_latest_row_holder(&f.db, 1, 0, tid, 0.6);
            let reply = rt.block_on(route::handle(box_b.clone(), retry));
            holder.join().unwrap();
            assert_eq!(
                reply.status, 200,
                "tid={tid}: locked retry on Box B must wait in Rust and return 200, never 502/500"
            );
            assert!(
                !has_dispatch_header(&reply),
                "tid={tid}: retry after dispatch must never emit X-Polis-Vote-Dispatch"
            );
            assert_eq!(body_json(&reply)["vote"]["replayed"], true);
            assert_eq!(
                HANDED_BACK.load(Ordering::Relaxed),
                handed_before,
                "tid={tid}: lock contention must never increment handedBack"
            );
        }
        assert_eq!(latest_vote(&mut check, 1, 0, tid), s_disagree);
        assert_eq!(
            history_votes(&mut check, 1, 0, tid),
            [s_agree, s_disagree],
            "tid={tid}: history must keep exactly two rows with zero duplicates"
        );
    }

    // Post-commit star 55P03 must return degraded 200, one row, zero marker.
    check
        .batch_execute(
            "CREATE FUNCTION star_lock_err() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               RAISE EXCEPTION 'star lock error' USING ERRCODE = '55P03';
             END $$;
             CREATE TRIGGER star_lock_err BEFORE INSERT ON stars
               FOR EACH ROW EXECUTE FUNCTION star_lock_err();",
        )
        .unwrap();
    let mut req = f.vote_request(0, 13, VoteChoice::Agree);
    let mut payload: Value = serde_json::from_slice(&req.body).unwrap();
    payload["starred"] = json!(true);
    req.body = serde_json::to_vec(&payload).unwrap();
    let auth = req.headers.get("authorization").unwrap().to_owned();
    req.headers = Headers::from_raw([
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
        ("content-length", &req.body.len().to_string()),
        ("authorization", &auth),
    ]);
    let star_out = rt.block_on(route::handle(box_b, req));
    assert_eq!(star_out.status, 200);
    assert!(!has_dispatch_header(&star_out));
    assert_eq!(body_json(&star_out)["followOn"]["star"], "degraded");
    assert_eq!(history_votes(&mut check, 1, 0, 13), [s_agree]);
}

#[test]
fn locked_latest_row_changed_choice_waits_in_rust_and_keeps_change() {
    let f = LockFixture::new("lock_wait_change");
    let app_wait = f.app_on(f.db.config.clone(), true, false);
    let app_default = f.app_on(f.db.config.clone(), false, false);
    let rt = runtime();
    let mut check = f.db.connect();

    // Test all three choice changes under a 600 ms `FOR UPDATE` holder on both
    // `wait = true` (2.5 s reply budget) and `wait = false` (1.0 s reply budget).
    for (tid, app, initial, changed) in [
        (1, &app_wait, VoteChoice::Agree, VoteChoice::Disagree),
        (2, &app_wait, VoteChoice::Disagree, VoteChoice::Agree),
        (3, &app_wait, VoteChoice::Agree, VoteChoice::Pass),
        (4, &app_default, VoteChoice::Agree, VoteChoice::Disagree),
    ] {
        let first = rt.block_on(route::handle(app.clone(), f.vote_request(0, tid, initial)));
        assert_eq!(first.status, 200);
        let s_initial = i16::try_from(contract::stored_vote(initial)).unwrap();
        let s_changed = i16::try_from(contract::stored_vote(changed)).unwrap();

        let holder = spawn_latest_row_holder(&f.db, 1, 0, tid, 0.6);
        let handed_before = HANDED_BACK.load(Ordering::Relaxed);
        let out = rt.block_on(route::handle(app.clone(), f.vote_request(0, tid, changed)));
        holder.join().unwrap();

        assert_eq!(
            out.status, 200,
            "tid={tid}: genuine changed choice under 600 ms lock must finish 200 in Rust"
        );
        assert!(!has_dispatch_header(&out));
        assert_eq!(body_json(&out)["vote"]["replayed"], false);
        assert_eq!(HANDED_BACK.load(Ordering::Relaxed), handed_before);
        assert_eq!(latest_vote(&mut check, 1, 0, tid), s_changed);
        assert_eq!(
            history_votes(&mut check, 1, 0, tid),
            vec![s_initial, s_changed]
        );
    }

    // Statement 1 (`INSERT INTO votes_latest_unique ... ON CONFLICT DO NOTHING`)
    // blocked by a concurrent uncommitted first-vote INSERT for 500 ms must
    // also wait cleanly inside Rust and store the vote once the holder ends.
    let mut first_holder = f.db.connect();
    let holder_pid: i32 = first_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let first_task = std::thread::spawn(move || {
        let mut tx = first_holder.transaction().unwrap();
        tx.execute(
            "INSERT INTO votes_latest_unique(zid,pid,tid,vote,weight_x_32767,modified)
             VALUES(1, 0, 15, $1, 0, now_as_millis())",
            &[&s_agree],
        )
        .unwrap();
        tx.execute("SELECT pg_sleep(0.5)", &[]).unwrap();
        tx.rollback().unwrap();
    });
    let wait_start = std::time::Instant::now();
    loop {
        let sleeping: bool = check
            .query_one(
                "SELECT COALESCE(wait_event = 'PgSleep', false)
                 FROM pg_stat_activity WHERE pid = $1",
                &[&holder_pid],
            )
            .unwrap()
            .get(0);
        if sleeping {
            break;
        }
        assert!(wait_start.elapsed() < Duration::from_secs(3));
        std::thread::sleep(Duration::from_millis(10));
    }
    let stmt1_out = rt.block_on(route::handle(
        app_wait.clone(),
        f.vote_request(0, 15, VoteChoice::Agree),
    ));
    first_task.join().unwrap();
    assert_eq!(stmt1_out.status, 200);
    assert!(!has_dispatch_header(&stmt1_out));
    assert_eq!(latest_vote(&mut check, 1, 0, 15), s_agree);
    assert_eq!(history_votes(&mut check, 1, 0, 15), vec![s_agree]);
}

#[test]
fn wedged_lock_fails_closed_without_handback_or_stored_row() {
    let f = LockFixture::new("lock_wait_wedged");
    let app_wait = f.app_on(f.db.config.clone(), true, false);
    let app_default = f.app_on(f.db.config.clone(), false, false);
    let rt = runtime();
    let mut check = f.db.connect();

    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let s_disagree = i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap();

    for (tid, app, hold_secs, max_elapsed) in [
        (1, &app_wait, 2.2, Duration::from_millis(2300)),
        (2, &app_default, 1.3, Duration::from_millis(1050)),
    ] {
        assert_eq!(
            rt.block_on(route::handle(
                app.clone(),
                f.vote_request(0, tid, VoteChoice::Agree)
            ))
            .status,
            200
        );
        let holder = spawn_latest_row_holder(&f.db, 1, 0, tid, hold_secs);
        let started = std::time::Instant::now();
        let out = rt.block_on(route::handle(
            app.clone(),
            f.vote_request(0, tid, VoteChoice::Disagree),
        ));
        let elapsed = started.elapsed();

        assert_eq!(
            out.status, 500,
            "tid={tid}: wedged lock past budget must fail closed as unmarked 500"
        );
        assert!(
            !has_dispatch_header(&out),
            "tid={tid}: wedged lock must never hand back to Node"
        );
        assert_eq!(body_json(&out)["error"], "polis_err_vote");
        assert!(
            elapsed < max_elapsed,
            "tid={tid}: wedged lock must stop inside reply budget, took {elapsed:?}"
        );
        assert_eq!(latest_vote(&mut check, 1, 0, tid), s_agree);
        assert_eq!(history_votes(&mut check, 1, 0, tid), vec![s_agree]);

        holder.join().unwrap();

        // Once the wedged holder releases, a subsequent vote succeeds cleanly.
        let after = rt.block_on(route::handle(
            app.clone(),
            f.vote_request(0, tid, VoteChoice::Disagree),
        ));
        assert_eq!(after.status, 200);
        assert_eq!(latest_vote(&mut check, 1, 0, tid), s_disagree);
        assert_eq!(
            history_votes(&mut check, 1, 0, tid),
            vec![s_agree, s_disagree]
        );
    }
}

#[test]
fn dropped_rollback_reply_after_55p03_evicts_socket_and_fails_closed() {
    let f = LockFixture::new("lock_wait_drop_rollback");
    let proxy = CommitProxy::start(f.db.config.get_ports()[0]);
    let app = f.app_on(proxy.config_for(&f.db.config), true, false);
    let rt = runtime();
    let mut check = f.db.connect();

    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let s_disagree = i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap();

    // Seed initial Agree and warm the append pool.
    assert_eq!(
        rt.block_on(route::handle(
            app.clone(),
            f.vote_request(0, 1, VoteChoice::Agree)
        ))
        .status,
        200
    );

    // Hold row lock for 600 ms and arm DropOnRollback so PostgreSQL returns
    // ERROR 55P03 on the first attempt and the proxy drops the socket when
    // Rust sends `ROLLBACK`. Rust must evict the socket and fail closed (202
    // unmarked, zero hand-back, zero blind retry on the broken link).
    let holder = spawn_latest_row_holder(&f.db, 1, 0, 1, 0.6);
    proxy.arm(CommitProxyFault::DropOnRollback);
    let out = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 1, VoteChoice::Disagree),
    ));
    holder.join().unwrap();

    assert_eq!(
        out.status, 202,
        "lost ROLLBACK reply must fail closed as 202 unknown, got {}",
        out.status
    );
    assert!(!has_dispatch_header(&out));
    assert_eq!(body_json(&out)["acceptance"], "unknown");
    assert_eq!(latest_vote(&mut check, 1, 0, 1), s_agree);
    assert_eq!(history_votes(&mut check, 1, 0, 1), vec![s_agree]);

    // The broken socket was evicted from `pool.idle`, so the next vote opens a
    // clean connection and succeeds immediately.
    let next = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 1, VoteChoice::Disagree),
    ));
    assert_eq!(next.status, 200);
    assert_eq!(latest_vote(&mut check, 1, 0, 1), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 1),
        vec![s_agree, s_disagree]
    );
}

#[test]
fn commit_fault_and_deferred_55p03_never_retry_or_hand_back() {
    let f = LockFixture::new("lock_wait_commit_faults");
    let proxy = CommitProxy::start(f.db.config.get_ports()[0]);
    let app = f.app_on(proxy.config_for(&f.db.config), false, false);
    let rt = runtime();
    let mut check = f.db.connect();

    // Subcase A: Deferred trigger raises SQLSTATE 55P03 AT COMMIT TIME.
    // Must execute AT MOST ONCE, return unmarked 202, never retry or hand back.
    check
        .batch_execute(
            "CREATE SEQUENCE test_deferred_attempts START 1;
             CREATE FUNCTION deferred_lock_err() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               PERFORM nextval('test_deferred_attempts');
               RAISE EXCEPTION 'commit-time lock error' USING ERRCODE = '55P03';
             END $$;
             CREATE CONSTRAINT TRIGGER deferred_lock_err
               AFTER INSERT ON votes DEFERRABLE INITIALLY DEFERRED
               FOR EACH ROW EXECUTE FUNCTION deferred_lock_err();",
        )
        .unwrap();
    let deferred = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 1, VoteChoice::Agree),
    ));
    assert_eq!(deferred.status, 202);
    assert!(!has_dispatch_header(&deferred));
    assert_eq!(body_json(&deferred)["acceptance"], "unknown");
    let attempts_a: i64 = check
        .query_one("SELECT last_value FROM test_deferred_attempts", &[])
        .unwrap()
        .get(0);
    assert_eq!(attempts_a, 1, "commit-time 55P03 must never retry");
    check
        .batch_execute(
            "DROP TRIGGER deferred_lock_err ON votes;
             DROP FUNCTION deferred_lock_err();
             DROP SEQUENCE test_deferred_attempts;",
        )
        .unwrap();

    // Subcase B: Connection drops AFTER COMMIT succeeded (`DropAfterCommitAck`).
    proxy.arm(CommitProxyFault::DropAfterCommitAck);
    let lost_ack = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 2, VoteChoice::Agree),
    ));
    assert_eq!(lost_ack.status, 202);
    assert!(!has_dispatch_header(&lost_ack));
    assert_eq!(
        history_votes(&mut check, 1, 0, 2),
        vec![i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap()]
    );

    // Subcase C: COMMIT stalled past 1 s idle_in_transaction_session_timeout (`FATAL 25P03`).
    proxy.arm(CommitProxyFault::HoldCommit(Duration::from_millis(1300)));
    let stalled = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 3, VoteChoice::Agree),
    ));
    assert_eq!(stalled.status, 202);
    assert!(!has_dispatch_header(&stalled));

    // Subcase D: FATAL 57P01 backend termination inside `INSERT INTO votes`.
    check
        .batch_execute(
            "CREATE SEQUENCE test_kill_attempts START 1;
             CREATE FUNCTION kill_backend_on_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               PERFORM nextval('test_kill_attempts');
               PERFORM pg_terminate_backend(pg_backend_pid());
               PERFORM pg_sleep(5);
               RETURN NEW;
             END $$;
             CREATE TRIGGER kill_backend_on_vote
               BEFORE INSERT ON votes FOR EACH ROW EXECUTE FUNCTION kill_backend_on_vote();",
        )
        .unwrap();
    let killed = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 4, VoteChoice::Agree),
    ));
    assert_eq!(killed.status, 202);
    assert!(!has_dispatch_header(&killed));
    let attempts_d: i64 = check
        .query_one("SELECT last_value FROM test_kill_attempts", &[])
        .unwrap()
        .get(0);
    assert_eq!(attempts_d, 1, "mid-statement FATAL must never retry");
    check
        .batch_execute(
            "DROP TRIGGER kill_backend_on_vote ON votes;
             DROP FUNCTION kill_backend_on_vote();
             DROP SEQUENCE test_kill_attempts;",
        )
        .unwrap();

    // Subcase E: Pre-commit non-lock ERROR (`XX000`) -> 500, no retry, no hand-back.
    check
        .batch_execute(
            "CREATE SEQUENCE test_err_attempts START 1;
             CREATE FUNCTION err_on_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               PERFORM nextval('test_err_attempts');
               RAISE EXCEPTION 'non-lock error' USING ERRCODE = 'XX000';
             END $$;
             CREATE TRIGGER err_on_vote
               BEFORE INSERT ON votes FOR EACH ROW EXECUTE FUNCTION err_on_vote();",
        )
        .unwrap();
    let err_out = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 5, VoteChoice::Agree),
    ));
    assert_eq!(err_out.status, 500);
    assert!(!has_dispatch_header(&err_out));
    let attempts_e: i64 = check
        .query_one("SELECT last_value FROM test_err_attempts", &[])
        .unwrap()
        .get(0);
    assert_eq!(attempts_e, 1, "non-lock SQL error must never retry");
    check
        .batch_execute(
            "DROP TRIGGER err_on_vote ON votes;
             DROP FUNCTION err_on_vote();
             DROP SEQUENCE test_err_attempts;",
        )
        .unwrap();
}

#[test]
fn locked_ballot_isolates_append_pool_for_unrelated_votes_comments_and_next_comment() {
    let f = LockFixture::new("lock_wait_isolation");
    let app = f.app_on(f.db.config.clone(), true, true);
    let rt = runtime();
    let mut check = f.db.connect();

    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let s_disagree = i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap();

    assert_eq!(
        rt.block_on(route::handle(
            app.clone(),
            f.vote_request(0, 1, VoteChoice::Agree)
        ))
        .status,
        200
    );
    // Warm read pools once (matching production warm service pools) so the test
    // measures lock-contention isolation rather than cold TCP connect bursts.
    assert_eq!(
        rt.block_on(route::handle(
            app.clone(),
            f.get_request("/api/v3/comments?conversation_id=2fixture")
        ))
        .status,
        200
    );
    assert_eq!(
        rt.block_on(route::handle(
            app.clone(),
            f.get_request("/api/v3/nextComment?conversation_id=2fixture")
        ))
        .status,
        200
    );
    let holder = spawn_latest_row_holder(&f.db, 1, 0, 1, 0.6);

    let alarms_before = ACQUIRE_ALARM_HITS.load(Ordering::Relaxed);
    let started = std::time::Instant::now();
    let (contending, unrelated, comments_out, next_out) = rt.block_on(async {
        // 4 contending votes on the locked ballot (equal to append pool size!)
        // serialize onto <= 1 slot via BallotLocks while 12 unrelated voters,
        // 6 GET /api/v3/comments, and 6 GET /api/v3/nextComment run concurrently.
        let mut locked_tasks = Vec::new();
        for _ in 0..4 {
            let app = app.clone();
            let req = f.vote_request(0, 1, VoteChoice::Disagree);
            locked_tasks.push(tokio::spawn(route::handle(app, req)));
        }
        let mut other_tasks = Vec::new();
        for idx in 1..=12i32 {
            let app = app.clone();
            let req = f.vote_request(idx, idx + 1, VoteChoice::Agree);
            other_tasks.push(tokio::spawn(async move {
                let t0 = std::time::Instant::now();
                let out = route::handle(app, req).await;
                (out, t0.elapsed())
            }));
        }
        // Run 6 GET /api/v3/comments and 6 GET /api/v3/nextComment (2 concurrent
        // streams per route, matching their 2-slot read pools) while the 600 ms
        // vote lock and 4 contending vote writers are active.
        let mut comment_streams = Vec::new();
        let mut next_streams = Vec::new();
        for _ in 0..2 {
            let app_c = app.clone();
            let req_c = f.get_request("/api/v3/comments?conversation_id=2fixture");
            comment_streams.push(tokio::spawn(async move {
                let mut results = Vec::new();
                for _ in 0..3 {
                    let t0 = std::time::Instant::now();
                    let out = route::handle(
                        app_c.clone(),
                        Request {
                            method: req_c.method.clone(),
                            target: req_c.target.clone(),
                            headers: req_c.headers.clone(),
                            body: Vec::new(),
                        },
                    )
                    .await;
                    results.push((out, t0.elapsed()));
                }
                results
            }));
            let app_n = app.clone();
            let req_n = f.get_request("/api/v3/nextComment?conversation_id=2fixture");
            next_streams.push(tokio::spawn(async move {
                let mut results = Vec::new();
                for _ in 0..3 {
                    let t0 = std::time::Instant::now();
                    let out = route::handle(
                        app_n.clone(),
                        Request {
                            method: req_n.method.clone(),
                            target: req_n.target.clone(),
                            headers: req_n.headers.clone(),
                            body: Vec::new(),
                        },
                    )
                    .await;
                    results.push((out, t0.elapsed()));
                }
                results
            }));
        }

        let mut other_res = Vec::new();
        for t in other_tasks {
            other_res.push(t.await.unwrap());
        }
        let mut comment_res = Vec::new();
        for t in comment_streams {
            comment_res.extend(t.await.unwrap());
        }
        let mut next_res = Vec::new();
        for t in next_streams {
            next_res.extend(t.await.unwrap());
        }
        let mut locked_res = Vec::new();
        for t in locked_tasks {
            locked_res.push(t.await.unwrap());
        }
        (locked_res, other_res, comment_res, next_res)
    });
    let total_elapsed = started.elapsed();
    holder.join().unwrap();

    // Unrelated votes, comments, and nextComment must all finish 200 BEFORE the
    // 600 ms lock even releases — proving zero append-pool starvation!
    for (i, (out, dt)) in unrelated.iter().enumerate() {
        assert_eq!(out.status, 200, "unrelated voter {} failed", i + 1);
        assert!(
            *dt < Duration::from_millis(400),
            "unrelated voter {} waited {dt:?} (must finish while 600 ms lock is held)",
            i + 1
        );
    }
    for (i, (out, dt)) in comments_out.iter().enumerate() {
        assert_eq!(out.status, 200, "comments read {i} failed");
        assert!(
            *dt < Duration::from_millis(400),
            "comments read {i} took {dt:?}"
        );
    }
    for (i, (out, dt)) in next_out.iter().enumerate() {
        assert_eq!(out.status, 200, "nextComment read {i} failed");
        assert!(
            *dt < Duration::from_millis(400),
            "nextComment read {i} took {dt:?}"
        );
    }

    // All 4 contending requests finish 200 once the 600 ms lock clears, with
    // exactly 1 fresh append and 3 deduplicated replays (exact 2 history rows!).
    let mut fresh = 0usize;
    let mut replayed = 0usize;
    for (i, out) in contending.iter().enumerate() {
        assert_eq!(out.status, 200, "contending vote {i} must return 200");
        assert!(!has_dispatch_header(out));
        if body_json(out)["vote"]["replayed"] == true {
            replayed += 1;
        } else {
            fresh += 1;
        }
    }
    assert_eq!((fresh, replayed), (1, 3));
    assert!(
        total_elapsed < Duration::from_millis(1200),
        "all 28 concurrent operations must settle cleanly, took {total_elapsed:?}"
    );
    assert_eq!(ACQUIRE_ALARM_HITS.load(Ordering::Relaxed), alarms_before);
    assert_eq!(latest_vote(&mut check, 1, 0, 1), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 1),
        vec![s_agree, s_disagree]
    );
    let other_count: i64 = check
        .query_one(
            "SELECT count(*) FROM votes_latest_unique WHERE zid=1 AND pid BETWEEN 1 AND 12 AND vote=$1",
            &[&s_agree],
        )
        .unwrap()
        .get(0);
    assert_eq!(other_count, 12);

    // Per-ballot lock table must self-clean to 0 entries once all tasks drop.
    assert_eq!(app.post_votes.as_ref().unwrap().ballots.len(), 0);
}
