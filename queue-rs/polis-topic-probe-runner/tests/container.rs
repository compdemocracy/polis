//! The runner against a real container runtime, with stand-in programs (shell
//! scripts in `tests/standins/bin`) in a local image made from a base image
//! already on the host (`tests/standins/image-from-local.sh`; nothing is
//! pulled). Ignored by default; run with the four variables below set:
//!
//!   POLIS_TOPIC_PROBE_RUNTIME        the runtime's command, an absolute path
//!   POLIS_TOPIC_PROBE_STANDIN_IMAGE  the stand-ins' image, /standin inside it
//!   POLIS_TOPIC_PROBE_SCRATCH        a directory the runtime can mount from,
//!                                    where each test makes its own directory
//!                                    and removes it
//!   POLIS_TOPIC_PROBE_NAME_PREFIX    the prefix of every container's name
//!
//! `cargo test -p polis-topic-probe-runner --test container -- --ignored`
//!
//! Every test names its container, and every test that ends the program
//! early asks the runtime afterwards whether that name is gone. Each test's
//! directory is a scratch as the reader makes one (owner-only, marked), and
//! every run is followed by a look at it: the request directory is gone.

use polis_topic_probe_runner::scratch;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Mutex;

/// Held while a stand-in runtime is written and made executable, and while
/// any process is started. On Linux a process started (forked) while
/// another test's thread holds a stand-in open for writing keeps that file
/// open until it runs its own program, and the stand-in cannot be run in
/// the meantime ("text file busy"); so no process is started while one is
/// written.
static STARTING: Mutex<()> = Mutex::new(());

/// Runs `command` to its end, started under [`STARTING`] and waited for
/// outside it.
fn output(command: &mut Command) -> std::io::Result<Output> {
    let child = {
        let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?
    };
    child.wait_with_output()
}

const LINE: &[u8] = include_bytes!("fixtures/contract/line.json");
const REQUEST: &[u8] = include_bytes!("fixtures/contract/request.json");
const REQUEST_FILE: &str = "topic-compare-request.json";

fn ok<T, E: std::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(v) => v,
        Err(e) => panic!("{e:?}"),
    }
}

fn var(name: &str) -> String {
    match std::env::var(name) {
        Ok(v) if !v.is_empty() => v,
        _ => panic!("{name} is not set: see this file's header"),
    }
}

struct Host {
    runtime: PathBuf,
    image: String,
    scratch: PathBuf,
    prefix: String,
}

fn host() -> Host {
    Host {
        runtime: PathBuf::from(var("POLIS_TOPIC_PROBE_RUNTIME")),
        image: var("POLIS_TOPIC_PROBE_STANDIN_IMAGE"),
        scratch: PathBuf::from(var("POLIS_TOPIC_PROBE_SCRATCH")),
        prefix: var("POLIS_TOPIC_PROBE_NAME_PREFIX"),
    }
}

/// A test's own directory, removed when dropped, made as the reader makes its
/// scratch: `request` inside it is the request directory, with the
/// contract's request and the line the stand-in prints; a file beside
/// `request` is outside the mount.
struct Case {
    root: PathBuf,
    name: String,
}

impl Case {
    fn new(host: &Host, test: &str, line: &[u8]) -> Case {
        let name = format!("{}-{test}", host.prefix);
        let root = host.scratch.join(&name);
        let _ = std::fs::remove_dir_all(&root);
        ok(std::fs::create_dir_all(&host.scratch));
        assert_eq!(scratch::create(&root), Ok(()));
        ok(scratch::make_dir(&root.join("request"), scratch::DIR_MODE));
        ok(std::fs::write(
            root.join("request").join(REQUEST_FILE),
            REQUEST,
        ));
        ok(std::fs::write(root.join("request").join("line.json"), line));
        ok(std::fs::write(
            root.join("outside-marker"),
            "generated-outside-marker\n",
        ));
        Case { root, name }
    }

    fn request(&self) -> PathBuf {
        self.root.join("request")
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs the runner; its one line parsed, and its whole standard output.
fn runner(
    host: &Host,
    case: &Case,
    runtime: &Path,
    program: &str,
    extra: &[&str],
    vars: &[(&str, &str)],
) -> (Value, Output) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-runner"));
    command
        .arg("--runtime")
        .arg(runtime)
        .args([
            "--image",
            &host.image,
            "--program",
            &format!("/standin/{program}"),
        ])
        .arg("--request-dir")
        .arg(case.request())
        .args(["--container-name", &case.name])
        .args(extra);
    for (k, v) in vars {
        command.env(k, v);
    }
    let out = ok(output(&mut command));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "the runner wrote to standard error: {out:?}"
    );
    let text = ok(String::from_utf8(out.stdout.clone()));
    assert!(
        text.ends_with('\n') && text.matches('\n').count() == 1,
        "{text}"
    );
    let line: Value = ok(serde_json::from_str(&text));
    assert_eq!(line["schema"], "polis-topic-probe-runner.line/2");
    assert_eq!(line["container"], case.name.as_str());
    assert_eq!(line["attempt_id"], "00000000-0000-4000-8000-000000000003");
    // Whatever the run said, its request directory is gone.
    assert_eq!(line["request_cleared"], true, "{line}");
    assert!(!case.request().exists(), "the request directory was left");
    (line, out)
}

/// The runtime no longer knows the container's name.
fn gone(host: &Host, name: &str) -> bool {
    let inspect = ok(output(Command::new(&host.runtime).args([
        "container",
        "inspect",
        name,
    ])));
    let listed = ok(output(Command::new(&host.runtime).args([
        "ps",
        "--all",
        "--quiet",
        "--filter",
        &format!("name=^/{name}$"),
    ])));
    !inspect.status.success() && listed.status.success() && listed.stdout.is_empty()
}

fn fixture() -> Value {
    ok(serde_json::from_slice(LINE))
}

fn line_of(v: &Value) -> Vec<u8> {
    let mut out = v.to_string().into_bytes();
    out.push(b'\n');
    out
}

fn without_newline(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len() - 1]).into_owned()
}

/// The runner's line relays the program's bytes as they were printed.
fn relayed(line: &Value, out: &Output, expected: &[u8]) {
    assert_eq!(line["reason"], Value::Null, "{line}");
    assert_eq!(line["removed"], true, "{line}");
    let proven: Vec<&str> = line["isolation"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert_eq!(
        proven,
        polis_topic_probe_runner::isolation::PROVEN,
        "{line}"
    );
    let text = ok(String::from_utf8(out.stdout.clone()));
    let tail = format!(",\"observation\":{}}}\n", without_newline(expected));
    assert!(text.ends_with(&tail), "{text}");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn the_contract_fixture_s_line_is_relayed_whole() {
    let host = host();
    // Without scratch and with it: the whole inspection, compared with the
    // runtime's own defaults read from the baseline, holds either way.
    for (test, extra) in [
        ("contract", &[][..]),
        ("contract-scratch", &["--scratch-bytes", "1048576"][..]),
    ] {
        let case = Case::new(&host, test, LINE);
        let (line, out) = runner(&host, &case, &host.runtime, "line.sh", extra, &[]);
        relayed(&line, &out, LINE);
        assert_eq!(line["verdict"], "measured");
        assert_eq!(line["removed"], true);
        assert_eq!(line["exit_code"], 0);
        assert!(gone(&host, &case.name));
        // The baseline was removed too.
        assert!(gone(
            &host,
            &polis_topic_probe_runner::isolation::baseline_name(&case.name)
        ));
    }
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_line_of_ten_equal_stages_is_relayed_as_equal() {
    let host = host();
    let mut v = fixture();
    v["chain"] = json!({"map": "equal", "layers": "equal"});
    v["chain_identical"] = json!({"map": true, "layers": true});
    v["measured"] = json!(0);
    v["verdict"] = json!("equal");
    // What the program derives from the same layers and the same map when
    // the chain's two stages are equal: Rust's counts are Python's, every
    // layer agrees whole, and the map's measures are the same on both sides.
    v["counts"]["rust_clusters"] = v["counts"]["python_clusters"].clone();
    v["counts"]["rust_unclustered"] = v["counts"]["python_unclustered"].clone();
    let clustered = |depth: usize| {
        300 - v["counts"]["python_unclustered"][depth]
            .as_u64()
            .unwrap_or(0)
    };
    let agreeing = |depth: usize| {
        json!({"ari": 1.0, "both": clustered(depth), "depth": depth, "f1": 1.0, "merges": 0,
               "moved": 0, "precision": 1.0, "python_only": 0, "python_unmatched": 0,
               "recall": 1.0, "rust_only": 0, "rust_unmatched": 0, "splits": 0})
    };
    v["layer_measures"]["depths"] = json!([agreeing(0), agreeing(1)]);
    v["layer_measures"]["f1_median"] = json!(1.0);
    v["layer_measures"]["f1_worst"] = json!(1.0);
    v["map_measures"]["continuity_rust"] = v["map_measures"]["continuity_python"].clone();
    v["map_measures"]["trust_rust"] = v["map_measures"]["trust_python"].clone();
    v["map_measures"]["retention"] = json!([1.0, 1.0]);
    let bytes = line_of(&v);
    let case = Case::new(&host, "equal", &bytes);
    let (line, out) = runner(&host, &case, &host.runtime, "line.sh", &[], &[]);
    relayed(&line, &out, &bytes);
    assert_eq!(line["verdict"], "equal");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_stalled_program_s_container_is_removed_by_its_name_at_the_time_limit() {
    let host = host();
    let case = Case::new(&host, "stall", LINE);
    let (line, _) = runner(
        &host,
        &case,
        &host.runtime,
        "stall.sh",
        &["--time-limit-ms", "3000"],
        &[],
    );
    assert_eq!(line["reason"], "time_limit", "{line}");
    assert_eq!(line["verdict"], "not_compared");
    assert_eq!(line["observation"], Value::Null);
    assert_eq!(line["removed"], true);
    assert!(gone(&host, &case.name), "the container is still there");
    let took = line["dur_ms"].as_u64().unwrap_or(u64::MAX);
    assert!((3000..30_000).contains(&took), "{line}");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_program_that_fills_memory_is_ended_by_the_container_s_limit() {
    let host = host();
    let case = Case::new(&host, "memory", LINE);
    let (line, _) = runner(
        &host,
        &case,
        &host.runtime,
        "memory.sh",
        &["--memory-bytes", "67108864", "--time-limit-ms", "60000"],
        &[],
    );
    assert_eq!(line["reason"], "memory_limit", "{line}");
    assert_eq!(line["oom_killed"], true);
    assert!(gone(&host, &case.name));
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_program_that_prints_megabytes_is_cut_off_and_its_container_removed() {
    let host = host();
    let case = Case::new(&host, "flood", LINE);
    let (line, _) = runner(&host, &case, &host.runtime, "flood.sh", &[], &[]);
    assert_eq!(line["reason"], "output_over_bound", "{line}");
    assert_eq!(line["detail"], "stdout");
    assert!(line["stdout_bytes"].as_u64().unwrap_or(0) > 4096, "{line}");
    assert_eq!(line["observation"], Value::Null);
    assert!(gone(&host, &case.name));
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn standard_error_is_counted_never_copied_and_bounded() {
    let host = host();
    let case = Case::new(&host, "noise", LINE);
    let (line, out) = runner(&host, &case, &host.runtime, "noise.sh", &[], &[]);
    assert_eq!(line["reason"], "output_over_bound", "{line}");
    assert_eq!(line["detail"], "stderr");
    assert!(
        line["stderr_bytes"].as_u64().unwrap_or(0) > 65_536,
        "{line}"
    );
    assert!(!String::from_utf8_lossy(&out.stdout).contains("aaaa"));
    assert!(gone(&host, &case.name));
    // Under the bound, it is counted and the line is relayed.
    let case = Case::new(&host, "noise-small", LINE);
    let (line, out) = runner(
        &host,
        &case,
        &host.runtime,
        "noise.sh",
        &["--stderr-bytes", "16777216"],
        &[],
    );
    relayed(&line, &out, LINE);
    assert_eq!(line["stderr_bytes"], 8_388_608);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("aaaa"));
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn the_network_a_write_and_a_read_outside_the_mount_each_fail_inside() {
    let host = host();
    let case = Case::new(&host, "escape", LINE);
    // A connection string in the runner's environment reaches nothing.
    let vars = [
        (
            "DATABASE_URL",
            "postgres://generated-env-marker@127.0.0.1:1/x",
        ),
        (
            "POLIS_TOPIC_REPORT_READ_DATABASE_URL",
            "generated-env-marker",
        ),
    ];
    let (line, out) = runner(
        &host,
        &case,
        &host.runtime,
        "escape.sh",
        &["--scratch-bytes", "1048576"],
        &vars,
    );
    // The stand-in prints the line only when every attempt failed.
    relayed(&line, &out, LINE);
    assert!(gone(&host, &case.name));
    // The same without scratch: /tmp is not writable at all.
    let case = Case::new(&host, "escape-noscratch", LINE);
    let (line, out) = runner(&host, &case, &host.runtime, "escape.sh", &[], &vars);
    relayed(&line, &out, LINE);
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_line_with_a_duplicate_key_is_not_relayed() {
    let host = host();
    let text = String::from_utf8_lossy(LINE).into_owned();
    for (test, line) in [
        ("dup-top", text.replacen('{', r#"{"verdict":"equal","#, 1)),
        (
            "dup-nested",
            text.replacen(r#""chain":{"#, r#""chain":{"map":"equal","#, 1),
        ),
    ] {
        let case = Case::new(&host, test, line.as_bytes());
        let (out, _) = runner(&host, &case, &host.runtime, "line.sh", &[], &[]);
        assert_eq!(out["reason"], "line_inconsistent", "{out}");
        assert_eq!(out["detail"], "duplicate_key");
        assert_eq!(out["observation"], Value::Null);
    }
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn equal_with_one_measured_stage_is_not_relayed() {
    let host = host();
    let mut v = fixture();
    v["chain"] = json!({"map": "equal", "layers": "measured"});
    v["chain_identical"] = json!({"map": true, "layers": false});
    v["measured"] = json!(1);
    v["verdict"] = json!("equal");
    let case = Case::new(&host, "equal-measured", &line_of(&v));
    let (line, _) = runner(&host, &case, &host.runtime, "line.sh", &[], &[]);
    assert_eq!(line["reason"], "line_inconsistent", "{line}");
    assert_eq!(line["detail"], "verdict");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_line_from_another_attempt_is_not_relayed() {
    let host = host();
    let mut v = fixture();
    v["attempt_id"] = json!("00000000-0000-4000-8000-000000000004");
    let case = Case::new(&host, "other-attempt", &line_of(&v));
    let (line, _) = runner(&host, &case, &host.runtime, "line.sh", &[], &[]);
    assert_eq!(line["reason"], "line_inconsistent", "{line}");
    assert_eq!(line["detail"], "identity");
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_program_that_exits_with_a_failure_is_not_relayed() {
    let host = host();
    let case = Case::new(&host, "fail", LINE);
    let (line, _) = runner(&host, &case, &host.runtime, "fail.sh", &[], &[]);
    assert_eq!(line["reason"], "program_failed", "{line}");
    assert_eq!(line["exit_code"], 3);
}

/// A stand-in runtime: logs each command's first word (and, with `env`, its
/// whole environment), then does `body` and hands the command to the real
/// runtime.
fn wrapper(host: &Host, case: &Case, body: &str) -> PathBuf {
    let path = case.root.join("runtime.sh");
    let log = case.root.join("runtime.log");
    let script = format!(
        "#!/bin/sh\necho \"$1\" >> '{log}'\nenv >> '{log}.env'\n{body}\nexec '{real}' \"$@\"\n",
        log = log.display(),
        real = host.runtime.display(),
    );
    {
        let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
        ok(std::fs::write(&path, script));
        ok(std::fs::set_permissions(
            &path,
            std::fs::Permissions::from_mode(0o755),
        ));
    }
    path
}

fn commands(case: &Case) -> Vec<String> {
    ok(std::fs::read_to_string(case.root.join("runtime.log")))
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_runtime_that_refuses_a_setting_never_runs_the_program() {
    let host = host();
    let case = Case::new(&host, "refuse", LINE);
    let runtime = wrapper(
        &host,
        &case,
        r#"if [ "$1" = create ]; then for a in "$@"; do case "$a" in --pids-limit*) echo "unknown flag: --pids-limit" >&2; exit 125;; esac; done; fi"#,
    );
    let (line, _) = runner(&host, &case, &runtime, "line.sh", &[], &[]);
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "pids-limit");
    assert!(
        !commands(&case).iter().any(|c| c == "start"),
        "{:?}",
        commands(&case)
    );
    assert!(gone(&host, &case.name));
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_runtime_that_drops_a_setting_quietly_never_runs_the_program() {
    let host = host();
    let case = Case::new(&host, "drop", LINE);
    let runtime = wrapper(
        &host,
        &case,
        r#"if [ "$1" = create ]; then first=1; for a in "$@"; do if [ $first = 1 ]; then set --; first=0; fi; [ "$a" = --read-only ] || set -- "$@" "$a"; done; fi"#,
    );
    let (line, _) = runner(&host, &case, &runtime, "line.sh", &[], &[]);
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "read-only");
    assert!(commands(&case).iter().any(|c| c == "create"));
    assert!(
        !commands(&case).iter().any(|c| c == "start"),
        "{:?}",
        commands(&case)
    );
    assert!(
        gone(&host, &case.name),
        "the created container is still there"
    );
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn a_runtime_that_warns_it_dropped_a_setting_never_runs_the_program() {
    let host = host();
    let case = Case::new(&host, "warn", LINE);
    let runtime = wrapper(
        &host,
        &case,
        r#"if [ "$1" = create ]; then echo "WARNING: Your kernel does not support pids limit capabilities or the cgroup is not mounted. PIDs limit discarded." >&2; fi"#,
    );
    let (line, _) = runner(&host, &case, &runtime, "line.sh", &[], &[]);
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "pids-limit");
    assert!(!commands(&case).iter().any(|c| c == "start"));
    assert!(gone(&host, &case.name));
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn no_connection_string_reaches_the_runtime_s_command_line() {
    let host = host();
    let case = Case::new(&host, "environment", LINE);
    let runtime = wrapper(&host, &case, "");
    let vars = [
        (
            "DATABASE_URL",
            "postgres://generated-env-marker@127.0.0.1:1/x",
        ),
        ("QUEUE_DATABASE_URL", "generated-env-marker"),
        ("PGPASSWORD", "generated-env-marker"),
    ];
    let (line, out) = runner(&host, &case, &runtime, "line.sh", &[], &vars);
    relayed(&line, &out, LINE);
    let seen = ok(std::fs::read_to_string(case.root.join("runtime.log.env")));
    assert!(!seen.contains("generated-env-marker"), "{seen}");
    assert!(!seen.contains("DATABASE_URL"));
    // The commands it ran, in order, and nothing else: the baseline made,
    // read and removed, then the container.
    let mut ran = commands(&case);
    ran.dedup();
    assert_eq!(
        ran,
        [
            "image",
            "create",
            "container",
            "rm",
            "container",
            "create",
            "container",
            "start",
            "container",
            "rm",
            "container"
        ]
    );
}

#[test]
#[ignore = "needs a container runtime and the stand-ins' image: see the header"]
fn an_image_not_on_the_host_is_not_pulled() {
    let host = host();
    let case = Case::new(&host, "no-image", LINE);
    let mut command = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-runner"));
    command
        .arg("--runtime")
        .arg(&host.runtime)
        .args([
            "--image",
            "generated-local/not-on-this-host:none",
            "--program",
            "/standin/line.sh",
        ])
        .arg("--request-dir")
        .arg(case.request())
        .args(["--container-name", &case.name]);
    let out = ok(output(&mut command));
    assert_eq!(out.status.code(), Some(0));
    let line: Value = ok(serde_json::from_slice(&out.stdout));
    assert_eq!(line["reason"], "image_unavailable", "{line}");
    assert!(gone(&host, &case.name));
    assert!(!case.request().exists(), "the request directory was left");
}
