//! The runner against a stand-in runtime: a shell script that answers the
//! runtime's command line (`image inspect`, `create`, `container inspect`,
//! `start --attach`, `rm --force`) from files beside it, and writes every
//! command it was given to a trace. No container runtime is needed; each
//! test makes a scratch as the reader makes one, runs the runner's binary on
//! its request directory, and looks at the trace, the line and the
//! directory afterwards.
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
/// The mark of the reader's scratch, and its bytes.
const MARK: &str = ".polis-topic-probe-scratch";
const MARK_TEXT: &str = "polis-topic-probe.scratch/1\n";
/// Held while the stand-in runtime is written and while any process is
/// started: a process started while another test's thread holds that file
/// open for writing would keep it open, and the runtime could not then be
/// run ("text file busy").
static STARTING: Mutex<()> = Mutex::new(());

fn start(command: &mut Command) -> Child {
    let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
    command.spawn().unwrap()
}

/// A new directory with `mode`.
fn make_dir(path: &Path, mode: u32) {
    std::fs::create_dir(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}
const IMAGE: &str = "generated-local/compare:test";

/// The id the stand-in's `create` prints.
fn id() -> String {
    "c0ffee".repeat(11)[..64].to_owned()
}

/// The stand-in runtime. `scenario` beside it says what it does.
const RUNTIME: &str = r#"#!/bin/sh
here=$(dirname "$0")
scenario=$(cat "$here/scenario")
echo "$*" >> "$here/trace"
case "$1" in
image)
  [ "$scenario" = no-image ] && { echo "Error: No such image" >&2; exit 1; }
  echo '[{"Config":{"Env":["PATH=/usr/local/bin:/usr/bin:/bin","LANG=C.UTF-8"]}}]';;
create)
  case "$scenario" in
    busy) echo 'Error response from daemon: Conflict. The container name "/x" is already in use by container "abc". You have to remove (or rename) that container to be able to reuse that name.' >&2; exit 125;;
    no-id) echo created;;
    *) cat "$here/id";;
  esac;;
container)
  if [ -f "$here/gone" ]; then
    [ "$scenario" = inspect-fails ] && { echo "Cannot connect to the runtime" >&2; exit 1; }
    echo "Error: No such container: $3" >&2; exit 1
  fi
  cat "$here/made.json";;
start)
  case "$scenario" in
    hold) touch "$here/started"; while [ ! -f "$here/gone" ]; do sleep 0.05; done;;
    *) cat "$here/stdout";;
  esac;;
rm)
  touch "$here/gone"
  [ "$scenario" = rm-fails ] && { echo "Error: could not remove" >&2; exit 1; }
  echo "$3";;
esac
exit 0
"#;

struct Sim {
    base: PathBuf,
    scratch: PathBuf,
    request: PathBuf,
    name: String,
}

impl Sim {
    /// A base directory of its own (owner-only), the stand-in runtime in it,
    /// and a marked scratch beside it with one request directory.
    fn new(test: &str, scenario: &str, stdout: &[u8]) -> Sim {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("sim-{test}-{}-{nanos}", std::process::id()));
        make_dir(&base, 0o700);
        // The scratch as the reader makes it: owner-only, marked.
        let scratch = base.join("scratch");
        make_dir(&scratch, 0o700);
        std::fs::write(scratch.join(MARK), MARK_TEXT).unwrap();
        let request = scratch.join("00000000-0000-4000-8000-000000000001");
        make_dir(&request, 0o755);
        std::fs::write(request.join("topic-compare-request.json"), REQUEST).unwrap();
        let runtime = base.join("runtime.sh");
        {
            let _held = STARTING.lock().unwrap_or_else(|e| e.into_inner());
            std::fs::write(&runtime, RUNTIME).unwrap();
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(base.join("scenario"), scenario).unwrap();
        std::fs::write(base.join("id"), format!("{}\n", id())).unwrap();
        std::fs::write(base.join("stdout"), stdout).unwrap();
        std::fs::write(base.join("trace"), "").unwrap();
        let sim = Sim {
            base,
            scratch,
            request,
            name: format!("generated-sim-{test}"),
        };
        sim.made(|_| {});
        sim
    }

    /// The inspection the stand-in gives, as a runtime that honours every
    /// setting gives it, edited.
    fn made(&self, edit: impl Fn(&mut Value)) {
        let source = self.request.canonicalize().unwrap();
        let mut made = json!({
            "Id": id(),
            "Name": format!("/{}", self.name),
            "Config": {
                "User": "65534:65534",
                "Env": ["PATH=/usr/local/bin:/usr/bin:/bin", "LANG=C.UTF-8"],
                "Entrypoint": [PROGRAM],
                "Cmd": ["/request"],
                "WorkingDir": "/request",
                "OpenStdin": false,
                "Tty": false
            },
            "HostConfig": {
                "NetworkMode": "none",
                "ReadonlyRootfs": true,
                "CapDrop": ["ALL"],
                "CapAdd": null,
                "Privileged": false,
                "SecurityOpt": ["no-new-privileges"],
                "IpcMode": "none",
                "CgroupnsMode": "private",
                "PidMode": "",
                "UsernsMode": "",
                "NanoCpus": 1_000_000_000i64,
                "Memory": 1_610_612_736i64,
                "MemorySwap": 1_610_612_736i64,
                "PidsLimit": 16,
                "Binds": null,
                "VolumesFrom": null,
                "Devices": [],
                "LogConfig": {"Type": "none", "Config": {}},
                "PortBindings": {},
                "PublishAllPorts": false
            },
            "Mounts": [{"Type": "bind", "Source": source.to_str().unwrap(), "Destination": "/request", "Mode": "", "RW": false}],
            "State": {"ExitCode": 0, "OOMKilled": false, "Running": false, "Error": ""}
        });
        edit(&mut made);
        std::fs::write(self.base.join("made.json"), json!([made]).to_string()).unwrap();
    }

    fn command(&self, request: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-runner"));
        command
            .arg("--runtime")
            .arg(self.base.join("runtime.sh"))
            .args(["--image", IMAGE, "--program", PROGRAM])
            .arg("--request-dir")
            .arg(request)
            .args(["--container-name", &self.name, "--time-limit-ms", "20000"])
            .stdin(Stdio::null());
        command
    }

    /// Runs the runner on the request directory: its line. Every exit path
    /// that writes a line has cleared the request directory and, since it
    /// held nothing else, the scratch.
    fn run(&self) -> Value {
        let mut command = self.command(&self.request);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        self.line_of(start(&mut command).wait_with_output().unwrap())
    }

    fn line_of(&self, out: Output) -> Value {
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            text.ends_with('\n') && text.matches('\n').count() == 1,
            "{text}"
        );
        let line: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(line["schema"], "polis-topic-probe-runner.line/2");
        assert_eq!(line["request_cleared"], true, "{line}");
        assert!(!self.request.exists(), "the request directory was left");
        assert!(!self.scratch.exists(), "the scratch was left");
        line
    }

    fn trace(&self) -> Vec<String> {
        std::fs::read_to_string(self.base.join("trace"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The commands' first words, in order.
    fn verbs(&self) -> Vec<String> {
        self.trace()
            .iter()
            .map(|l| l.split(' ').next().unwrap_or("").to_owned())
            .collect()
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[test]
fn a_run_acts_on_the_created_id_and_proves_its_isolation_before_it_starts() {
    let sim = Sim::new("straight", "line", LINE);
    let line = sim.run();
    assert_eq!(line["verdict"], "measured", "{line}");
    assert_eq!(line["reason"], Value::Null);
    assert_eq!(line["removed"], true);
    assert_eq!(
        sim.verbs(),
        [
            "image",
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
fn a_signal_ends_the_run_with_its_container_and_its_request_removed() {
    let sim = Sim::new("signal", "hold", LINE);
    let mut command = sim.command(&sim.request);
    command.stdout(Stdio::piped());
    let child = start(&mut command);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !sim.base.join("started").exists() {
        assert!(Instant::now() < deadline, "the program never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    let killed = start(Command::new("kill").args(["-TERM", &child.id().to_string()]))
        .wait()
        .unwrap();
    assert!(killed.success());
    let line = sim.line_of(child.wait_with_output().unwrap());
    assert_eq!(line["reason"], "interrupted", "{line}");
    assert_eq!(line["removed"], true);
}

#[test]
fn an_image_not_there_still_clears_the_request() {
    let sim = Sim::new("no-image", "no-image", LINE);
    let line = sim.run();
    assert_eq!(line["reason"], "image_unavailable", "{line}");
    assert_eq!(sim.verbs(), ["image"]);
}

#[test]
fn a_request_directory_outside_the_reader_s_scratch_is_refused_and_left_as_it_was() {
    let sim = Sim::new("unmarked", "line", LINE);
    // A directory of the same user, owner-only, with no mark.
    let plain = sim.base.join("plain");
    make_dir(&plain, 0o700);
    let request = plain.join("request");
    make_dir(&request, 0o755);
    std::fs::write(request.join("topic-compare-request.json"), REQUEST).unwrap();
    let mut command = sim.command(&request);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = start(&mut command).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    assert!(request.join("topic-compare-request.json").exists());
    assert!(sim.trace().is_empty(), "{:?}", sim.trace());
}
