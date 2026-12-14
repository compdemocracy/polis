#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Live PostgreSQL tests for confirmed pre-commit lock-timeout recovery on
//! `POST /api/v3/votes`:
//! 1. Holding `votes_latest_unique` `FOR UPDATE` past the 100 ms lock bound
//!    (600 ms holder) triggers a confirmed pre-commit rollback (`SQLSTATE 55P03`),
//!    emits `502` with `X-Polis-Vote-Dispatch: not-started` and zero rows stored
//!    by Rust, and lets Node's upsert wait out the lock and keep the voter's
//!    changed choice across agree, disagree, and pass transitions.
//! 2. Unknown `COMMIT` failures (including a deferred trigger raising `55P03`
//!    at `COMMIT` time, a dropped `COMMIT` acknowledgement, a stalled `COMMIT`,
//!    and a mid-statement `FATAL 57P01` backend termination) NEVER emit
//!    `X-Polis-Vote-Dispatch: not-started`.
//! 3. Cross-box retries (Box A confirmed lock abort -> Box B Node / Box B Rust
//!    writer; Box A committed `202` unknown -> Box B Rust writer / Box B Node
//!    for same-choice and changed-choice follow-ups) preserve the expected final
//!    choice and vote history.
//! 4. Contention on one locked ballot row does not starve unrelated voters on
//!    the 4-slot append pool.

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

fn is_not_started_handback(out: &Outgoing) -> bool {
    out.status == 502
        && out
            .headers
            .iter()
            .any(|(k, v)| k == "X-Polis-Vote-Dispatch" && v == "not-started")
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
             INSERT INTO comments(zid,tid,pid,uid,txt,lang,created)
               SELECT 1, t, 0, 1, 'Statement ' || t, 'en', 1700000000000 + t
               FROM generate_series(1, 25) t;
             ALTER TABLE comments ENABLE TRIGGER USER;
             INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
               VALUES(1,'test',1,0,'{\"comment-priorities\":{\"1\":2}}');",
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

    fn app_on(&self, pg_cfg: postgres::Config) -> Arc<App> {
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
            reads: db::Pool::new(connector(), read_limits()),
            admins: Vec::new(),
            priorities: Arc::new(writer_priorities::Cache::default()),
            follow_on: Arc::new(FollowOnLane::default()),
            identity_no_write: false,
            identity_reads: None,
            first_contact: None,
            wait: false,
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
}

/// Runs Node's exact `INSERT INTO votes ... RETURNING *` statement (which
/// invokes rule `on_vote_insert_update_unique_table`: `ON CONFLICT DO UPDATE`
/// without any 100 ms lock timeout), using the shared storage convention.
fn node_upsert_vote(c: &mut Client, zid: i32, pid: i32, tid: i32, choice: VoteChoice) {
    let storage = i16::try_from(contract::stored_vote(choice)).unwrap();
    c.query_one(
        "INSERT INTO votes (pid, zid, tid, vote, weight_x_32767, high_priority, created)
         VALUES ($1, $2, $3, $4, 0, false, default) RETURNING created",
        &[&pid, &zid, &tid, &storage],
    )
    .unwrap();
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

/// Minimal PostgreSQL wire proxy to inject `COMMIT`-phase faults without
/// touching pre-commit statements.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitProxyFault {
    None,
    HoldCommit(Duration),
    DropAfterCommitAck,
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
                && std::str::from_utf8(&payload)
                    .is_ok_and(|q| q.trim_end_matches('\0').eq_ignore_ascii_case("COMMIT"))
            {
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
fn locked_latest_row_changed_choice_hands_back_after_rollback_and_node_upsert_keeps_change() {
    let f = LockFixture::new("lock_abort_change");
    let app = f.app_on(f.db.config.clone());
    let rt = runtime();
    let mut check = f.db.connect();

    // Exercise all three choice changes (Agree -> Disagree, Disagree -> Agree,
    // Agree -> Pass) under a 600 ms `FOR UPDATE` lock on `votes_latest_unique`.
    for (tid, initial, changed) in [
        (1, VoteChoice::Agree, VoteChoice::Disagree),
        (2, VoteChoice::Disagree, VoteChoice::Agree),
        (3, VoteChoice::Agree, VoteChoice::Pass),
    ] {
        let first = rt.block_on(route::handle(app.clone(), f.vote_request(0, tid, initial)));
        assert_eq!(first.status, 200, "initial vote tid={tid} must succeed");
        let initial_stored = i16::try_from(contract::stored_vote(initial)).unwrap();
        let changed_stored = i16::try_from(contract::stored_vote(changed)).unwrap();
        assert_eq!(latest_vote(&mut check, 1, 0, tid), initial_stored);
        assert_eq!(history_votes(&mut check, 1, 0, tid), vec![initial_stored]);

        let holder = spawn_latest_row_holder(&f.db, 1, 0, tid, 0.6);
        let unlisted_before = UNLISTED_HANDED_BACK.load(Ordering::Relaxed);
        let started = std::time::Instant::now();
        let out = rt.block_on(route::handle(app.clone(), f.vote_request(0, tid, changed)));
        let elapsed = started.elapsed();

        // Rust MUST bound contention (~100 ms lock_timeout), roll back cleanly,
        // emit `502` marked `X-Polis-Vote-Dispatch: not-started` (NEVER 500!),
        // and leave both tables completely untouched before Node runs.
        assert!(
            is_not_started_handback(&out),
            "tid={tid}: expected 502 not-started hand-back on 55P03, got {} {:?}",
            out.status,
            out.headers
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "tid={tid}: lock abort must stay bounded near 100 ms, took {elapsed:?}"
        );
        assert_eq!(
            UNLISTED_HANDED_BACK.load(Ordering::Relaxed),
            unlisted_before,
            "lock timeout hand-back must not increment unlisted counter"
        );
        assert_eq!(
            latest_vote(&mut check, 1, 0, tid),
            initial_stored,
            "confirmed rollback must leave old choice intact"
        );
        assert_eq!(
            history_votes(&mut check, 1, 0, tid),
            vec![initial_stored],
            "confirmed rollback must store zero history rows"
        );

        // Node receives the marked hand-back while the 600 ms holder is STILL
        // holding the lock, waits for release, and commits the changed choice.
        let mut node = f.db.connect();
        node_upsert_vote(&mut node, 1, 0, tid, changed);
        holder.join().unwrap();

        assert_eq!(
            latest_vote(&mut check, 1, 0, tid),
            changed_stored,
            "Node fallback must keep the voter's new choice for tid={tid}"
        );
        assert_eq!(
            history_votes(&mut check, 1, 0, tid),
            vec![initial_stored, changed_stored],
            "history must contain exact initial + changed rows for tid={tid}"
        );
    }

    // Statement 1 (`INSERT INTO votes_latest_unique ... ON CONFLICT DO NOTHING`)
    // hitting 55P03 on a brand-new key held uncommitted by another transaction
    // must also roll back cleanly and hand back marked `not-started`.
    let mut first_holder = f.db.connect();
    let holder_pid: i32 = first_holder
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let stored_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let first_task = std::thread::spawn(move || {
        let mut tx = first_holder.transaction().unwrap();
        tx.execute(
            "INSERT INTO votes_latest_unique(zid,pid,tid,vote,weight_x_32767,modified)
             VALUES(1, 0, 10, $1, 0, now_as_millis())",
            &[&stored_agree],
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
        app.clone(),
        f.vote_request(0, 10, VoteChoice::Agree),
    ));
    assert!(
        is_not_started_handback(&stmt1_out),
        "Statement 1 55P03 must also hand back marked not-started, got {}",
        stmt1_out.status
    );
    first_task.join().unwrap();
    assert!(
        history_votes(&mut check, 1, 0, 10).is_empty(),
        "rolled-back Statement 1 abort must leave zero rows"
    );
}

#[test]
fn commit_fault_and_deferred_55p03_never_hand_back_as_not_started() {
    let f = LockFixture::new("lock_abort_unknown_commit");
    let proxy = CommitProxy::start(f.db.config.get_ports()[0]);
    let app = f.app_on(proxy.config_for(&f.db.config));
    let rt = runtime();
    let mut check = f.db.connect();

    // Subcase A: Deferred trigger raises SQLSTATE 55P03 AT COMMIT TIME (`tx.commit()`).
    // Even though the code is 55P03, it occurs during COMMIT — NEVER a hand-back!
    check
        .batch_execute(
            "CREATE FUNCTION deferred_lock_err() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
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
    assert_eq!(
        deferred.status, 202,
        "commit-time 55P03 must return 202 unknown, never 502"
    );
    assert!(
        !has_dispatch_header(&deferred),
        "commit-time failure must never emit X-Polis-Vote-Dispatch"
    );
    assert_eq!(body_json(&deferred)["acceptance"], "unknown");
    check
        .batch_execute(
            "DROP TRIGGER deferred_lock_err ON votes; DROP FUNCTION deferred_lock_err();",
        )
        .unwrap();

    // Subcase B: Connection drops AFTER COMMIT succeeded (`DropAfterCommitAck`).
    // Must stay 202 unknown with zero hand-back header while row IS committed.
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
    // Must stay 202 unknown with zero hand-back header.
    proxy.arm(CommitProxyFault::HoldCommit(Duration::from_millis(1300)));
    let stalled = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 3, VoteChoice::Agree),
    ));
    assert_eq!(stalled.status, 202);
    assert!(!has_dispatch_header(&stalled));

    // Subcase D: FATAL 57P01 backend termination inside `INSERT INTO votes`.
    // `parsed_severity()` is FATAL (not ERROR), so never handed back.
    check
        .batch_execute(
            "CREATE FUNCTION kill_backend_on_vote() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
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
    assert!(matches!(killed.status, 202 | 500));
    assert!(!has_dispatch_header(&killed));
    check
        .batch_execute(
            "DROP TRIGGER kill_backend_on_vote ON votes; DROP FUNCTION kill_backend_on_vote();",
        )
        .unwrap();
}

#[test]
fn cross_box_retries_after_lock_abort_and_unknown_202_preserve_final_choice_and_history() {
    let f = LockFixture::new("lock_abort_cross_box");
    let proxy_a = CommitProxy::start(f.db.config.get_ports()[0]);
    // Box A talks through proxy_a (to inject committed-202 faults cleanly);
    // Box B is an independent `App` with its own connection pools on the same DB.
    let box_a = f.app_on(proxy_a.config_for(&f.db.config));
    let box_b = f.app_on(f.db.config.clone());
    let rt = runtime();
    let mut check = f.db.connect();

    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let s_disagree = i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap();
    let s_pass = i16::try_from(contract::stored_vote(VoteChoice::Pass)).unwrap();

    // Case A1: Confirmed 55P03 on Box A -> hand-back to Node (on Box A or Box B)
    // while lock is still held -> Node waits, commits changed choice.
    assert_eq!(
        rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, 1, VoteChoice::Agree)
        ))
        .status,
        200
    );
    let holder_a1 = spawn_latest_row_holder(&f.db, 1, 0, 1, 0.6);
    let ab_a1 = rt.block_on(route::handle(
        box_a.clone(),
        f.vote_request(0, 1, VoteChoice::Disagree),
    ));
    assert!(is_not_started_handback(&ab_a1));
    let mut node_b = f.db.connect();
    node_upsert_vote(&mut node_b, 1, 0, 1, VoteChoice::Disagree);
    holder_a1.join().unwrap();
    assert_eq!(latest_vote(&mut check, 1, 0, 1), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 1),
        vec![s_agree, s_disagree]
    );

    // Case A2: Confirmed 55P03 on Box A -> lock clears -> retry lands on Box B Rust writer.
    assert_eq!(
        rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, 2, VoteChoice::Agree)
        ))
        .status,
        200
    );
    let holder_a2 = spawn_latest_row_holder(&f.db, 1, 0, 2, 0.4);
    let ab_a2 = rt.block_on(route::handle(
        box_a.clone(),
        f.vote_request(0, 2, VoteChoice::Disagree),
    ));
    assert!(is_not_started_handback(&ab_a2));
    holder_a2.join().unwrap();
    let retry_b2 = rt.block_on(route::handle(
        box_b.clone(),
        f.vote_request(0, 2, VoteChoice::Disagree),
    ));
    assert_eq!(retry_b2.status, 200);
    assert_eq!(body_json(&retry_b2)["vote"]["replayed"], false);
    assert_eq!(latest_vote(&mut check, 1, 0, 2), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 2),
        vec![s_agree, s_disagree]
    );

    // Case B1: Box A commits Disagree and drops ACK -> 202 unknown; client
    // retries identical Disagree once onto Box B Rust writer -> Rust suppresses
    // duplicate (`replayed: true`), keeping 1 latest choice and 2 history rows.
    assert_eq!(
        rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, 3, VoteChoice::Agree)
        ))
        .status,
        200
    );
    proxy_a.arm(CommitProxyFault::DropAfterCommitAck);
    let unk_b1 = rt.block_on(route::handle(
        box_a.clone(),
        f.vote_request(0, 3, VoteChoice::Disagree),
    ));
    assert_eq!(unk_b1.status, 202);
    assert!(!has_dispatch_header(&unk_b1));
    let retry_b1 = rt.block_on(route::handle(
        box_b.clone(),
        f.vote_request(0, 3, VoteChoice::Disagree),
    ));
    assert_eq!(retry_b1.status, 200);
    assert_eq!(body_json(&retry_b1)["vote"]["replayed"], true);
    assert_eq!(latest_vote(&mut check, 1, 0, 3), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 3),
        vec![s_agree, s_disagree]
    );

    // Case B2: Box A commits Disagree and drops ACK -> 202 unknown; client
    // retries identical Disagree once onto Box B Node -> Node appends history
    // while keeping latest choice == Disagree (exact documented Node behavior).
    assert_eq!(
        rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, 4, VoteChoice::Agree)
        ))
        .status,
        200
    );
    proxy_a.arm(CommitProxyFault::DropAfterCommitAck);
    let unk_b2 = rt.block_on(route::handle(
        box_a.clone(),
        f.vote_request(0, 4, VoteChoice::Disagree),
    ));
    assert_eq!(unk_b2.status, 202);
    assert!(!has_dispatch_header(&unk_b2));
    node_upsert_vote(&mut node_b, 1, 0, 4, VoteChoice::Disagree);
    assert_eq!(latest_vote(&mut check, 1, 0, 4), s_disagree);
    assert_eq!(
        history_votes(&mut check, 1, 0, 4),
        vec![s_agree, s_disagree, s_disagree]
    );

    // Case B3: Box A commits Disagree and drops ACK -> 202 unknown; voter then
    // sends changed choice Pass onto Box B Rust writer -> Box B commits Pass.
    assert_eq!(
        rt.block_on(route::handle(
            box_a.clone(),
            f.vote_request(0, 5, VoteChoice::Agree)
        ))
        .status,
        200
    );
    proxy_a.arm(CommitProxyFault::DropAfterCommitAck);
    let unk_b3 = rt.block_on(route::handle(
        box_a.clone(),
        f.vote_request(0, 5, VoteChoice::Disagree),
    ));
    assert_eq!(unk_b3.status, 202);
    let next_b3 = rt.block_on(route::handle(
        box_b.clone(),
        f.vote_request(0, 5, VoteChoice::Pass),
    ));
    assert_eq!(next_b3.status, 200);
    assert_eq!(body_json(&next_b3)["vote"]["replayed"], false);
    assert_eq!(latest_vote(&mut check, 1, 0, 5), s_pass);
    assert_eq!(
        history_votes(&mut check, 1, 0, 5),
        vec![s_agree, s_disagree, s_pass]
    );
}

#[test]
fn locked_ballot_does_not_starve_other_voters_on_append_pool() {
    let f = LockFixture::new("lock_abort_pool_isolation");
    let app = f.app_on(f.db.config.clone());
    let rt = runtime();
    let mut check = f.db.connect();

    // Seed ballot (zid=1, pid=0, tid=1) with Agree so it can be held FOR UPDATE.
    assert_eq!(
        rt.block_on(route::handle(
            app.clone(),
            f.vote_request(0, 1, VoteChoice::Agree)
        ))
        .status,
        200
    );
    let holder = spawn_latest_row_holder(&f.db, 1, 0, 1, 0.6);

    let alarms_before = ACQUIRE_ALARM_HITS.load(Ordering::Relaxed);
    let started = std::time::Instant::now();
    let (contending, unrelated) = rt.block_on(async {
        // 4 concurrent requests on the locked ballot (equal to append pool size!)
        // plus 12 concurrent votes on unrelated ballots `(pid=1..=12, tid=2..=13)`.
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
            other_tasks.push(tokio::spawn(route::handle(app, req)));
        }
        let mut locked_out = Vec::new();
        for t in locked_tasks {
            locked_out.push(t.await.unwrap());
        }
        let mut other_out = Vec::new();
        for t in other_tasks {
            other_out.push(t.await.unwrap());
        }
        (locked_out, other_out)
    });
    let elapsed = started.elapsed();
    holder.join().unwrap();

    assert_eq!(contending.len(), 4);
    for (i, out) in contending.iter().enumerate() {
        assert!(
            is_not_started_handback(out),
            "contending vote {i} must hand back marked not-started, got {}",
            out.status
        );
    }
    assert_eq!(unrelated.len(), 12);
    for (i, out) in unrelated.iter().enumerate() {
        assert_eq!(
            out.status,
            200,
            "unrelated voter {} must not be starved by locked ballot",
            i + 1
        );
    }
    assert!(
        elapsed < Duration::from_millis(800),
        "all 16 concurrent votes must finish cleanly well inside reply deadline, took {elapsed:?}"
    );
    assert_eq!(
        ACQUIRE_ALARM_HITS.load(Ordering::Relaxed),
        alarms_before,
        "100 ms lock bound must prevent append-pool acquire alarms"
    );

    // Every unrelated vote must be durably stored with exact storage agree.
    let s_agree = i16::try_from(contract::stored_vote(VoteChoice::Agree)).unwrap();
    let other_count: i64 = check
        .query_one(
            "SELECT count(*) FROM votes_latest_unique WHERE zid=1 AND pid BETWEEN 1 AND 12 AND vote=$1",
            &[&s_agree],
        )
        .unwrap()
        .get(0);
    assert_eq!(other_count, 12);

    // Once the holder releases, the previously locked ballot succeeds in Rust!
    let recovered = rt.block_on(route::handle(
        app.clone(),
        f.vote_request(0, 1, VoteChoice::Disagree),
    ));
    assert_eq!(recovered.status, 200);
    assert_eq!(
        latest_vote(&mut check, 1, 0, 1),
        i16::try_from(contract::stored_vote(VoteChoice::Disagree)).unwrap()
    );
}
