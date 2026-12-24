//! The observer against a throwaway PostgreSQL 17 and the math job daemon's
//! worker (`tests/support`): the votes' identity read in the sample's own
//! transaction is the daemon's; each refusal has its fixed reason and a
//! refused pair is never judged; a mixed pair (Python's row one update ahead
//! of the job) is never judged; duplicates and missing updates are counted
//! apart; the program is off unless switched on and refuses a login that
//! lacks a privilege, naming it; and the program stalled in its read, in its
//! calculation and with its output held changes nothing the daemon does.
//!
//! Run with `POLIS_JOBS_TEST_DATABASE_URL` (see `tests/support`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use polis_math_observer::{Bounds, Observer, Settings, Timeouts, votes};
use polis_pca_kmeans::votes::StorageConvention;
use polis_pca_kmeans::{Pid, Tid, Vote, VoteChoice};
use polis_queue_adapter::jobs::math::admission::Manifest;
use polis_queue_adapter::jobs::math::steps::{ResultRef, RunRecord};
use polis_queue_adapter::jobs::math::store::put_input;
use polis_queue_adapter::math::votes::{ReadLimits, read_votes_up_to};
use postgres::{Client, NoTls};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{
    Db, ENV, LABEL, LOGIN, Recording, Replay, VW, ZID, host, observer_settings, url_for,
};

fn sample_with(r: &Replay, settings: &Settings) -> Value {
    r.sample(&mut Observer::default(), settings)
        .expect("a fresh observer always prints")
}

fn sample(r: &Replay) -> Value {
    sample_with(r, &observer_settings())
}

/// A line of a pair that was refused before it was judged: not compared,
/// nothing found, nothing flagged.
fn never_judged(line: &Value, reason: &str, field: Option<&str>) {
    assert_eq!(line["verdict"], "not_compared", "{line}");
    assert_eq!(line["reason"], reason, "{line}");
    assert_eq!(line["reason_field"].as_str(), field, "{line}");
    assert!(line["cells_unverified"].is_null(), "{line}");
    assert!(line["failures"].is_null(), "{line}");
    assert!(
        line["facts"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null),
        "{line}"
    );
    assert!(
        line["max_abs_error"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_null),
        "{line}"
    );
    assert_eq!(line["priorities"]["reason"], "not_judged", "{line}");
}

fn compared(line: &Value) {
    assert!(
        matches!(
            line["verdict"].as_str(),
            Some("identical" | "within_bounds" | "differs")
        ),
        "{line}"
    );
    assert_eq!(line["cells_unverified"], true, "{line}");
    assert!(
        line["facts"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_boolean),
        "{line}"
    );
}

#[test]
fn the_votes_identity_read_in_the_sample_is_the_daemons() {
    let mut db = Db::new();
    let vote = |pid, tid, choice, created| Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    };
    db.store_comments(&[(0, 0), (1, 0)]);
    // An exact duplicate, a revote and a vote after T among them.
    db.store_votes(&[
        vote(0, 0, VoteChoice::Agree, 10),
        vote(0, 0, VoteChoice::Agree, 10),
        vote(0, 1, VoteChoice::Disagree, 11),
        vote(0, 1, VoteChoice::Pass, 12),
        vote(0, 0, VoteChoice::Disagree, 99),
    ]);
    let mut client = Client::connect(&url_for(&db.name, LOGIN), NoTls).unwrap();
    let daemons = read_votes_up_to(&mut client, ZID, 12, &ReadLimits::default()).unwrap();
    let mut tx = client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .unwrap();
    let ours = votes::read_in(
        &mut tx,
        ZID,
        12,
        100,
        Instant::now() + Duration::from_secs(30),
    )
    .unwrap();
    tx.commit().unwrap();
    assert_eq!(ours, daemons);
    assert_eq!((ours.identity.rows, ours.identity.exact_duplicates), (4, 1));
    // The bound refuses before it keeps a page.
    let mut tx = client.build_transaction().read_only(true).start().unwrap();
    assert!(matches!(
        votes::read_in(
            &mut tx,
            ZID,
            12,
            3,
            Instant::now() + Duration::from_secs(30)
        ),
        Err(votes::VotesFailure::TooMany)
    ));
}

#[test]
fn each_refusal_has_its_fixed_reason_and_a_mixed_pair_is_never_judged() {
    // No chain yet: nothing to pair.
    let empty = Db::new();
    let line = Observer::default()
        .observe(&observer_settings(), ZID, || empty.observer_client())
        .unwrap();
    let line: Value = serde_json::from_str(&line).unwrap();
    never_judged(&line, "no_active_chain", Some("math_pca"));
    assert!(line["job_id"].is_null(), "{line}");
    drop(empty);

    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    for n in 0..3 {
        let update = r.update(n);
        let line = sample(&r);
        if !r.in_moderation_window(&update) {
            compared(&line);
        }
    }
    let base = sample(&r);
    compared(&base);
    assert_eq!(base["math_tick"], 2);

    // A mixed pair: Python's row one update ahead of the job.
    let next = recording.update(3);
    r.python_writes(&next);
    let line = sample(&r);
    never_judged(&line, "python_moved", Some("ahead"));
    assert_eq!(
        line["math_tick"], 2,
        "the job's update, not Python's: {line}"
    );
    assert_eq!(line["job_id"], base["job_id"]);
    r.daemon_runs();
    let line = sample(&r);
    assert_eq!(line["math_tick"], 3);
    let window = r.in_moderation_window(&next);
    if !window {
        compared(&line);
    }
    let base = line;

    // Python's row gone.
    r.db.su
        .execute("DELETE FROM math_main WHERE zid=$1", &[&ZID])
        .unwrap();
    never_judged(&sample(&r), "python_absent", None);
    r.db.python_document(next.update, next.t, &next.document);
    assert_eq!(sample(&r)["verdict"], base["verdict"]);

    // Python's row at the same tick, changed since the update was admitted.
    r.db.su
        .execute(
            "UPDATE math_main SET caching_tick=caching_tick+1 WHERE zid=$1",
            &[&ZID],
        )
        .unwrap();
    never_judged(&sample(&r), "digest_mismatch", Some("capture"));
    r.db.su
        .execute(
            "UPDATE math_main SET caching_tick=caching_tick-1 WHERE zid=$1",
            &[&ZID],
        )
        .unwrap();
    assert_eq!(sample(&r)["verdict"], base["verdict"]);

    // Moderation changed between: a comment moderated out that Python has
    // not polled. Never built, never judged.
    if !window {
        let row =
            r.db.su
                .query_one(
                    "SELECT tid, mod FROM comments WHERE zid=$1 AND mod<>-1 ORDER BY tid LIMIT 1",
                    &[&ZID],
                )
                .unwrap();
        let (tid, was): (i32, i32) = (row.get(0), row.get(1));
        r.db.moderate(tid, -1);
        never_judged(&sample(&r), "moderation_changed", None);
        r.db.moderate(tid, was);
        assert_eq!(sample(&r)["verdict"], base["verdict"]);
    }

    // Each bound.
    let bounded = |bounds: Bounds| Settings {
        bounds,
        ..observer_settings()
    };
    for (bounds, field) in [
        (
            Bounds {
                document_bytes: 1000,
                ..Bounds::default()
            },
            "document",
        ),
        (
            Bounds {
                cells: 10,
                ..Bounds::default()
            },
            "cells",
        ),
        (
            Bounds {
                votes: 10,
                ..Bounds::default()
            },
            "votes",
        ),
    ] {
        never_judged(
            &sample_with(&r, &bounded(bounds)),
            "over_bound",
            Some(field),
        );
    }

    // A lock wait past the transaction's own lock timeout.
    let mut holder = Client::connect(&url_for(&r.db.name, "postgres"), NoTls).unwrap();
    let mut held = holder.transaction().unwrap();
    held.batch_execute("LOCK TABLE math_job_chains IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let quick = Settings {
        timeouts: Timeouts {
            lock: Duration::from_millis(200),
            ..Timeouts::default()
        },
        ..observer_settings()
    };
    let began = Instant::now();
    never_judged(&sample_with(&r, &quick), "read_timeout", None);
    assert!(began.elapsed() < Duration::from_secs(5));
    held.rollback().unwrap();
    drop(holder);

    // A vote at or before T that the run did not read.
    let t3 = sample(&r)["t"].as_i64().unwrap();
    let row =
        r.db.su
            .query_one(
                "SELECT pid, tid, vote FROM votes WHERE zid=$1 AND created<=$2 LIMIT 1",
                &[&ZID, &t3],
            )
            .unwrap();
    let (pid, tid, stored): (i32, i32, i16) = (row.get(0), row.get(1), row.get(2));
    let choice = StorageConvention::CURRENT
        .decode(Some(i32::from(stored)))
        .unwrap();
    r.db.store_votes(&[Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created: t3 - 1,
    }]);
    let last = (pid, tid);
    never_judged(&sample(&r), "votes_moved", None);
    r.db.su
        .execute(
            "DELETE FROM votes WHERE ctid = (SELECT ctid FROM votes WHERE zid=$1 AND pid=$2 AND tid=$3 AND created=$4 LIMIT 1)",
            &[&ZID, &last.0, &last.1, &(t3 - 1)],
        )
        .unwrap();
    assert_eq!(sample(&r)["verdict"], base["verdict"]);

    // A result whose bytes are not the digest the update names it by.
    let kmeans: (uuid::Uuid, Vec<u8>) = {
        let row =
            r.db.su
                .query_one(
                    "SELECT r.job_id, r.output FROM math_job_results r JOIN math_job_chains c
                 ON c.env=r.env AND c.root_job_id=r.root_job_id
                 WHERE c.kind='math_kmeans' AND r.order_key=3",
                    &[],
                )
                .unwrap();
        (row.get(0), row.get(1))
    };
    let mut changed = kmeans.1.clone();
    changed.push(b' ');
    r.db.su
        .execute(
            "UPDATE math_job_results SET output=$2, output_sha256=encode(sha256($2),'hex') WHERE job_id=$1",
            &[&kmeans.0, &changed],
        )
        .unwrap();
    never_judged(&sample(&r), "digest_mismatch", Some("math_kmeans"));
    r.db.su
        .execute(
            "UPDATE math_job_results SET output=$2, output_sha256=encode(sha256($2),'hex') WHERE job_id=$1",
            &[&kmeans.0, &kmeans.1],
        )
        .unwrap();
    assert_eq!(sample(&r)["verdict"], base["verdict"]);

    // A result the update names, removed (as the removal pass removes one).
    r.db.su
        .execute(
            "DELETE FROM math_job_results WHERE job_id IN (SELECT r.job_id FROM math_job_results r
             JOIN math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id
             WHERE c.kind='math_pca' AND r.order_key=3)",
            &[],
        )
        .unwrap();
    never_judged(&sample(&r), "result_removed", Some("math_pca"));
}

#[test]
fn duplicates_and_missing_updates_are_counted_apart() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    let settings = observer_settings();
    let mut observer = Observer::default();
    r.update(0);
    assert!(r.sample(&mut observer, &settings).is_some());
    // The same update again: no line, one duplicate.
    assert!(r.sample(&mut observer, &settings).is_none());
    assert_eq!(observer.counters.duplicate, 1);
    // Two updates with no sample between them: one missing.
    r.update(1);
    r.update(2);
    let line = r.sample(&mut observer, &settings).unwrap();
    assert_eq!(line["math_tick"], 2);
    let c = &observer.counters;
    assert_eq!((c.samples, c.lines, c.duplicate, c.missing), (3, 2, 1, 1));
    let counts: Value = serde_json::from_str(&c.line()).unwrap();
    assert_eq!(counts["event"], "math_shadow_document_counts");
    assert_eq!(counts["missing"], 1);
    assert_eq!(counts["duplicate"], 1);
    // A transient refusal is no final word on its update: the next sample of
    // the same update is judged, not counted a duplicate.
    let mut transient = Observer::default();
    let refused = transient.observe(&settings, ZID, || anyhow::bail!("no connection"));
    let refused: Value = serde_json::from_str(&refused.unwrap()).unwrap();
    assert_eq!(refused["reason"], "no_connection");
    assert!(r.sample(&mut transient, &settings).is_some());
    assert!(r.sample(&mut transient, &settings).is_none());
}

fn observer_command(db_name: &str, user: &str, at: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_polis-math-observer"));
    cmd.env_clear()
        .env("POLIS_MATH_OBSERVER", "1")
        .env(
            "POLIS_MATH_OBSERVER_DATABASE_URL",
            format!("postgresql://{user}@{at}/{db_name}"),
        )
        .env("POLIS_MATH_OBSERVER_TRANSPORT", "loopback")
        .args([
            "--env",
            support::ENV,
            "--math-env",
            LABEL,
            "--conversations",
            "1",
        ]);
    cmd
}

#[test]
fn off_unless_switched_on() {
    // Nothing listens on port 1: a connection would fail loudly.
    let out = Command::new(env!("CARGO_BIN_EXE_polis-math-observer"))
        .env_clear()
        .env(
            "POLIS_MATH_OBSERVER_DATABASE_URL",
            "postgresql://nobody@127.0.0.1:1/none",
        )
        .env("POLIS_MATH_OBSERVER_TRANSPORT", "loopback")
        .args([
            "--env",
            "test",
            "--math-env",
            "prod",
            "--conversations",
            "1",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("off"));
    for value in ["0", "", "true"] {
        let out = Command::new(env!("CARGO_BIN_EXE_polis-math-observer"))
            .env_clear()
            .env("POLIS_MATH_OBSERVER", value)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{value}");
    }
}

#[test]
fn a_login_that_lacks_a_privilege_is_refused_at_start_and_named() {
    let db = Db::new();
    let mut admin = Client::connect(&support::admin_url(), NoTls).unwrap();
    let role = format!("observer_lacking_{}", std::process::id());
    let mut su = Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    admin
        .batch_execute(&format!(
            "DROP ROLE IF EXISTS {role}; CREATE ROLE {role} LOGIN"
        ))
        .unwrap();
    su.batch_execute(&format!(
        "GRANT USAGE ON SCHEMA public TO {role};
         GRANT SELECT ON math_job_chains, math_job_results, math_job_inputs, math_main, votes TO {role};
         GRANT SELECT(zid,tid,is_meta) ON comments TO {role};"
    ))
    .unwrap();
    let out = observer_command(&db.name, &role, &host())
        .args(["--rounds", "1", "--pace-ms", "0"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("math_shadow_document_not_started"), "{err}");
    assert!(err.contains("SELECT on public.comments(mod)"), "{err}");
    // The math login itself starts, samples and stops after one round.
    let out = observer_command(&db.name, LOGIN, &host())
        .args(["--rounds", "1", "--pace-ms", "0"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0]["reason"], "no_active_chain");
    assert_eq!(lines[1]["event"], "math_shadow_document_counts");
    su.batch_execute(&format!("REVOKE ALL ON ALL TABLES IN SCHEMA public FROM {role}; REVOKE USAGE ON SCHEMA public FROM {role}"))
        .unwrap();
    drop(su);
    drop(db);
    admin
        .batch_execute(&format!("DROP ROLE IF EXISTS {role}"))
        .unwrap();
}

/// A TCP proxy between the observer and PostgreSQL that the test controls:
/// it can hold everything the server sends on the connection where the
/// observer's sample begins reading (the observer stalled in its read, its
/// transaction open), and stop the observer's process the moment it ends a
/// connection (stalled in its calculation: the sample's connection is
/// closed before it computes).
#[derive(Default)]
struct Controls {
    hold_armed: AtomicBool,
    holding: AtomicBool,
    held: AtomicUsize,
    stop_armed: AtomicBool,
    stopped: AtomicBool,
    pid: AtomicU32,
    connections: AtomicUsize,
}

fn proxy(target: String) -> (u16, Arc<Controls>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let controls = Arc::new(Controls::default());
    let c = controls.clone();
    std::thread::spawn(move || {
        for (i, client) in listener.incoming().enumerate() {
            let Ok(client) = client else { return };
            let Ok(server) = TcpStream::connect(&target) else {
                continue;
            };
            c.connections.fetch_add(1, Ordering::SeqCst);
            let (c1, c2) = (c.clone(), c.clone());
            let (mut from_client, mut to_server) =
                (client.try_clone().unwrap(), server.try_clone().unwrap());
            let (mut from_server, mut to_client) = (server, client);
            std::thread::spawn(move || {
                // The client's frames: the startup message, then a type byte
                // and a length each.
                let mut buffer = Vec::new();
                let mut started = false;
                let mut chunk = [0u8; 16384];
                while let Ok(n) = from_client.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..n]);
                    loop {
                        let (head, at) = if started { (5, 1) } else { (4, 0) };
                        if buffer.len() < head {
                            break;
                        }
                        let len =
                            u32::from_be_bytes(buffer[at..at + 4].try_into().unwrap()) as usize;
                        let whole = at + len;
                        if buffer.len() < whole {
                            break;
                        }
                        let frame: Vec<u8> = buffer.drain(..whole).collect();
                        if started {
                            let kind = frame[0];
                            if matches!(kind, b'P' | b'Q')
                                && frame.windows(15).any(|w| w == b"math_job_chains")
                                && c1.hold_armed.swap(false, Ordering::SeqCst)
                            {
                                c1.held.store(i, Ordering::SeqCst);
                                c1.holding.store(true, Ordering::SeqCst);
                            }
                            if kind == b'X' && c1.stop_armed.swap(false, Ordering::SeqCst) {
                                let pid = c1.pid.load(Ordering::SeqCst).to_string();
                                assert!(
                                    Command::new("kill")
                                        .args(["-STOP", &pid])
                                        .status()
                                        .unwrap()
                                        .success()
                                );
                                c1.stopped.store(true, Ordering::SeqCst);
                            }
                        }
                        started = true;
                        if to_server.write_all(&frame).is_err() {
                            return;
                        }
                    }
                }
                let _ = to_server.shutdown(std::net::Shutdown::Both);
            });
            std::thread::spawn(move || {
                let mut chunk = [0u8; 16384];
                while let Ok(n) = from_server.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    while c2.holding.load(Ordering::SeqCst) && c2.held.load(Ordering::SeqCst) == i {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if to_client.write_all(&chunk[..n]).is_err() {
                        break;
                    }
                }
                let _ = to_client.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    (port, controls)
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < limit, "waited {limit:?} for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads the observer's standard output, or, while `paused`, does not.
fn reader(child: &mut Child) -> (Arc<Mutex<Vec<String>>>, Arc<AtomicBool>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let paused = Arc::new(AtomicBool::new(false));
    let out = child.stdout.take().unwrap();
    let (to, pause) = (lines.clone(), paused.clone());
    std::thread::spawn(move || {
        let mut out = BufReader::new(out);
        loop {
            while pause.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut line = String::new();
            match out.read_line(&mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => to.lock().unwrap().push(line),
            }
        }
    });
    (lines, paused)
}

fn line_of(lines: &Arc<Mutex<Vec<String>>>, tick: usize) -> bool {
    lines.lock().unwrap().iter().any(|l| {
        serde_json::from_str::<Value>(l)
            .is_ok_and(|v| v["event"] == "math_shadow_document" && v["math_tick"] == tick)
    })
}

fn observer_backends(su: &mut Client) -> i64 {
    su.query_one(
        "SELECT count(*) FROM pg_stat_activity WHERE application_name=$1",
        &[&polis_math_observer::APPLICATION_NAME],
    )
    .unwrap()
    .get(0)
}

#[test]
fn a_stalled_observer_changes_nothing_the_daemon_does() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    r.update(0);
    let (port, controls) = proxy(host());
    let at = format!("127.0.0.1:{port}");
    // Paced: after each sample it waits 1.5 s with no connection open.
    let mut child = observer_command(&r.db.name, LOGIN, &at)
        .args(["--pace-ms", "1500", "--rounds", "0"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // A separate process.
    assert_ne!(child.id(), std::process::id());
    controls.pid.store(child.id(), Ordering::SeqCst);
    let (lines, _) = reader(&mut child);
    wait_for("a first line", Duration::from_secs(60), || {
        line_of(&lines, 0)
    });
    let mut su = Client::connect(&url_for(&r.db.name, "postgres"), NoTls).unwrap();

    // Stalled in its read, its transaction open, while the daemon runs.
    controls.hold_armed.store(true, Ordering::SeqCst);
    wait_for("the held read", Duration::from_secs(60), || {
        controls.holding.load(Ordering::SeqCst)
    });
    let open: i64 = su
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name=$1 AND xact_start IS NOT NULL",
            &[&polis_math_observer::APPLICATION_NAME],
        )
        .unwrap()
        .get(0);
    assert_eq!(open, 1, "the observer's sample holds its transaction open");
    for n in 1..=2 {
        r.update(n);
    }
    controls.holding.store(false, Ordering::SeqCst);

    // Stalled in its calculation: stopped the moment a sample of a new
    // update closes its connection, while the daemon runs. The proof that
    // it was stopped after its read and before its line: once it goes on,
    // the line of that update appears with no new connection made.
    let mut n = 2;
    let mut proven = false;
    for _ in 0..6 {
        n += 1;
        r.update(n);
        controls.stop_armed.store(true, Ordering::SeqCst);
        wait_for("the stopped observer", Duration::from_secs(60), || {
            controls.stopped.swap(false, Ordering::SeqCst)
        });
        wait_for(
            "the observer's backend to end",
            Duration::from_secs(10),
            || observer_backends(&mut su) == 0,
        );
        let at_stop = (
            lines.lock().unwrap().len(),
            controls.connections.load(Ordering::SeqCst),
        );
        let printed_before = line_of(&lines, n);
        r.update(n + 1);
        assert_eq!(
            lines.lock().unwrap().len(),
            at_stop.0,
            "the stopped observer printed"
        );
        assert_eq!(observer_backends(&mut su), 0);
        assert!(
            Command::new("kill")
                .args(["-CONT", &child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        n += 1;
        if printed_before {
            continue;
        }
        wait_for("the stopped sample's line", Duration::from_secs(60), || {
            line_of(&lines, n - 1) || line_of(&lines, n)
        });
        if line_of(&lines, n - 1) && controls.connections.load(Ordering::SeqCst) == at_stop.1 {
            proven = true;
            break;
        }
    }
    assert!(proven, "never stopped between a sample's read and its line");
    child.kill().unwrap();
    child.wait().unwrap();

    // Its output held: a second observer, unpaced, that nobody reads, so
    // its pipe fills and it waits on its own output, while the daemon runs.
    // Ninety-nine conversations with no chain beside the one: a line each,
    // every pass, so the pipe fills within a pass.
    let many: Vec<String> = (1..=100).map(|z| z.to_string()).collect();
    let mut child = observer_command(&r.db.name, LOGIN, &at)
        .args([
            "--pace-ms",
            "0",
            "--rounds",
            "0",
            "--conversations",
            &many.join(","),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (lines, paused) = reader(&mut child);
    wait_for("its first line", Duration::from_secs(60), || {
        !lines.lock().unwrap().is_empty()
    });
    paused.store(true, Ordering::SeqCst);
    let mut last = controls.connections.load(Ordering::SeqCst);
    let mut quiet_since = Instant::now();
    wait_for(
        "the observer to wait on its output",
        Duration::from_secs(180),
        || {
            let now = controls.connections.load(Ordering::SeqCst);
            if now != last {
                last = now;
                quiet_since = Instant::now();
            }
            quiet_since.elapsed() > Duration::from_secs(3)
        },
    );
    assert_eq!(
        observer_backends(&mut su),
        0,
        "it waits on its output with no connection open"
    );
    let newest = n + 2;
    for m in n + 1..=newest {
        r.update(m);
    }
    assert_eq!(
        controls.connections.load(Ordering::SeqCst),
        last,
        "it waited on its output throughout"
    );
    paused.store(false, Ordering::SeqCst);
    let daemon = r.daemon_line();
    wait_for("the newest update's line", Duration::from_secs(60), || {
        lines.lock().unwrap().iter().any(|l| {
            serde_json::from_str::<Value>(l)
                .is_ok_and(|v| v["job_id"] == daemon["job_id"] && v["math_tick"] == newest)
        })
    });
    child.kill().unwrap();
    child.wait().unwrap();

    // Every pass ran its job to success (`Replay::update` holds it), and the
    // daemon committed the same results as a run with no observer at all.
    let observed = r.db.results();
    drop(su);
    drop(r);
    let mut alone = Replay::new(&recording, &VW);
    for m in 0..=newest {
        alone.update(m);
    }
    assert_eq!(alone.db.results(), observed);
    println!(
        "a stalled observer: {} updates, the same results as with no observer",
        newest + 1
    );
}

// ---- the cases of the independent read ----

/// The newest result of `kind` at the update `tick`: its job and the run
/// record it names.
fn result_of(r: &mut Replay, kind: &str, tick: i64) -> (uuid::Uuid, Option<String>) {
    let row =
        r.db.su
            .query_one(
                "SELECT r.job_id, r.input_digest FROM math_job_results r JOIN math_job_chains c
                 ON c.env=r.env AND c.root_job_id=r.root_job_id WHERE c.kind=$1 AND r.order_key=$2",
                &[&kind, &tick],
            )
            .unwrap();
    (row.get(0), row.get(1))
}

/// Names `digest` as the run record of the result `job`.
fn link(r: &mut Replay, job: uuid::Uuid, digest: Option<&str>) {
    let n =
        r.db.su
            .execute(
                "UPDATE math_job_results SET input_digest=$2 WHERE job_id=$1",
                &[&job, &digest],
            )
            .unwrap();
    assert_eq!(n, 1);
}

/// A stored input, by its digest.
fn input_of(r: &mut Replay, digest: &str) -> Vec<u8> {
    r.db.su
        .query_one(
            "SELECT body FROM math_job_inputs WHERE digest=$1",
            &[&digest],
        )
        .unwrap()
        .get(0)
}

/// The pair is formed only from the three runs of one update: each result's
/// own run record, of its kind and its code; the manifest each run names, of
/// the same update; and the links between them. The independent read found
/// the PCA's run never read: a k-means result whose run was the
/// representativeness run's, a PCA result with no run, and update 3 with
/// update 2's PCA run were all judged. Each is refused, and the pair is
/// judged again once its link is restored.
#[test]
fn the_three_runs_of_one_update_and_their_links_or_no_pair() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    for n in 0..3 {
        r.update(n);
    }
    // Update 2's PCA run record and the manifest it names, for the last case.
    let (_, old_run) = result_of(&mut r, "math_pca", 2);
    let old_run = old_run.unwrap();
    let old_body = input_of(&mut r, &old_run);
    let old_manifest = serde_json::from_slice::<Value>(&old_body).unwrap()["manifest_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_manifest_body = input_of(&mut r, &old_manifest);
    r.update(3);
    let base = sample(&r);
    assert_eq!(base["math_tick"], 3);
    let (repness, repness_run) = result_of(&mut r, "math_repness", 3);
    let (kmeans, kmeans_run) = result_of(&mut r, "math_kmeans", 3);
    let (pca, pca_run) = result_of(&mut r, "math_pca", 3);
    let judged_again = |r: &Replay| assert_eq!(sample(r)["verdict"], base["verdict"]);

    // The k-means result linked to the representativeness run.
    link(&mut r, kmeans, repness_run.as_deref());
    never_judged(&sample(&r), "digest_mismatch", Some("kmeans_run_record"));
    link(&mut r, kmeans, kmeans_run.as_deref());
    judged_again(&r);

    // A PCA result with no run record, and one with the k-means' run.
    link(&mut r, pca, None);
    never_judged(&sample(&r), "digest_mismatch", Some("pca_run_record"));
    link(&mut r, pca, kmeans_run.as_deref());
    never_judged(&sample(&r), "digest_mismatch", Some("pca_run_record"));

    // Update 3's PCA result with update 2's PCA run (its run record and
    // manifest stored again, as the removal pass may have removed them).
    for (digest, body) in [(&old_run, &old_body), (&old_manifest, &old_manifest_body)] {
        r.db.su
            .execute(
                "INSERT INTO math_job_inputs(env,zid,digest,body) SELECT env,zid,$1,$2
                 FROM math_job_results WHERE job_id=$3 ON CONFLICT DO NOTHING",
                &[digest, body, &pca],
            )
            .unwrap();
    }
    assert_ne!(Some(&old_run), pca_run.as_ref());
    link(&mut r, pca, Some(&old_run));
    never_judged(&sample(&r), "not_the_update", Some("pca_manifest"));
    link(&mut r, pca, pca_run.as_deref());
    judged_again(&r);

    // The representativeness result with the k-means run.
    link(&mut r, repness, kmeans_run.as_deref());
    never_judged(&sample(&r), "digest_mismatch", Some("repness_run_record"));
    link(&mut r, repness, repness_run.as_deref());
    judged_again(&r);
}

/// The line of one sample with Python's stored document changed by `sql`
/// (an UPDATE of `math_main` that must change it), the document restored.
fn with_document(r: &mut Replay, sql: &str) -> Value {
    let saved: Value =
        r.db.su
            .query_one("SELECT data FROM math_main", &[])
            .unwrap()
            .get(0);
    let changed: bool =
        r.db.su
            .query_one(&format!("{sql} RETURNING data <> $1"), &[&saved])
            .unwrap()
            .get(0);
    assert!(changed, "{sql}");
    let line = sample(r);
    r.db.su
        .execute("UPDATE math_main SET data=$1", &[&saved])
        .unwrap();
    line
}

/// Three updates of the straight VW recording, the last one compared.
fn three_updates(recording: &Recording) -> Replay<'_> {
    let mut r = Replay::new(recording, &VW);
    for n in 0..3 {
        r.update(n);
    }
    compared(&sample(&r));
    r
}

/// The independent read's case through the observer: a group id of the full
/// list in Python's stored document shifted by 5e-7 is a difference.
#[test]
fn a_shifted_group_id_differs_through_the_observer() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = three_updates(&recording);
    let line = with_document(
        &mut r,
        "UPDATE math_main SET data=jsonb_set(data,'{repness_full,group_repness,0,0,group_id}',
         to_jsonb((data#>>'{repness_full,group_repness,0,0,group_id}')::numeric + 0.0000005))",
    );
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(line["rule"], "exact", "{line}");
    assert_eq!(
        line["field"], "repness_full.group_repness.*.*.group_id",
        "{line}"
    );
}

/// The independent read's cases through the observer: a name in Python's
/// stored document, at the top and as a participant's key, never reaches
/// the line.
#[test]
fn no_name_of_the_stored_document_reaches_the_line() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = three_updates(&recording);
    for (sql, field) in [
        (
            "UPDATE math_main SET data=jsonb_set(data,'{MadeUpName}','true')",
            "*",
        ),
        (
            "UPDATE math_main SET data=jsonb_set(data,'{proj,MadeUpName}','[0.0,0.0]')",
            "proj.*",
        ),
    ] {
        let line = with_document(&mut r, sql);
        assert!(!line.to_string().contains("MadeUpName"), "{line}");
        assert_eq!(line["verdict"], "differs", "{line}");
        assert_eq!(line["field"], field, "{line}");
    }
}

/// A read past the read's own limit is refused, whichever operation ends
/// past it, the last short page of the votes among them. The independent
/// read held the observer's vote read behind a lock past its limit, and the
/// pair was judged.
#[test]
fn a_read_past_its_limit_is_refused_at_every_operation() {
    // The votes reader: a deadline already passed refuses the read even when
    // its first page is its last.
    let mut db = Db::new();
    db.store_comments(&[(0, 0)]);
    db.store_votes(&[Vote {
        pid: Pid(0),
        tid: Tid(0),
        choice: VoteChoice::Agree,
        created: 10,
    }]);
    let mut client = Client::connect(&url_for(&db.name, LOGIN), NoTls).unwrap();
    let mut tx = client.build_transaction().read_only(true).start().unwrap();
    let passed = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .unwrap();
    assert!(matches!(
        votes::read_in(&mut tx, ZID, 12, 100, passed),
        Err(votes::VotesFailure::Deadline)
    ));
    drop(tx);
    drop(client);
    drop(db);

    // The independent read's case: the sample waits on the votes past its
    // read limit, under its lock timeout.
    let recording = Recording::read("vw-straight", &VW);
    let r = three_updates(&recording);
    let mut observer_db = r.db.observer_client().unwrap();
    let pid: i32 = observer_db
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut holder = Client::connect(&url_for(&r.db.name, "postgres"), NoTls).unwrap();
    holder
        .batch_execute("BEGIN; LOCK TABLE votes IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let release = std::thread::spawn(move || {
        for _ in 0..1000 {
            let blocked: bool = holder
                .query_one(
                    "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
                    &[&pid],
                )
                .unwrap()
                .get(0);
            if blocked {
                std::thread::sleep(Duration::from_millis(900));
                holder.batch_execute("ROLLBACK").unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the observer never waited on the votes");
    });
    let short = Settings {
        timeouts: Timeouts {
            read: Duration::from_millis(500),
            lock: Duration::from_secs(4),
            ..Timeouts::default()
        },
        ..observer_settings()
    };
    let line = Observer::default()
        .observe(&short, ZID, || Ok(observer_db))
        .unwrap();
    release.join().unwrap();
    let line: Value = serde_json::from_str(&line).unwrap();
    assert!(line["read_ms"].as_u64().unwrap() > 500, "{line}");
    never_judged(&line, "read_timeout", Some("read_deadline"));
}

/// The independent read's case through the observer: inputs refused (a
/// count of the cells in Python's stored document that the votes do not
/// give) carry their reason and nothing else.
#[test]
fn refused_inputs_carry_nothing_through_the_observer() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = three_updates(&recording);
    let line = with_document(
        &mut r,
        "UPDATE math_main SET data=jsonb_set(data,'{vote_stats,n_votes}','999999')",
    );
    never_judged(&line, "inputs", Some("cells"));
}

/// The run of `kind` at the update `tick` stored again with its run record
/// and its manifest changed by `change` (each stored under its own digest,
/// the run record naming the changed manifest), and linked to its result:
/// the result's job and its own run record, to link it back.
fn relink(
    r: &mut Replay,
    kind: &str,
    tick: i64,
    change: impl FnOnce(uuid::Uuid, &str, &mut RunRecord, &mut Manifest),
) -> (uuid::Uuid, Option<String>) {
    let (job, digest) = result_of(r, kind, tick);
    let mut run = RunRecord::parse(&input_of(r, digest.as_deref().unwrap())).unwrap();
    let mut manifest = Manifest::parse(&input_of(r, &run.manifest_sha256)).unwrap();
    let output: String =
        r.db.su
            .query_one(
                "SELECT output_sha256 FROM math_job_results WHERE job_id=$1",
                &[&job],
            )
            .unwrap()
            .get(0);
    change(job, &output, &mut run, &mut manifest);
    run.manifest_sha256 = put_input(&mut r.db.su, ENV, ZID, &manifest.bytes().unwrap()).unwrap();
    let changed = put_input(&mut r.db.su, ENV, ZID, &run.bytes()).unwrap();
    link(r, job, Some(&changed));
    (job, digest)
}

/// The independent re-read's cases: a PCA run that names itself as its
/// predecessor, and all three runs' cutoffs one above the capture's, were
/// judged. Every relation among the three runs and the capture is required:
/// a run or a manifest that names itself, a run whose predecessor is not its
/// manifest's, a cutoff or a tick that is not the capture's. Each is no
/// pair, and the pair is judged again once the runs are linked back.
#[test]
fn a_run_naming_itself_or_a_cutoff_not_the_captures_is_no_pair() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    for n in 0..4 {
        r.update(n);
    }
    let base = sample(&r);
    assert_eq!(base["math_tick"], 3);
    compared(&base);
    let judged_again = |r: &Replay| assert_eq!(sample(r)["verdict"], base["verdict"]);
    let self_ref = |job: uuid::Uuid, output: &str| ResultRef {
        job_id: job.to_string(),
        output_sha256: output.to_owned(),
    };

    // The re-read's case: the PCA run names itself as its predecessor.
    let (job, back) = relink(&mut r, "math_pca", 3, |job, output, run, _| {
        assert!(run.previous.is_some());
        run.previous = Some(self_ref(job, output));
    });
    never_judged(&sample(&r), "digest_mismatch", Some("pca_run_record"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);

    // The k-means run names itself.
    let (job, back) = relink(&mut r, "math_kmeans", 3, |job, output, run, _| {
        assert!(run.previous.is_some());
        run.previous = Some(self_ref(job, output));
    });
    never_judged(&sample(&r), "digest_mismatch", Some("kmeans_run_record"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);

    // The PCA run and its manifest both name the PCA job itself.
    let (job, back) = relink(&mut r, "math_pca", 3, |job, output, run, manifest| {
        let previous = manifest.previous.as_mut().unwrap();
        previous.job_id = job.to_string();
        previous.output_sha256 = output.to_owned();
        run.previous = Some(self_ref(job, output));
    });
    never_judged(&sample(&r), "not_the_update", Some("pca_manifest"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);

    // The re-read's case: all three runs' cutoffs one above the capture's,
    // the capture and the votes unchanged.
    let mut saved = Vec::new();
    for kind in ["math_pca", "math_kmeans", "math_repness"] {
        saved.push(relink(&mut r, kind, 3, |_, _, run, manifest| {
            assert_eq!(manifest.capture.t, base["t"].as_i64().unwrap());
            manifest.capture.t += 1;
            run.votes.t += 1;
        }));
    }
    never_judged(&sample(&r), "not_the_update", Some("manifest"));
    for (job, back) in saved {
        link(&mut r, job, back.as_deref());
    }
    judged_again(&r);

    // The representativeness run's cutoff alone one above its manifest's.
    let (job, back) = relink(&mut r, "math_repness", 3, |_, _, run, _| {
        run.votes.t += 1;
    });
    never_judged(&sample(&r), "digest_mismatch", Some("repness_run_record"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);
}

/// The confirming read's cases: each was judged `within_bounds` with no
/// failure. The PCA run and its manifest name the PCA job itself written
/// without its dashes; the PCA run and its manifest name the update's
/// k-means job as the PCA's predecessor; the representativeness manifest
/// names the update's k-means job both as its upstream (at the update's
/// tick, under the k-means chain's root) and as its predecessor (at the
/// tick before, under its own chain's root). Every job id is parsed to one
/// form, and one job has one kind, output, chain root and tick across the
/// proof: each is no pair, and the pair is judged again once linked back.
#[test]
fn one_job_named_as_two_is_no_pair() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = Replay::new(&recording, &VW);
    for n in 0..4 {
        r.update(n);
    }
    let base = sample(&r);
    assert_eq!(base["math_tick"], 3);
    compared(&base);
    let judged_again = |r: &Replay| assert_eq!(sample(r)["verdict"], base["verdict"]);
    let (kmeans, _) = result_of(&mut r, "math_kmeans", 3);
    let kmeans_output: String =
        r.db.su
            .query_one(
                "SELECT output_sha256 FROM math_job_results WHERE job_id=$1",
                &[&kmeans],
            )
            .unwrap()
            .get(0);

    // The PCA job as its own predecessor, written without its dashes.
    let (job, back) = relink(&mut r, "math_pca", 3, |job, output, run, manifest| {
        let previous = manifest.previous.as_mut().unwrap();
        assert_eq!(previous.math_tick, 2);
        previous.job_id = job.simple().to_string();
        previous.output_sha256 = output.to_owned();
        run.previous = Some(ResultRef {
            job_id: job.simple().to_string(),
            output_sha256: output.to_owned(),
        });
    });
    never_judged(&sample(&r), "not_the_update", Some("pca_manifest"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);

    // The update's k-means job as the PCA's predecessor.
    let (job, back) = relink(&mut r, "math_pca", 3, |_, _, run, manifest| {
        let previous = manifest.previous.as_mut().unwrap();
        previous.job_id = kmeans.to_string();
        previous.output_sha256 = kmeans_output.clone();
        run.previous = Some(ResultRef {
            job_id: kmeans.to_string(),
            output_sha256: kmeans_output.clone(),
        });
    });
    never_judged(&sample(&r), "not_the_update", Some("job_ids"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);

    // The update's k-means job as the representativeness run's upstream at
    // tick 3 and its predecessor at tick 2.
    let (job, back) = relink(&mut r, "math_repness", 3, |_, _, _, manifest| {
        let upstream = manifest.upstream.clone().unwrap();
        assert_eq!(
            (upstream.job_id.as_str(), upstream.math_tick),
            (kmeans.to_string().as_str(), 3)
        );
        let previous = manifest.previous.as_mut().unwrap();
        assert_eq!(previous.math_tick, 2);
        previous.job_id = kmeans.to_string();
        previous.output_sha256 = kmeans_output.clone();
        assert_ne!(previous.root_job_id, upstream.root_job_id);
    });
    never_judged(&sample(&r), "not_the_update", Some("job_ids"));
    link(&mut r, job, back.as_deref());
    judged_again(&r);
}

/// The line of one sample with one integer of Python's stored document at
/// `pointer` stored as the float of its own value (and read back so), the
/// document restored and judged as before.
fn with_float_at(r: &mut Replay, pointer: &str) -> Value {
    let saved: Value =
        r.db.su
            .query_one("SELECT data FROM math_main", &[])
            .unwrap()
            .get(0);
    let base = sample(r);
    let mut edited = saved.clone();
    let item = edited.pointer_mut(pointer).unwrap();
    *item = serde_json::json!(item.as_i64().unwrap() as f64);
    let back: Value =
        r.db.su
            .query_one("UPDATE math_main SET data=$1 RETURNING data", &[&edited])
            .unwrap()
            .get(0);
    assert!(back.pointer(pointer).unwrap().is_f64(), "{pointer}");
    let line = sample(r);
    r.db.su
        .execute("UPDATE math_main SET data=$1", &[&saved])
        .unwrap();
    assert_eq!(sample(r)["verdict"], base["verdict"]);
    line
}

/// The independent re-read's cases through the observer: in Python's stored
/// document, an integer of a moderation set stored as a float was accepted,
/// and a vote column stored as a float failed `vote_columns` while its fact
/// said true. Each differs, and the fact is false.
#[test]
fn a_float_for_an_integer_in_the_stored_document_differs_and_its_fact_says_so() {
    let recording = Recording::read("vw-straight", &VW);
    let mut r = three_updates(&recording);
    let line = with_float_at(&mut r, "/moderation/mod_in_tids/0");
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(line["rule"], "sets", "{line}");
    assert_eq!(line["field"], "moderation.mod_in_tids", "{line}");
    let saved: Value =
        r.db.su
            .query_one("SELECT data FROM math_main", &[])
            .unwrap()
            .get(0);
    let tid = saved["votes-base"]
        .as_object()
        .unwrap()
        .keys()
        .next()
        .unwrap()
        .clone();
    let line = with_float_at(&mut r, &format!("/votes-base/{tid}/A/0"));
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(line["rule"], "vote_columns", "{line}");
    assert_eq!(line["facts"]["vote_columns"], false, "{line}");
}

/// The independent re-read's case: with the read's limit passed after a
/// full page of votes was fetched and before the next fetch, the read
/// fetched one row more and then refused the sample. The limit is asked
/// before every fetch, so nothing is fetched past it; and past the bound on
/// rows at most one row more is fetched, the one that shows it is past.
#[test]
fn no_vote_is_fetched_past_the_reads_limit() {
    use polis_queue_adapter::math::votes::PAGE_ROWS;
    let page = u64::from(PAGE_ROWS.unsigned_abs());
    let mut db = Db::new();
    db.store_comments(&[(0, 0)]);
    let rows: Vec<Vote> = (0..i32::try_from(page).unwrap() + 1)
        .map(|i| Vote {
            pid: Pid(i),
            tid: Tid(0),
            choice: VoteChoice::Agree,
            created: 10,
        })
        .collect();
    db.store_votes(&rows);
    let mut client = Client::connect(&url_for(&db.name, LOGIN), NoTls).unwrap();
    // The limit passes once the first full page has been asked about.
    let mut tx = client.build_transaction().read_only(true).start().unwrap();
    let (mut asked, mut most) = (0, 0);
    let got = votes::read_in_until(&mut tx, ZID, 12, 1_000_000, |fetched| {
        most = most.max(fetched);
        if fetched == page {
            asked += 1;
        }
        asked > 1
    });
    assert!(
        matches!(got, Err(votes::VotesFailure::Deadline)),
        "{:?}",
        got.map(|v| v.identity.rows)
    );
    assert_eq!(most, page, "a row was fetched past the read's limit");
    drop(tx);
    // The bound on rows.
    for max in [0, 3, page - 1, page] {
        let mut tx = client.build_transaction().read_only(true).start().unwrap();
        let mut most = 0;
        let got = votes::read_in_until(&mut tx, ZID, 12, usize::try_from(max).unwrap(), |f| {
            most = most.max(f);
            false
        });
        assert!(
            matches!(got, Err(votes::VotesFailure::TooMany)),
            "{max}: {:?}",
            got.map(|v| v.identity.rows)
        );
        assert!(most <= max + 1, "{max}: {most} rows fetched");
    }
    // Inside both, every row is read.
    let mut tx = client.build_transaction().read_only(true).start().unwrap();
    let got = votes::read_in_until(&mut tx, ZID, 12, usize::try_from(page + 1).unwrap(), |_| {
        false
    })
    .unwrap();
    assert_eq!(got.identity.rows, page + 1);
}
