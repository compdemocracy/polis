//! Without `--max-comments` the reader is off: it reads no setting, opens no
//! connection, creates no directory and exits 0.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::Command;

#[test]
fn without_max_comments_it_does_nothing_and_exits_zero() {
    let out = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("probe-off-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    let run = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
        .args(["--env", "test", "--conversation", "7", "--out"])
        .arg(&out)
        .env_clear()
        // A connection string that would fail at once if it were used.
        .env(
            "TOPIC_PROBE_QUEUE_DATABASE_URL",
            "postgresql://nobody@192.0.2.1:9/none",
        )
        .env(
            "TOPIC_PROBE_TEXT_DATABASE_URL",
            "postgresql://nobody@192.0.2.1:9/none",
        )
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));
    assert!(run.stdout.is_empty());
    assert!(String::from_utf8_lossy(&run.stderr).contains("off (no --max-comments)"));
    assert!(!out.exists(), "nothing is written when the reader is off");

    // With nothing at all, the same.
    let bare = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(bare.status.code(), Some(0));
    assert!(bare.stdout.is_empty());
}

#[test]
fn a_bound_out_of_range_or_an_unknown_argument_is_a_usage_error() {
    for args in [
        vec!["--max-comments", "0"],
        vec!["--max-comments", "5001"],
        vec!["--max-comments", "10", "--what"],
        vec!["--max-comments", "10"],
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
            .args(&args)
            .env_clear()
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(2), "{args:?}");
        assert!(run.stdout.is_empty());
    }
}
