#![cfg(feature = "db-tests")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `admit_then`: the caller's statements inside the admission transaction,
//! after the person's rows and before COMMIT.
#[path = "support/admission.rs"]
mod support;
use polis_auth::{Uid, admission::*};
use postgres::error::SqlState;
use std::{
    sync::{Mutex, MutexGuard, mpsc},
    thread,
    time::{Duration, Instant},
};
use support::*;

/// The participant-number lock is keyed by the conversation number, not by
/// the schema each fixture makes, so every test here (all in conversation 1)
/// would contend for one lock and, at a 100 ms bound, fail for another test's
/// hold. They run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The vote writer's first-contact bounds: a 100 ms lock wait, one second per
/// statement and idle, two seconds in all.
const BOUNDS: Bounds = Bounds {
    statement: Duration::from_millis(1000),
    lock: Duration::from_millis(100),
    idle: Duration::from_millis(1000),
    transaction: Duration::from_millis(2000),
};

/// A table the callback writes, referencing the person admission created.
fn with_callback_rows(f: &mut Fixture) {
    f.db.batch_execute(
        "CREATE TABLE callback_rows(zid int, pid int, uid int references users(uid), \
         foreign key(zid,pid) references participants(zid,pid))",
    )
    .unwrap();
}

fn count(f: &mut Fixture, table: &str) -> i64 {
    f.db.query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .unwrap()
        .get(0)
}

fn write_row(tx: &mut postgres::Transaction<'_>, a: &Admitted) -> Result<(), postgres::Error> {
    tx.execute(
        "INSERT INTO callback_rows(zid,pid,uid) VALUES(1,$1,$2)",
        &[&(a.pid.0 as i32), &a.uid.0],
    )
    .map(|_| ())
}

#[test]
fn a_failing_callback_leaves_no_user_extended_row_or_participant() {
    let _serial = serial();
    let mut f = Fixture::new();
    with_callback_rows(&mut f);
    let mut calls = 0;
    let result = admit_then(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, a| {
            calls += 1;
            write_row(tx, a).unwrap();
            Err::<(), _>("the caller's own failure")
        },
    );
    assert_eq!(result, Err(ThenError::Callback("the caller's own failure")));
    assert_eq!(calls, 1);
    f.assert_clean();
    assert_eq!(count(&mut f, "callback_rows"), 0);
}

#[test]
fn a_unique_violation_in_the_callback_is_returned_once_and_not_retried() {
    let _serial = serial();
    let mut f = Fixture::new();
    f.db.batch_execute(
        "CREATE TABLE callback_unique(k int unique); INSERT INTO callback_unique VALUES(7)",
    )
    .unwrap();
    let mut calls = 0;
    let result = admit_then(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, _| {
            calls += 1;
            tx.execute("INSERT INTO callback_unique VALUES(7)", &[])
        },
    );
    match result {
        Err(ThenError::Callback(error)) => {
            assert_eq!(error.code(), Some(&SqlState::UNIQUE_VIOLATION));
        }
        other => panic!("expected the callback's unique violation, got {other:?}"),
    }
    assert_eq!(
        calls, 1,
        "a callback's unique violation must not be retried"
    );
    f.assert_clean();
}

#[test]
fn the_participant_number_lock_is_held_through_the_callback_until_commit() {
    let _serial = serial();
    let mut f = Fixture::new();
    let mut first = f.connect();
    let (entered, paused) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let creator = thread::spawn(move || {
        admit_then(
            &mut first,
            &request(Identity::Anonymous),
            &BOUNDS,
            |_, a| {
                entered.send(()).unwrap();
                held.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok::<_, ()>(a.pid)
            },
        )
    });
    paused.recv_timeout(Duration::from_secs(5)).unwrap();
    // The first creator is inside its callback, its participant written.
    let mut probe = f.connect();
    assert!(
        !probe
            .query_one("SELECT pg_try_advisory_xact_lock(873791983,1)", &[])
            .unwrap()
            .get::<_, bool>(0),
        "the participant-number lock must still be held inside the callback"
    );
    let mut second = f.connect();
    let started = Instant::now();
    let waited = admit_within(&mut second, &request(Identity::Anonymous), &BOUNDS);
    let elapsed = started.elapsed();
    assert_eq!(waited, Err(Error::Unavailable));
    assert!(
        elapsed >= BOUNDS.lock && elapsed < Duration::from_millis(900),
        "the second creator must wait for the lock and give up at its bound: {elapsed:?}"
    );
    release.send(()).unwrap();
    let Ok(Then::Created { admitted, value }) = creator.join().unwrap() else {
        panic!("the paused creator must commit");
    };
    assert_eq!(value, admitted.pid);
    // After the commit the second creator gets the next number.
    let later = admit_within(&mut second, &request(Identity::Anonymous), &BOUNDS)
        .unwrap()
        .unwrap();
    assert_ne!(later.pid, admitted.pid);
    assert_eq!(count(&mut f, "participants"), 2);
}

#[test]
fn the_callback_sees_the_created_ids_and_its_row_commits_with_the_person() {
    let _serial = serial();
    let mut f = Fixture::new();
    with_callback_rows(&mut f);
    let result = admit_then(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, a| {
            write_row(tx, a)?;
            // The person's rows are visible to the callback's own statements.
            tx.query_one(
                "SELECT pid FROM participants WHERE zid=1 AND uid=$1",
                &[&a.uid.0],
            )?
            .try_get::<_, i32>(0)
        },
    );
    let Ok(Then::Created { admitted, value }) = result else {
        panic!("expected a created person, got {result:?}");
    };
    assert!(admitted.new_user && admitted.new_participant);
    assert_eq!(value, admitted.pid.0 as i32);
    assert_eq!(f.counts(), vec![4, 1, 1, 0, 0]);
    let row =
        f.db.query_one("SELECT pid, uid FROM callback_rows WHERE zid=1", &[])
            .unwrap();
    assert_eq!(row.get::<_, i32>(0), admitted.pid.0 as i32);
    assert_eq!(row.get::<_, i32>(1), admitted.uid.0);
}

#[test]
fn a_failed_commit_is_commit_unknown_with_the_transaction_id() {
    let _serial = serial();
    let mut f = Fixture::new();
    f.db.batch_execute("CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'commit fault'; END $$; CREATE CONSTRAINT TRIGGER fail_commit AFTER INSERT ON participants DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit()").unwrap();
    let result = admit_then(&mut f.db, &request(Identity::Anonymous), &BOUNDS, |_, _| {
        Ok::<_, ()>(())
    });
    let Err(ThenError::CommitUnknown { transaction }) = result else {
        panic!("expected an unknown commit, got {result:?}");
    };
    // The id is the one `txid_status` answers about.
    let status: Option<String> =
        f.db.query_one("SELECT txid_status($1)", &[&transaction])
            .unwrap()
            .get(0);
    assert_eq!(status.as_deref(), Some("aborted"));
    f.assert_clean();
}

#[test]
fn an_existing_participant_does_not_run_the_callback_and_nothing_is_written() {
    let _serial = serial();
    let mut f = Fixture::new();
    let member = polis_auth::admission::admit(&mut f.db, &request(Identity::Account(Uid(2))))
        .unwrap()
        .unwrap();
    let before = f.counts();
    let mut calls = 0;
    let result = admit_then(
        &mut f.db,
        &request(Identity::Account(Uid(2))),
        &BOUNDS,
        |_, _| {
            calls += 1;
            Ok::<_, ()>(())
        },
    );
    let Ok(Then::NotCreated(Some(found))) = result else {
        panic!("expected the existing member, got {result:?}");
    };
    assert_eq!((found.uid, found.pid), (member.uid, member.pid));
    assert!(!found.new_user && !found.new_participant);
    // An entry that does not create finds nobody: the callback does not run.
    let mut r = request(Identity::Anonymous);
    r.entry = Entry::Participation {
        create_if_missing: false,
    };
    let nobody = admit_then(&mut f.db, &r, &BOUNDS, |_, _| {
        calls += 1;
        Ok::<_, ()>(())
    });
    assert_eq!(nobody, Ok(Then::NotCreated(None)));
    assert_eq!(calls, 0);
    assert_eq!(f.counts(), before);
}

#[test]
fn the_statement_bound_applies_to_the_callbacks_statements() {
    let _serial = serial();
    let mut f = Fixture::new();
    let bounds = Bounds {
        statement: Duration::from_millis(200),
        ..BOUNDS
    };
    let started = Instant::now();
    let result = admit_then(
        &mut f.db,
        &request(Identity::Anonymous),
        &bounds,
        |tx, _| tx.execute("SELECT pg_sleep(2)", &[]),
    );
    match result {
        Err(ThenError::Callback(error)) => {
            assert_eq!(error.code(), Some(&SqlState::QUERY_CANCELED));
        }
        other => panic!("expected the callback's statement to be cut, got {other:?}"),
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    f.assert_clean();
}

#[test]
fn a_callback_that_swallows_a_statement_error_is_not_reported_as_committed() {
    let _serial = serial();
    let mut f = Fixture::new();
    let result = admit_then(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, _| {
            assert!(tx.execute("SELECT 1/0", &[]).is_err());
            Ok::<_, ()>(())
        },
    );
    assert_eq!(result, Err(ThenError::Unavailable));
    f.assert_clean();
}

#[test]
fn the_claim_comes_after_the_transaction_id_read() {
    let _serial = serial();
    let mut f = Fixture::new();
    // A callback that leaves the transaction aborted: the transaction id read
    // that follows it fails, so the claim is never called and nothing commits.
    let mut claimed = false;
    let result = admit_then_claimed(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, _| {
            let _ = tx.execute("SELECT 1/0", &[]);
            Ok::<_, &str>(())
        },
        |_| {
            claimed = true;
            Ok(())
        },
    );
    assert!(matches!(result, Err(ThenError::Unavailable)), "{result:?}");
    assert!(!claimed);
    assert_eq!(count(&mut f, "participants"), 0);
}

#[test]
fn a_refused_claim_rolls_everything_back_and_an_accepted_one_commits() {
    let _serial = serial();
    let mut f = Fixture::new();
    with_callback_rows(&mut f);
    let refused = admit_then_claimed(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, a| write_row(tx, a).map_err(|_| "write"),
        |_| Err("abandoned"),
    );
    assert_eq!(refused, Err(ThenError::Callback("abandoned")));
    assert_eq!(count(&mut f, "participants"), 0);
    assert_eq!(count(&mut f, "callback_rows"), 0);

    let mut seen = None;
    let accepted = admit_then_claimed(
        &mut f.db,
        &request(Identity::Anonymous),
        &BOUNDS,
        |tx, a| write_row(tx, a).map(|()| a.pid.0).map_err(|_| "write"),
        |pid| {
            seen = Some(*pid);
            Ok(())
        },
    );
    let Ok(Then::Created { admitted, value }) = accepted else {
        panic!("expected a created person, got {accepted:?}");
    };
    assert_eq!(seen, Some(value));
    assert_eq!(value, admitted.pid.0);
    assert_eq!(count(&mut f, "participants"), 1);
    assert_eq!(count(&mut f, "callback_rows"), 1);
}

#[test]
fn a_commit_killed_by_idle_in_transaction_timeout_closes_the_client() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::Duration;

    let _serial = serial();
    let mut f = Fixture::new();
    let search_path: String = f.db.query_one("SHOW search_path", &[]).unwrap().get(0);
    let cfg: postgres::Config = std::env::var("POLIS_AUTH_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let upstream_port = cfg.get_ports()[0];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    std::thread::spawn(move || {
        let Ok((mut client, _)) = listener.accept() else {
            return;
        };
        let Ok(mut server) = TcpStream::connect(("127.0.0.1", upstream_port)) else {
            return;
        };
        let mut len_buf = [0u8; 4];
        if client.read_exact(&mut len_buf).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len - 4];
        if client.read_exact(&mut body).is_err() {
            return;
        }
        if server.write_all(&len_buf).is_err() || server.write_all(&body).is_err() {
            return;
        }
        let mut cw = client.try_clone().unwrap();
        let mut sr = server.try_clone().unwrap();
        let back = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = sr.read(&mut buf) {
                if n == 0 || cw.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            let _ = cw.shutdown(std::net::Shutdown::Both);
        });
        let mut hdr = [0u8; 5];
        while !stop_bg.load(Ordering::Relaxed) && client.read_exact(&mut hdr).is_ok() {
            let plen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            let mut payload = vec![0u8; plen - 4];
            if client.read_exact(&mut payload).is_err() {
                break;
            }
            if hdr[0] == b'Q'
                && payload
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or(&[])
                    .trim_ascii()
                    .eq_ignore_ascii_case(b"COMMIT")
            {
                // Hold COMMIT past the 200 ms idle_in_transaction_session_timeout.
                std::thread::sleep(Duration::from_millis(600));
            }
            if server.write_all(&hdr).is_err() || server.write_all(&payload).is_err() {
                break;
            }
        }
        let _ = server.shutdown(std::net::Shutdown::Both);
        let _ = back.join();
    });

    let dbname = cfg.get_dbname().unwrap_or("postgres");
    let proxy_cfg: postgres::Config =
        format!("postgres://postgres@127.0.0.1:{proxy_port}/{dbname}?sslmode=disable")
            .parse()
            .unwrap();
    let mut proxied = proxy_cfg.connect(postgres::NoTls).unwrap();
    proxied
        .batch_execute(&format!("SET search_path TO {search_path}"))
        .unwrap();
    let short_bounds = Bounds {
        statement: Duration::from_secs(1),
        lock: Duration::from_millis(100),
        idle: Duration::from_millis(200),
        transaction: Duration::from_secs(2),
    };
    let result = admit_then_claimed(
        &mut proxied,
        &request(Identity::Anonymous),
        &short_bounds,
        |_, _| Ok::<_, &str>(()),
        |_| Ok(()),
    );
    stop.store(true, Ordering::Relaxed);
    drop(f);
    assert!(
        matches!(result, Err(ThenError::CommitUnknown { .. })),
        "expected CommitUnknown after FATAL 25P03, got {result:?}"
    );
    assert!(
        proxied.is_closed(),
        "failed COMMIT after FATAL 25P03 must leave client.is_closed() == true so pools evict it"
    );
}

#[test]
fn a_commit_killed_by_idle_timeout_with_withheld_fin_does_not_hang_teardown() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let _serial = serial();
    let mut f = Fixture::new();
    let search_path: String = f.db.query_one("SHOW search_path", &[]).unwrap().get(0);
    let cfg: postgres::Config = std::env::var("POLIS_AUTH_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let upstream_port = cfg.get_ports()[0];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    std::thread::spawn(move || {
        let Ok((mut client, _)) = listener.accept() else {
            return;
        };
        let _ = client.set_nodelay(true);
        let Ok(mut server) = TcpStream::connect(("127.0.0.1", upstream_port)) else {
            return;
        };
        let _ = server.set_nodelay(true);
        let mut len_buf = [0u8; 4];
        if client.read_exact(&mut len_buf).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len - 4];
        if client.read_exact(&mut body).is_err() {
            return;
        }
        if server.write_all(&len_buf).is_err() || server.write_all(&body).is_err() {
            return;
        }
        let mut cw = client.try_clone().unwrap();
        let mut sr = server.try_clone().unwrap();
        let saw_fatal = Arc::new(AtomicBool::new(false));
        let saw_fatal_back = saw_fatal.clone();
        let stop_back = stop_bg.clone();
        let back = std::thread::spawn(move || {
            let mut hdr = [0u8; 5];
            while sr.read_exact(&mut hdr).is_ok() {
                let plen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                if plen < 4 {
                    break;
                }
                let mut payload = vec![0u8; plen - 4];
                if sr.read_exact(&mut payload).is_err() {
                    break;
                }
                let is_25p03 = hdr[0] == b'E' && payload.windows(5).any(|w| w == b"25P03");
                if cw.write_all(&hdr).is_err() || cw.write_all(&payload).is_err() {
                    break;
                }
                if is_25p03 {
                    // Forward FATAL 25P03, then withhold TCP FIN to simulate a stalled peer.
                    saw_fatal_back.store(true, Ordering::SeqCst);
                    while !stop_back.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    return;
                }
            }
            if !saw_fatal_back.load(Ordering::SeqCst) {
                let _ = cw.shutdown(std::net::Shutdown::Both);
            }
        });
        let mut hdr = [0u8; 5];
        while !stop_bg.load(Ordering::Relaxed) && client.read_exact(&mut hdr).is_ok() {
            let plen = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if plen < 4 {
                break;
            }
            let mut payload = vec![0u8; plen - 4];
            if client.read_exact(&mut payload).is_err() {
                break;
            }
            if saw_fatal.load(Ordering::SeqCst) {
                // Silently ACK any follow-up ROLLBACK without answering or closing.
                while !stop_bg.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(25));
                }
                break;
            }
            if hdr[0] == b'Q'
                && payload
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or(&[])
                    .trim_ascii()
                    .eq_ignore_ascii_case(b"COMMIT")
            {
                std::thread::sleep(Duration::from_millis(500));
            }
            if server.write_all(&hdr).is_err() || server.write_all(&payload).is_err() {
                break;
            }
        }
        let _ = server.shutdown(std::net::Shutdown::Both);
        let _ = back.join();
    });

    let dbname = cfg.get_dbname().unwrap_or("postgres");
    let proxy_cfg: postgres::Config =
        format!("postgres://postgres@127.0.0.1:{proxy_port}/{dbname}?sslmode=disable")
            .parse()
            .unwrap();
    let mut proxied = proxy_cfg.connect(postgres::NoTls).unwrap();
    proxied.set_io_timeout(Some(Duration::from_secs(5)));
    proxied
        .batch_execute(&format!("SET search_path TO {search_path}"))
        .unwrap();
    let short_bounds = Bounds {
        statement: Duration::from_secs(1),
        lock: Duration::from_millis(100),
        idle: Duration::from_millis(200),
        transaction: Duration::from_secs(2),
    };
    let started = Instant::now();
    let result = admit_then_claimed(
        &mut proxied,
        &request(Identity::Anonymous),
        &short_bounds,
        |_, _| Ok::<_, &str>(()),
        |_| Ok(()),
    );
    let elapsed = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    drop(f);
    assert!(
        matches!(result, Err(ThenError::CommitUnknown { .. })),
        "expected CommitUnknown after FATAL 25P03, got {result:?}"
    );
    assert!(
        proxied.is_closed(),
        "client must be closed immediately after FATAL 25P03"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "teardown after FATAL 25P03 with withheld FIN must not hang for bounds.io (5 s): took {elapsed:?}"
    );
}

#[test]
fn a_non_fatal_commit_error_with_stalled_rollback_bounds_teardown_and_closes_client() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let _serial = serial();
    let mut f = Fixture::new();
    f.db.batch_execute(
        "CREATE FUNCTION fail_commit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'commit fault'; END $$;
         CREATE CONSTRAINT TRIGGER fail_commit AFTER INSERT ON participants
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fail_commit()",
    )
    .unwrap();
    let search_path: String = f.db.query_one("SHOW search_path", &[]).unwrap().get(0);
    let cfg: postgres::Config = std::env::var("POLIS_AUTH_TEST_DATABASE_URL")
        .unwrap()
        .parse()
        .unwrap();
    let upstream_port = cfg.get_ports()[0];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let saw_rollback = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let saw_rollback_bg = saw_rollback.clone();
    std::thread::spawn(move || {
        let Ok((mut client, _)) = listener.accept() else {
            return;
        };
        let _ = client.set_nodelay(true);
        let Ok(mut server) = TcpStream::connect(("127.0.0.1", upstream_port)) else {
            return;
        };
        let _ = server.set_nodelay(true);
        let mut len_buf = [0u8; 4];
        if client.read_exact(&mut len_buf).is_err() {
            return;
        }
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len - 4];
        if client.read_exact(&mut body).is_err() {
            return;
        }
        if server.write_all(&len_buf).is_err() || server.write_all(&body).is_err() {
            return;
        }
        let mut cw = client.try_clone().unwrap();
        let mut sr = server.try_clone().unwrap();
        let stop_back = stop_bg.clone();
        let saw_rollback_back = saw_rollback_bg.clone();
        let back = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = sr.read(&mut buf) {
                if n == 0
                    || saw_rollback_back.load(Ordering::SeqCst)
                    || stop_back.load(Ordering::Relaxed)
                {
                    break;
                }
                if cw.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            if !saw_rollback_back.load(Ordering::SeqCst) {
                let _ = cw.shutdown(std::net::Shutdown::Both);
            }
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
            let is_rollback = hdr[0] == b'Q'
                && payload
                    .split(|&b| b == 0)
                    .next()
                    .unwrap_or(&[])
                    .trim_ascii()
                    .eq_ignore_ascii_case(b"ROLLBACK");
            if is_rollback {
                saw_rollback_bg.store(true, Ordering::SeqCst);
                // Hold the socket open silently without replying or closing so
                // the 50 ms ROLLBACK deadline must cut teardown short.
                while !stop_bg.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(25));
                }
                break;
            }
            if server.write_all(&hdr).is_err() || server.write_all(&payload).is_err() {
                break;
            }
        }
        let _ = server.shutdown(std::net::Shutdown::Both);
        let _ = back.join();
    });

    let dbname = cfg.get_dbname().unwrap_or("postgres");
    let proxy_cfg: postgres::Config =
        format!("postgres://postgres@127.0.0.1:{proxy_port}/{dbname}?sslmode=disable")
            .parse()
            .unwrap();
    let mut proxied = proxy_cfg.connect(postgres::NoTls).unwrap();
    proxied.set_io_timeout(Some(Duration::from_secs(5)));
    proxied
        .batch_execute(&format!("SET search_path TO {search_path}"))
        .unwrap();
    let started = Instant::now();
    let result = admit_then_claimed(
        &mut proxied,
        &request(Identity::Anonymous),
        &BOUNDS,
        |_, _| Ok::<_, &str>(()),
        |_| Ok(()),
    );
    let elapsed = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    drop(f);
    assert!(
        matches!(result, Err(ThenError::CommitUnknown { .. })),
        "expected CommitUnknown after deferred COMMIT error, got {result:?}"
    );
    assert!(
        saw_rollback.load(Ordering::SeqCst),
        "non-fatal COMMIT error must enter the bounded ROLLBACK branch"
    );
    assert!(
        proxied.is_closed(),
        "stalled ROLLBACK must close the client via close_now"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "non-fatal COMMIT error with stalled ROLLBACK must stay within 50 ms bound, not 5 s io timeout: took {elapsed:?}"
    );
}
