//! The probe's caller (`src/bin/caller.rs`) with the runner's own binary
//! against a stand-in runtime, and a stand-in reader: a shell script that
//! makes the scratch as the reader makes it at the `--out` it is given,
//! writes request directories in it and prints the reader's lines, as its
//! scenario says. No database and no container runtime are needed. Each
//! test looks at what the caller printed, its exit status, the environment
//! each program was given, and that `--work` is gone afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LINE: &[u8] = include_bytes!("fixtures/contract/line.json");
const REQUEST: &[u8] = include_bytes!("fixtures/contract/request.json");
const PROGRAM: &str = "/opt/compare/polis-topic-compare";
const CALLER_SOURCE: &str = include_str!("../src/bin/caller.rs");
/// A runtime's inspections, generated from real ones (see the fixture's
/// README).
const CONTAINER: &str = include_str!("fixtures/inspection/container.json");
const IMAGE_INSPECTION: &str = include_str!("fixtures/inspection/image.json");
const IMAGE: &str = "generated-local/compare:test";

fn image_id() -> String {
    format!("sha256:{}", "ab".repeat(32))
}
/// Set in the caller's environment: only the reader may see it.
const DATABASE_MARKER: (&str, &str) = (
    "TOPIC_PROBE_QUEUE_DATABASE_URL",
    "postgresql://generated-marker@127.0.0.1:1/generated",
);
/// Set in the caller's environment: only the runner (and the runtime) may
/// see it.
const RUNTIME_MARKER: (&str, &str) = ("DOCKER_CONTEXT", "generated-runtime-marker");

/// Held while a stand-in is written and while any process is started, so
/// that no process started by another test's thread holds a stand-in open
/// for writing when it is run ("text file busy").
static STARTING: Mutex<()> = Mutex::new(());

fn start(command: &mut Command) -> Child {
    let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    command.spawn().unwrap()
}

fn executable(path: &Path, text: &str) {
    let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The stand-in reader. It records its arguments and environment beside
/// itself, finds its `--out`, and does what `reader-scenario` says.
const READER: &str = r#"#!/bin/sh
here=$(dirname "$0")
scenario=$(cat "$here/reader-scenario")
env > "$here/reader.env"
out=""; prev=""
for a in "$@"; do [ "$prev" = --out ] && out="$a"; prev="$a"; done
echo "$out" > "$here/reader.out"
[ "$scenario" = off ] && exit 0
mkdir -m 700 "$out" || exit 2
printf 'polis-topic-probe.scratch/1\n' > "$out/.polis-topic-probe-scratch"
chmod 600 "$out/.polis-topic-probe-scratch"
request() {
  mkdir -m 755 "$out/$1"
  cp "$here/request.json" "$out/$1/topic-compare-request.json"
  chmod 644 "$out/$1/topic-compare-request.json"
  echo '{"schema":"polis-topic-probe-reader.run/2","env":"test","job_id":"'"$1"'","zid":1,"outcome":"request","directory":"'"$1"'"}'
}
decline() {
  echo '{"schema":"polis-topic-probe-reader.run/2","env":"test","job_id":"'"$1"'","zid":1,"outcome":"not_compared","reason":"step_identity"}'
}
summary() {
  echo '{"schema":"polis-topic-probe-reader.summary/1","env":"test","runs":'"$1"',"requests":'"$2"',"not_compared":{}}'
}
case "$scenario" in
  three) request generated-a; decline generated-b; request generated-c; summary 3 2;;
  declined) decline generated-b; rm -rf "$out"; summary 1 0;;
  fails) request generated-a; exit 4;;
  fails-leaving) request generated-a; exit 4;;
  locks-parent) request generated-a; chmod 600 "$here"; exit 4;;
  hold)
    trap 'rm -rf "$out"; exit 5' TERM
    touch "$here/reader-started"
    while :; do sleep 0.05; done;;
  escape)
    request generated-a
    echo '{"schema":"polis-topic-probe-reader.run/2","env":"test","job_id":"x","zid":1,"outcome":"request","directory":"../generated-a"}'
    summary 2 2;;
  outside)
    request generated-a
    echo '{"schema":"polis-topic-probe-reader.run/2","env":"test","job_id":"x","zid":1,"outcome":"request","directory":"generated-none"}'
    summary 2 2;;
esac
[ "$scenario" = fails ] && rm -rf "$out"
exit 0
"#;

/// The stand-in runtime: answers the runtime's command line as a runtime
/// that honours every setting, for whatever request directory and name the
/// runner's `create` gives it (the baseline's and then the container's,
/// each removed before the next create); `runtime-scenario` `hold` keeps the
/// program running until it is removed.
const RUNTIME: &str = r#"#!/bin/sh
here=$(dirname "$0")
scenario=$(cat "$here/runtime-scenario")
echo "$1" >> "$here/runtime.trace"
env > "$here/runtime.env"
case "$1" in
image) cat "$here/image.json";;
create)
  rm -f "$here/gone"
  for a in "$@"; do
    case "$a" in
      --name=*) echo "${a#--name=}" > "$here/name";;
      --mount=*) s="${a#--mount=type=bind,source=}"; echo "${s%%,target=*}" > "$here/source";;
    esac
  done
  cat "$here/id";;
container)
  if [ -f "$here/gone" ]; then echo "Error: No such container: $3" >&2; exit 1; fi
  sed -e "s|@SOURCE@|$(cat "$here/source")|g" -e "s|@NAME@|$(cat "$here/name")|g" "$here/made.json";;
start)
  case "$scenario" in
    hold) touch "$here/started"; while [ ! -f "$here/gone" ]; do sleep 0.05; done;;
    *) cat "$here/line.json";;
  esac;;
rm) touch "$here/gone"; echo "$3";;
esac
exit 0
"#;

/// A stand-in runner, for the environment it is given: records it, prints
/// one line and removes its request directory, as the runner does.
const RUNNER: &str = r#"#!/bin/sh
here=$(dirname "$0")
env > "$here/runner.env"
dir=""; prev=""
for a in "$@"; do [ "$prev" = --request-dir ] && dir="$a"; prev="$a"; done
if [ "$(cat "$here/runner-scenario")" != keep ]; then
  rm -rf "$dir"
  scratch=$(dirname "$dir")
  [ "$(ls -A "$scratch")" = .polis-topic-probe-scratch ] && rm -rf "$scratch"
fi
echo '{"schema":"generated-runner-line","dir":"'"$(basename "$dir")"'"}'
"#;

fn id() -> String {
    "c0ffee".repeat(11)[..64].to_owned()
}

struct Case {
    base: PathBuf,
    work: PathBuf,
}

impl Case {
    fn new(test: &str, reader: &str, runtime: &str) -> Case {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("caller-{test}-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        executable(&base.join("reader.sh"), READER);
        executable(&base.join("runtime.sh"), RUNTIME);
        executable(&base.join("runner.sh"), RUNNER);
        std::fs::write(base.join("reader-scenario"), reader).unwrap();
        std::fs::write(base.join("runtime-scenario"), runtime).unwrap();
        std::fs::write(base.join("runner-scenario"), "clear").unwrap();
        std::fs::write(base.join("request.json"), REQUEST).unwrap();
        std::fs::write(base.join("line.json"), LINE).unwrap();
        std::fs::write(base.join("id"), format!("{}\n", id())).unwrap();
        // The generated inspection; the stand-in fills in the request
        // directory and the name the runner's create gives it.
        let made: Value = serde_json::from_str(
            &CONTAINER
                .replace("@ID@", &id())
                .replace("@HOSTNAME@", &id()[..12])
                .replace("@PROGRAM@", PROGRAM)
                .replace("@IMAGE_ID@", &image_id())
                .replace("@IMAGE@", IMAGE)
                // After any run of these tests: the runner holds the
                // creation time not before its own create.
                .replace("@CREATED@", "2999-01-01T00:00:00Z"),
        )
        .unwrap();
        let made = json!([made]);
        let image: Value = serde_json::from_str(
            &IMAGE_INSPECTION
                .replace("@IMAGE_ID@", &image_id())
                .replace("@IMAGE@", IMAGE),
        )
        .unwrap();
        std::fs::write(base.join("image.json"), json!([image]).to_string()).unwrap();
        std::fs::write(base.join("made.json"), made.to_string()).unwrap();
        let work = base.join("work");
        Case { base, work }
    }

    /// The caller, with the real runner (or the stand-in, `stand_in_runner`)
    /// and extra runner arguments.
    fn command(&self, stand_in_runner: bool, runner_extra: &[&str]) -> Command {
        self.command_with(stand_in_runner, &[], runner_extra, &self.work)
    }

    fn command_with(
        &self,
        stand_in_runner: bool,
        reader_extra: &[&str],
        runner_extra: &[&str],
        work: &Path,
    ) -> Command {
        let runner = if stand_in_runner {
            self.base.join("runner.sh")
        } else {
            PathBuf::from(env!("CARGO_BIN_EXE_polis-topic-probe-runner"))
        };
        let mut command = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-caller"));
        command
            .arg("--reader")
            .arg(self.base.join("reader.sh"))
            .arg("--runner")
            .arg(runner)
            .arg("--work")
            .arg(work)
            .args(["--", "--max-comments", "1000", "--env", "test"])
            .args(reader_extra)
            .args(["--", "--runtime"])
            .arg(self.base.join("runtime.sh"))
            .args(["--image", IMAGE, "--program", PROGRAM])
            .args(runner_extra)
            .env(DATABASE_MARKER.0, DATABASE_MARKER.1)
            .env(RUNTIME_MARKER.0, RUNTIME_MARKER.1)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, stand_in_runner: bool, runner_extra: &[&str]) -> Output {
        let out = start(&mut self.command(stand_in_runner, runner_extra))
            .wait_with_output()
            .unwrap();
        assert!(!self.work.exists(), "--work outlived the caller: {out:?}");
        out
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.base.join(name)).unwrap_or_default()
    }

    fn wait_for(&self, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.base.join(name).exists() {
            assert!(Instant::now() < deadline, "{name} never appeared");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn lines(out: &Output) -> Vec<Value> {
    let text = String::from_utf8(out.stdout.clone()).unwrap();
    assert!(text.is_empty() || text.ends_with('\n'), "{text}");
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn each_run_has_one_line_in_the_reader_s_order_and_nothing_else_and_work_is_gone() {
    let case = Case::new("three", "three", "line");
    let out = case.run(false, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let printed = lines(&out);
    assert_eq!(printed.len(), 3, "{printed:?}");
    for at in [0, 2] {
        assert_eq!(printed[at]["schema"], "polis-topic-probe-runner.line/2");
        assert_eq!(printed[at]["verdict"], "measured", "{}", printed[at]);
        assert_eq!(printed[at]["request_cleared"], true);
    }
    assert_eq!(printed[1]["schema"], "polis-topic-probe-reader.run/2");
    assert_eq!(printed[1]["outcome"], "not_compared");
    assert_eq!(printed[1]["job_id"], "generated-b");
    // The reader's --out is inside --work.
    let out_dir = case.read("reader.out");
    assert!(out_dir.trim().ends_with("/work/scratch"), "{out_dir}");
}

#[test]
fn only_the_reader_is_given_the_database_settings_and_only_the_runner_the_runtime_s() {
    let case = Case::new("environment", "three", "line");
    let out = case.run(true, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let printed = lines(&out);
    assert_eq!(printed.len(), 3, "{printed:?}");
    assert_eq!(printed[0]["dir"], "generated-a");
    assert_eq!(printed[2]["dir"], "generated-c");
    let reader = case.read("reader.env");
    assert!(reader.contains(DATABASE_MARKER.1), "{reader}");
    assert!(!reader.contains(RUNTIME_MARKER.1), "{reader}");
    let runner = case.read("runner.env");
    assert!(!runner.contains(DATABASE_MARKER.1), "{runner}");
    assert!(!runner.contains("DATABASE"), "{runner}");
    assert!(runner.contains(RUNTIME_MARKER.1), "{runner}");
    // Nothing but the runtime's variables.
    for entry in runner.lines() {
        let name = entry.split('=').next().unwrap_or("");
        assert!(
            ["HOME", "PATH", "PWD", "SHLVL", "_", "OLDPWD"].contains(&name)
                || name.starts_with("DOCKER_")
                || name == "XDG_RUNTIME_DIR",
            "the runner was given {name}"
        );
    }
}

#[test]
fn a_reader_that_is_off_or_declines_every_run_leaves_nothing() {
    let case = Case::new("off", "off", "line");
    let out = case.run(false, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty());
    let case = Case::new("declined", "declined", "line");
    let out = case.run(false, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let printed = lines(&out);
    assert_eq!(printed.len(), 1, "{printed:?}");
    assert_eq!(printed[0]["outcome"], "not_compared");
    assert!(
        case.read("runtime.trace").is_empty(),
        "a runner was started"
    );
}

#[test]
fn a_reader_that_failed_prints_nothing_starts_nothing_and_work_is_gone() {
    // It cleared its scratch, as the reader does.
    let case = Case::new("fails", "fails", "line");
    let out = case.run(false, &[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(case.read("runtime.trace").is_empty());
    // It left its scratch: the caller removes it and says so.
    let case = Case::new("fails-leaving", "fails-leaving", "line");
    let out = case.run(false, &[]);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("left what it should have removed"));
}

#[test]
fn work_that_cannot_be_looked_at_is_not_taken_for_gone() {
    // The reader takes the search permission off --work's parent, then
    // fails: the caller cannot remove --work, nor see whether it is there.
    // Only "no such file" proves it gone, so the caller says so and ends 6.
    let case = Case::new("locks-parent", "locks-parent", "line");
    let out = start(&mut case.command(false, &[]))
        .wait_with_output()
        .unwrap();
    let blind = std::fs::symlink_metadata(&case.work).is_err();
    std::fs::set_permissions(&case.base, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !blind {
        // A user whom modes do not stop (root): nothing to show here.
        eprintln!("skipped: file modes do not apply to this user");
        return;
    }
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("could not be removed"),
        "{out:?}"
    );
    // With access back, it is there: the caller was right not to say gone.
    assert!(case.work.join("scratch").is_dir());
}

#[test]
fn a_directory_the_reader_names_outside_its_scratch_starts_nothing() {
    for scenario in ["escape", "outside"] {
        let case = Case::new(scenario, scenario, "line");
        let out = case.run(false, &[]);
        assert_eq!(out.status.code(), Some(3), "{scenario}: {out:?}");
        assert!(out.stdout.is_empty(), "{scenario}");
        assert!(case.read("runtime.trace").is_empty(), "{scenario}");
    }
}

#[test]
fn a_runner_that_fails_stops_the_probe_and_work_is_gone() {
    let case = Case::new("runner-fails", "three", "line");
    let out = case.run(false, &["--cpus", "x"]);
    assert_eq!(out.status.code(), Some(4), "{out:?}");
    assert!(out.stdout.is_empty());
    // A runner that leaves its request directory: the caller removes it.
    let case = Case::new("runner-keeps", "three", "line");
    std::fs::write(case.base.join("runner-scenario"), "keep").unwrap();
    let out = case.run(true, &[]);
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    assert_eq!(lines(&out).len(), 3);
}

#[test]
fn a_signal_while_the_reader_reads_is_passed_on_and_work_is_gone() {
    let case = Case::new("signal-reader", "hold", "line");
    let child = start(&mut case.command(false, &[]));
    case.wait_for("reader-started");
    let killed = start(Command::new("kill").args(["-TERM", &child.id().to_string()]))
        .wait()
        .unwrap();
    assert!(killed.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(!case.work.exists());
    assert!(case.read("runtime.trace").is_empty());
}

#[test]
fn a_signal_while_a_runner_runs_is_passed_on_its_line_printed_and_work_is_gone() {
    let case = Case::new("signal-runner", "three", "hold");
    let child = start(&mut case.command(false, &[]));
    case.wait_for("started");
    let killed = start(Command::new("kill").args(["-TERM", &child.id().to_string()]))
        .wait()
        .unwrap();
    assert!(killed.success());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let printed = lines(&out);
    assert_eq!(printed.len(), 1, "{printed:?}");
    assert_eq!(printed[0]["reason"], "interrupted");
    assert_eq!(printed[0]["removed"], true);
    assert!(!case.work.exists());
    // The second request was never run: two creates, the first request's
    // baseline and its container.
    let creates = case
        .read("runtime.trace")
        .lines()
        .filter(|l| *l == "create")
        .count();
    assert_eq!(creates, 2);
}

#[test]
fn work_that_exists_or_a_shared_parent_or_the_caller_s_own_arguments_are_refused() {
    let case = Case::new("refused", "three", "line");
    std::fs::create_dir(&case.work).unwrap();
    std::fs::write(case.work.join("generated-kept"), "x").unwrap();
    let out = start(&mut case.command(false, &[]))
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        case.work.join("generated-kept").exists(),
        "an existing --work was touched"
    );
    assert!(case.read("reader.out").is_empty(), "the reader was started");
    std::fs::remove_dir_all(&case.work).unwrap();

    let shared = case.base.join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = start(&mut case.command_with(false, &[], &[], &shared.join("work")))
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(!shared.join("work").exists());
    assert!(case.read("reader.out").is_empty(), "the reader was started");

    // The reader's --out and the runner's --request-dir are the caller's.
    for (reader, runner) in [
        (&["--out", "/generated"][..], &[][..]),
        (&[][..], &["--request-dir", "/generated"][..]),
    ] {
        let out = start(&mut case.command_with(false, reader, runner, &case.work))
            .wait_with_output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(!case.work.exists());
        assert!(case.read("reader.out").is_empty(), "the reader was started");
    }
}

#[test]
fn the_caller_names_no_connection_string_and_reads_no_setting_itself() {
    for word in [
        "postgres",
        "Postgres",
        "DATABASE",
        "_URL",
        "PGHOST",
        "PGPASSWORD",
        "TOPIC_PROBE_",
        "TcpStream",
        "UnixStream",
        "std::net",
        "env::var",
    ] {
        assert!(!CALLER_SOURCE.contains(word), "the caller names {word}");
    }
}
