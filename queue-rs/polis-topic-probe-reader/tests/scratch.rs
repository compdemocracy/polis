//! The reader's one scratch directory (`--out`) after each of its exit
//! paths: kept, owner-only and marked, only when it hands requests over to
//! the runner; gone after every run declined, a refusal, a failure part way
//! and a caught signal; never made in a parent others may write in.
//!
//! Needs what `from_rows.rs` needs.
#![cfg(feature = "db-tests")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use postgres::NoTls;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The mark of the scratch the reader makes.
const MARK: &str = ".polis-topic-probe-scratch";

fn mode(path: &std::path::Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn names(path: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_scratch_is_owner_only_and_kept_only_when_it_hands_requests_over() {
    let db = Db::new();
    let c = content();
    let stored = store(&db, &Spec::new(&c));
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(mode(&r.out), 0o700);
    let mut expected = vec![MARK.to_owned(), stored.job.to_string()];
    expected.sort();
    assert_eq!(names(&r.out), expected);
    assert_eq!(mode(&r.out.join(MARK)), 0o600);
    // Every run declined: nothing is handed over, and nothing is left.
    let declined = read(&db, "299");
    assert_eq!(declined.code, Some(0), "{}", declined.stderr);
    assert_eq!(
        declined.run_line(&stored.job)["reason"],
        "above_max_comments"
    );
    assert!(!declined.out.exists(), "a scratch with no request was left");
}

#[test]
fn a_refusal_or_a_failure_part_way_leaves_no_scratch() {
    let db = Db::new();
    let c = content();
    store(&db, &Spec::new(&c));
    // Refused before anything is read: the superuser as the queue login.
    let refused = reader(&db, "postgres", &db.text, &["--max-comments", "1000"]);
    assert_eq!(refused.code, Some(3), "{}", refused.stderr);
    assert!(!refused.out.exists());
    // A failure part way, after the scratch was made and the run selected:
    // a second embedding model name the reader refuses to put in a query.
    let failed = reader(
        &db,
        &db.queue,
        &db.text,
        &[
            "--max-comments",
            "1000",
            "--embedding-model",
            "generated name",
        ],
    );
    assert_eq!(failed.code, Some(4), "{}", failed.stderr);
    assert!(!failed.out.exists(), "a failed run left its scratch");
}

#[test]
fn a_parent_others_may_write_in_is_refused_and_nothing_is_made() {
    let db = Db::new();
    let shared =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("shared-{}", Uuid::new_v4()));
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let r = reader_at(
        &db,
        &db.queue,
        &db.text,
        shared.join("out"),
        &["--max-comments", "1000"],
    );
    assert_eq!(r.code, Some(2), "{}", r.stderr);
    assert!(r.stderr.contains("parent"), "{}", r.stderr);
    assert!(!shared.join("out").exists());
    std::fs::remove_dir_all(&shared).unwrap();
}

#[test]
fn a_signal_while_a_run_is_read_leaves_no_scratch() {
    let db = Db::new();
    let c = content();
    store(&db, &Spec::new(&c));
    // The texts are held behind a lock, so the reader waits at its read of
    // them with the scratch made and the run's files read.
    let mut holder = db.admin();
    let mut lock = holder.transaction().unwrap();
    lock.batch_execute("LOCK TABLE public.comments IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let out =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("probe-out-{}", Uuid::new_v4()));
    let child = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
        .args(["--env", ENV, "--conversation", &ZID.to_string()])
        .args([
            "--embedding-model",
            MODEL,
            "--max-comments",
            "1000",
            "--out",
        ])
        .arg(&out)
        .env_clear()
        .env(
            "TOPIC_PROBE_QUEUE_DATABASE_URL",
            url_for(&db.name, &db.queue),
        )
        .env("TOPIC_PROBE_TEXT_DATABASE_URL", url_for(&db.name, &db.text))
        .env("TOPIC_PROBE_TRANSPORT", "loopback")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut activity = postgres::Client::connect(&url_for(&db.name, "postgres"), NoTls).unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let waiting: i64 = activity
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE usename = $1 AND wait_event_type = 'Lock'",
                &[&db.text],
            )
            .unwrap()
            .get(0);
        if waiting > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the reader never reached the texts"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        out.exists(),
        "the scratch is made before the texts are read"
    );
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    lock.rollback().unwrap();
    let ended = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&ended.stderr);
    assert_eq!(ended.status.code(), Some(5), "{stderr}");
    assert!(stderr.contains("interrupted"), "{stderr}");
    assert!(!out.exists(), "a signal left the scratch");
}
