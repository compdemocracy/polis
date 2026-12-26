//! The probe end to end on rows: the reader and the runner together, on a
//! run stored the way the job system stores a Postgres writer run (the
//! helpers in `common`, shared with `from_rows.rs`).
//!
//! The reader builds the request directory from a throwaway PostgreSQL 17
//! carrying the release migration chain; the runner starts a stand-in
//! program in a container on that directory and checks the one line it
//! prints. The stand-in (`request-line.sh` of the runner's stand-ins)
//! prints the contract's line with the four ids of the request it was given,
//! as the comparison program repeats them; so the ids in the runner's line
//! are the ones the reader wrote, which are the stored run's.
//!
//! A run the reader does not compare has no directory: the runner is never
//! started on it, and the reader's own line, with its reason, is that run's
//! result. Once the runner has run every request, the reader's scratch is
//! gone: nothing of the run is left on disk.
//!
//! Needs `--features db-tests` and what `from_rows.rs` needs, and, because
//! the tests are ignored unless asked for (`-- --ignored`):
//!
//!   POLIS_TOPIC_PROBE_RUNNER_BIN     the runner's binary, an absolute path
//!   POLIS_TOPIC_PROBE_RUNTIME        the container runtime's command, an
//!                                    absolute path
//!   POLIS_TOPIC_PROBE_STANDIN_IMAGE  the runner's stand-ins' image, with
//!                                    `tests/standins/bin` and the contract's
//!                                    `line.json` as `contract-line.json`
//!                                    under /standin
//!   POLIS_TOPIC_PROBE_SCRATCH        a directory the runtime can mount from
//!   POLIS_TOPIC_PROBE_NAME_PREFIX    the prefix of every container's name
//!   POLIS_TOPIC_PROBE_CALLER_BIN     the probe's caller's binary, an absolute
//!                                    path (the test of the two started as
//!                                    one, by the caller)
#![cfg(feature = "db-tests")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

fn var(name: &str) -> String {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v,
        _ => panic!("{name} is not set: see this file's header"),
    }
}

struct Host {
    runner: PathBuf,
    runtime: PathBuf,
    image: String,
    scratch: PathBuf,
    prefix: String,
}

fn host() -> Host {
    Host {
        runner: PathBuf::from(var("POLIS_TOPIC_PROBE_RUNNER_BIN")),
        runtime: PathBuf::from(var("POLIS_TOPIC_PROBE_RUNTIME")),
        image: var("POLIS_TOPIC_PROBE_STANDIN_IMAGE"),
        scratch: PathBuf::from(var("POLIS_TOPIC_PROBE_SCRATCH")),
        prefix: var("POLIS_TOPIC_PROBE_NAME_PREFIX"),
    }
}

/// The reader, its directories under the scratch the runtime can mount.
fn read_into_scratch(db: &Db, host: &Host) -> Reader {
    std::fs::create_dir_all(&host.scratch).unwrap();
    let out = host
        .scratch
        .join(format!("{}-out-{}", host.prefix, Uuid::new_v4().simple()));
    reader_at(db, &db.queue, &db.text, out, &["--max-comments", "1000"])
}

/// The runner on one directory: its exit status and its standard output.
fn run(host: &Host, dir: &Path, name: &str) -> (Option<i32>, String, String) {
    let out = Command::new(&host.runner)
        .arg("--runtime")
        .arg(&host.runtime)
        .args([
            "--image",
            &host.image,
            "--program",
            "/standin/request-line.sh",
        ])
        .arg("--request-dir")
        .arg(dir)
        .args(["--container-name", name])
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The runtime knows no container of this name.
fn gone(host: &Host, name: &str) -> bool {
    let inspect = Command::new(&host.runtime)
        .args(["container", "inspect", name])
        .output()
        .unwrap();
    !inspect.status.success()
}

/// One result per selected run, as an operator joins the two programs: the
/// runner's line for a run the reader wrote a directory for, else the
/// reader's own line.
fn join(host: &Host, r: &Reader) -> Vec<(String, Value)> {
    let mut results = Vec::new();
    for line in r.lines.iter().filter(|l| l["job_id"].is_string()) {
        let job = line["job_id"].as_str().unwrap().to_owned();
        if line["outcome"] == "request" {
            let dir = r.out.join(line["directory"].as_str().unwrap());
            let name = format!("{}-{}", host.prefix, &job[..8]);
            let (code, stdout, stderr) = run(host, &dir, &name);
            assert_eq!(code, Some(0), "{stdout} {stderr}");
            assert!(stderr.is_empty(), "{stderr}");
            assert!(
                stdout.ends_with('\n') && stdout.matches('\n').count() == 1,
                "{stdout}"
            );
            assert!(gone(host, &name), "the container {name} is still there");
            results.push((job, serde_json::from_str(&stdout).unwrap()));
        } else {
            results.push((job, line.clone()));
        }
    }
    results
}

/// The runner's line for a stored run says that run's identity, unchanged,
/// and so does the program's line it relays.
fn says_its_run(line: &Value, stored: &Stored) {
    assert_eq!(line["schema"], "polis-topic-probe-runner.line/2", "{line}");
    assert_eq!(line["request_cleared"], true, "{line}");
    assert_eq!(line["reason"], Value::Null, "{line}");
    assert_eq!(line["verdict"], "measured", "{line}");
    assert_eq!(line["exit_code"], 0, "{line}");
    assert_eq!(line["removed"], true, "{line}");
    let expected = json!({
        "env": ENV,
        "job_id": stored.job.to_string(),
        "run_id": stored.run.to_string(),
        "attempt_id": stored.attempt.to_string(),
    });
    for key in ["env", "job_id", "run_id", "attempt_id"] {
        assert_eq!(line[key], expected[key], "{key}: {line}");
        assert_eq!(line["observation"][key], expected[key], "{key}: {line}");
    }
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_stored_run_s_identity_flows_from_its_rows_through_the_reader_and_the_runner_unchanged() {
    let host = host();
    let db = Db::new();
    let c = content();
    let stored = store(&db, &Spec::new(&c));
    let before = db.counts();
    let r = read_into_scratch(&db, &host);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&stored.job)["outcome"], "request");
    let results = join(&host, &r);
    assert_eq!(results.len(), 1, "{results:?}");
    let (job, line) = &results[0];
    assert_eq!(job, &stored.job.to_string());
    says_its_run(line, &stored);
    assert_eq!(db.counts(), before, "the probe wrote to the database");
    assert!(!r.out.exists(), "the scratch outlived its last request");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_run_with_a_step_line_of_another_attempt_is_not_compared_with_the_reader_s_reason() {
    let host = host();
    let db = Db::new();
    let c = content();
    let straight = store(&db, &Spec::new(&c));
    // The evoc line names another attempt.
    let mut foreign = Spec::new(&c);
    foreign.stdout.push(format!(
        "delphi_step/1 {}",
        json!({"attempt_id": Uuid::new_v4().to_string(), "job_id": foreign.job.to_string(),
               "n_comments": 300, "n_trees": 8, "status": "ok", "step": "evoc"})
    ));
    let foreign = store(&db, &foreign);
    let r = read_into_scratch(&db, &host);
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(!r.out.join(foreign.job.to_string()).exists());

    let results = join(&host, &r);
    assert_eq!(results.len(), 2, "{results:?}");
    let of = |stored: &Stored| {
        results
            .iter()
            .find(|(job, _)| job == &stored.job.to_string())
            .map(|(_, line)| line.clone())
            .unwrap()
    };
    says_its_run(&of(&straight), &straight);
    assert!(!r.out.exists(), "the scratch outlived its last request");
    let refused = of(&foreign);
    assert_eq!(
        refused["schema"], "polis-topic-probe-reader.run/2",
        "{refused}"
    );
    assert_eq!(refused["outcome"], "not_compared", "{refused}");
    assert_eq!(refused["reason"], "step_identity", "{refused}");
    assert_eq!(refused["env"], ENV);
    // No container was ever made for it.
    let name = format!("{}-{}", host.prefix, &foreign.job.to_string()[..8]);
    assert!(gone(&host, &name));
    // The runner, pointed at where its directory would be, refuses with
    // nothing on standard output: no line of its own can stand in for the
    // reader's reason.
    let (code, stdout, _) = run(&host, &r.out.join(foreign.job.to_string()), &name);
    assert_eq!(code, Some(2));
    assert!(stdout.is_empty(), "{stdout}");
    assert!(gone(&host, &name));
}

/// The variables the container runtime's command line needs to find its
/// daemon, from this test's own environment.
fn runtime_variables() -> Vec<(String, String)> {
    [
        "HOME",
        "PATH",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "DOCKER_CERT_PATH",
        "DOCKER_TLS_VERIFY",
        "XDG_RUNTIME_DIR",
    ]
    .iter()
    .filter_map(|name| std::env::var(name).ok().map(|v| ((*name).to_owned(), v)))
    .collect()
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn the_caller_starts_the_reader_and_then_the_runner_for_each_request_and_leaves_nothing() {
    let host = host();
    let caller = PathBuf::from(var("POLIS_TOPIC_PROBE_CALLER_BIN"));
    let db = Db::new();
    let c = content();
    let straight = store(&db, &Spec::new(&c));
    let mut foreign = Spec::new(&c);
    foreign.stdout.push(format!(
        "delphi_step/1 {}",
        json!({"attempt_id": Uuid::new_v4().to_string(), "job_id": foreign.job.to_string(),
               "n_comments": 300, "n_trees": 8, "status": "ok", "step": "evoc"})
    ));
    let foreign = store(&db, &foreign);
    let before = db.counts();
    std::fs::create_dir_all(&host.scratch).unwrap();
    let work = host
        .scratch
        .join(format!("{}-work-{}", host.prefix, Uuid::new_v4().simple()));
    let out = Command::new(&caller)
        .arg("--reader")
        .arg(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
        .arg("--runner")
        .arg(&host.runner)
        .arg("--work")
        .arg(&work)
        .args([
            "--",
            "--max-comments",
            "1000",
            "--env",
            ENV,
            "--conversation",
            &ZID.to_string(),
            "--embedding-model",
            MODEL,
            "--",
            "--runtime",
        ])
        .arg(&host.runtime)
        .args([
            "--image",
            &host.image,
            "--program",
            "/standin/request-line.sh",
        ])
        .env_clear()
        .envs(runtime_variables())
        .env(
            "TOPIC_PROBE_QUEUE_DATABASE_URL",
            url_for(&db.name, &db.queue),
        )
        .env("TOPIC_PROBE_TEXT_DATABASE_URL", url_for(&db.name, &db.text))
        .env("TOPIC_PROBE_TRANSPORT", "loopback")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    assert!(!work.exists(), "--work outlived the caller");
    // One line per selected run, and nothing else: the runner's for the
    // straight run, the reader's own for the other.
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    let of = |stored: &Stored| {
        lines
            .iter()
            .find(|l| l["job_id"] == stored.job.to_string().as_str())
            .cloned()
            .unwrap_or_else(|| panic!("no line for {}: {stdout}", stored.job))
    };
    says_its_run(&of(&straight), &straight);
    let refused = of(&foreign);
    assert_eq!(refused["schema"], "polis-topic-probe-reader.run/2");
    assert_eq!(refused["reason"], "step_identity", "{refused}");
    assert_eq!(db.counts(), before, "the probe wrote to the database");
}
