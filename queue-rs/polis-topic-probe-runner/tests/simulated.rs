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
/// A runtime's inspections of a container made with the runner's defaults
/// and of its image, generated from real ones (see the fixture's README).
const CONTAINER: &str = include_str!("fixtures/inspection/container.json");
const IMAGE_INSPECTION: &str = include_str!("fixtures/inspection/image.json");
const PROGRAM: &str = "/opt/compare/polis-topic-compare";
/// The mark of the reader's scratch, and its bytes.
const MARK: &str = ".polis-topic-probe-scratch";
const MARK_TEXT: &str = "polis-topic-probe.scratch/1\n";
/// The isolation properties the runner promises and proves, by name: the
/// fixed set on its line. No private user namespace among them.
const PROVEN: [&str; 23] = [
    "network",
    "read-only",
    "user",
    "cap-drop",
    "privileged",
    "no-new-privileges",
    "ipc",
    "cgroupns",
    "pid-namespace",
    "cpus",
    "memory",
    "memory-swap",
    "pids-limit",
    "tmpfs",
    "mount",
    "devices",
    "log-driver",
    "entrypoint",
    "stdin",
    "environment",
    "ports",
    "image",
    "configuration",
];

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

fn image_id() -> String {
    format!("sha256:{}", "ab".repeat(32))
}

/// The id the stand-in's `create` prints.
fn id() -> String {
    "c0ffee".repeat(11)[..64].to_owned()
}

/// The id the stand-in's `create` prints for the baseline.
fn baseline_id() -> String {
    "ba5e11".repeat(11)[..64].to_owned()
}

/// When the stand-in says the container was made: after any run of these
/// tests (the runner holds it not before its own `create`).
const LATER: &str = "2999-01-01T00:00:00Z";

/// The stand-in runtime. `scenario` beside it says what it does.
const RUNTIME: &str = r#"#!/bin/sh
here=$(dirname "$0")
scenario=$(cat "$here/scenario")
echo "$*" >> "$here/trace"
case "$1" in
image)
  [ "$scenario" = no-image ] && { echo "Error: No such image" >&2; exit 1; }
  cat "$here/image.json";;
create)
  case "$scenario" in
    busy) echo 'Error response from daemon: Conflict. The container name "/x" is already in use by container "abc". You have to remove (or rename) that container to be able to reuse that name.' >&2; exit 125;;
    no-id) echo created;;
    *) case " $* " in
         *" --name="*"-baseline "*) cat "$here/baseline-id";;
         *) cat "$here/id";;
       esac;;
  esac;;
container)
  if [ "$3" = "$(cat "$here/baseline-id")" ]; then
    [ -f "$here/baseline-gone" ] && { echo "Error: No such container: $3" >&2; exit 1; }
    cat "$here/baseline.json"; exit 0
  fi
  if [ -f "$here/gone" ]; then
    [ "$scenario" = inspect-fails ] && { echo "Cannot connect to the runtime" >&2; exit 1; }
    echo "Error: No such container: $3" >&2; exit 1
  fi
  # After the program, a second reading of the state may differ.
  if [ -f "$here/state-read" ] && [ -f "$here/made-late.json" ]; then cat "$here/made-late.json"; exit 0; fi
  if [ -f "$here/after-start" ]; then touch "$here/state-read"; cat "$here/ran.json"; exit 0; fi
  cat "$here/made.json";;
start)
  touch "$here/after-start"
  case "$scenario" in
    hold) touch "$here/started"; while [ ! -f "$here/gone" ]; do sleep 0.05; done;;
    *) cat "$here/stdout";;
  esac;;
rm)
  if [ "$3" = "$(cat "$here/baseline-id")" ]; then
    touch "$here/baseline-gone"
    [ "$scenario" = baseline-rm-fails ] && { echo "Error: could not remove" >&2; exit 1; }
    echo "$3"; exit 0
  fi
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
        std::fs::write(base.join("baseline-id"), baseline_id()).unwrap();
        std::fs::write(base.join("stdout"), stdout).unwrap();
        std::fs::write(base.join("trace"), "").unwrap();
        let mut image: Value = serde_json::from_str(
            &IMAGE_INSPECTION
                .replace("@IMAGE_ID@", &image_id())
                .replace("@IMAGE@", IMAGE),
        )
        .unwrap();
        if scenario == "image-no-env" {
            image["Config"]["Env"] = Value::Null;
        }
        std::fs::write(base.join("image.json"), json!([image]).to_string()).unwrap();
        let sim = Sim {
            base,
            scratch,
            request,
            name: format!("generated-sim-{test}"),
        };
        sim.made(|_| {});
        sim.baseline(|_| {});
        sim
    }

    /// The inspections the stand-in gives, as a runtime that honours every
    /// setting gives them (the generated fixture), edited: before the
    /// program starts (its state left as created, never started) and after.
    fn made(&self, edit: impl Fn(&mut Value)) {
        self.write_made("ran.json", &edit, false);
        self.write_made("made.json", &edit, true);
    }

    /// The inspection before the program starts alone, edited, its state
    /// included.
    fn made_before(&self, edit: impl Fn(&mut Value)) {
        self.write_made("made.json", &edit, false);
    }

    /// The inspection a second reading after the program gives.
    fn made_late(&self, edit: impl Fn(&mut Value)) {
        self.write_made("made-late.json", &edit, false);
    }

    /// The baseline's inspection (the same settings, its own id and name,
    /// no request), edited.
    fn baseline(&self, edit: impl Fn(&mut Value)) {
        let mut v = self.inspection(&baseline_id(), &format!("{}-baseline", self.name));
        edit(&mut v);
        std::fs::write(self.base.join("baseline.json"), json!([v]).to_string()).unwrap();
    }

    fn inspection(&self, id: &str, name: &str) -> Value {
        let source = self.request.canonicalize().unwrap();
        let text = CONTAINER
            .replace("@ID@", id)
            .replace("@HOSTNAME@", &id[..12])
            .replace("@NAME@", name)
            .replace("@SOURCE@", source.to_str().unwrap())
            .replace("@PROGRAM@", PROGRAM)
            .replace("@IMAGE_ID@", &image_id())
            .replace("@IMAGE@", IMAGE)
            .replace("@CREATED@", LATER);
        serde_json::from_str(&text).unwrap()
    }

    fn write_made(&self, file: &str, edit: &impl Fn(&mut Value), created: bool) {
        let mut made = self.inspection(&id(), &self.name);
        let state = made["State"].clone();
        edit(&mut made);
        if created {
            made["State"] = state;
        }
        std::fs::write(self.base.join(file), json!([made]).to_string()).unwrap();
    }

    /// The stand-in's inspection, its text edited (for what a JSON value
    /// cannot hold, such as a key twice).
    fn made_text(&self, edit: impl Fn(&str) -> String) {
        let path = self.base.join("made.json");
        let text = std::fs::read_to_string(&path).unwrap();
        let edited = edit(&text);
        assert_ne!(text, edited, "the edit changed nothing");
        std::fs::write(path, edited).unwrap();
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

    /// Every command after a create names an id a create printed and never
    /// a name; only the request's container is started.
    fn only_the_id_after_create(&self) {
        for command in self.trace() {
            if command.starts_with("create ") {
                assert!(
                    command.contains(&format!("--name={} ", self.name))
                        || command.contains(&format!("--name={}-baseline ", self.name)),
                    "{command}"
                );
                continue;
            }
            if (command.starts_with("container ") || command.starts_with("rm "))
                && command.ends_with(&baseline_id())
            {
                continue;
            }
            assert!(
                !command
                    .split(' ')
                    .any(|w| w == self.name || w == format!("/{}", self.name)),
                "a command named the container by its name: {command}"
            );
            if command.starts_with("container ")
                || command.starts_with("start ")
                || command.starts_with("rm ")
            {
                assert!(command.ends_with(&id()), "{command}");
            }
        }
    }
}

impl Drop for Sim {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

fn line_with(edit: impl Fn(&mut Value)) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(LINE).unwrap();
    edit(&mut v);
    let mut out = v.to_string().into_bytes();
    out.push(b'\n');
    out
}

#[test]
fn a_run_acts_on_the_created_id_and_proves_its_isolation_before_it_starts() {
    let sim = Sim::new("straight", "line", LINE);
    let line = sim.run();
    assert_eq!(line["verdict"], "measured", "{line}");
    assert_eq!(line["reason"], Value::Null);
    assert_eq!(line["removed"], true);
    let proven: Vec<&str> = line["isolation"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(proven, PROVEN);
    assert!(!proven.iter().any(|p| p.starts_with("userns")));
    assert_eq!(
        sim.verbs(),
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
    // The baseline first: made with the same settings and no request, read,
    // removed by its id, never started.
    let trace = sim.trace();
    assert!(trace[1].contains(&format!("--name={}-baseline ", sim.name)));
    assert!(!trace[1].contains("--mount=") && !trace[1].contains("--tmpfs="));
    assert!(trace[2].ends_with(&baseline_id()) && trace[3].ends_with(&baseline_id()));
    assert!(trace[5].contains("--mount=type=bind,source="));
    sim.only_the_id_after_create();
}

#[test]
fn a_name_already_taken_is_not_compared_and_nothing_is_touched() {
    let sim = Sim::new("busy", "busy", LINE);
    let line = sim.run();
    assert_eq!(line["verdict"], "not_compared");
    assert_eq!(line["reason"], "name_in_use", "{line}");
    assert_eq!(line["removed"], false);
    assert_eq!(sim.verbs(), ["image", "create"], "{:?}", sim.trace());
}

#[test]
fn a_create_that_printed_no_id_touches_nothing() {
    let sim = Sim::new("no-id", "no-id", LINE);
    let line = sim.run();
    assert_eq!(line["reason"], "runtime_failed", "{line}");
    assert_eq!(line["detail"], "create");
    assert_eq!(line["removed"], false);
    assert_eq!(sim.verbs(), ["image", "create"], "{:?}", sim.trace());
}

#[test]
fn an_inspection_without_its_pid_and_user_namespace_fields_never_starts_the_program() {
    let sim = Sim::new("omitted", "line", LINE);
    sim.made(|v| {
        let host = v["HostConfig"].as_object_mut().unwrap();
        host.remove("PidMode");
        host.remove("UsernsMode");
    });
    let line = sim.run();
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "pid-namespace");
    assert_eq!(line["isolation"], json!([]));
    assert_eq!(line["removed"], true);
    assert!(
        !sim.verbs().iter().any(|v| v == "start"),
        "{:?}",
        sim.trace()
    );
    sim.only_the_id_after_create();
    // An inspection of another container than the one created proves
    // nothing either.
    let sim = Sim::new("other", "line", LINE);
    sim.made(|v| v["Id"] = json!("d".repeat(64)));
    let line = sim.run();
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "inspect");
    assert!(!sim.verbs().iter().any(|v| v == "start"));
}

/// A test's name and an edit of the stand-in's inspection.
type Edit = (&'static str, fn(&mut Value));

/// The program was never started, the line proves nothing, and the
/// container made for it is gone.
fn never_started(sim: &Sim, line: &Value, setting: &str) {
    assert_eq!(line["verdict"], "not_compared", "{line}");
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], setting, "{line}");
    assert_eq!(line["isolation"], json!([]), "{line}");
    assert_eq!(line["observation"], Value::Null);
    assert!(
        !sim.verbs().iter().any(|v| v == "start"),
        "{setting}: {:?}",
        sim.trace()
    );
    sim.only_the_id_after_create();
}

#[test]
fn a_changed_or_added_environment_entry_never_starts_the_program() {
    let edits: [Edit; 4] = [
        ("path", |v| {
            v["Config"]["Env"][0] = json!("PATH=/unexpected:/usr/bin:/bin")
        }),
        ("lang", |v| v["Config"]["Env"][1] = json!("LANG=unexpected")),
        ("added", |v| {
            v["Config"]["Env"] = json!([
                "PATH=/usr/local/bin:/usr/bin:/bin",
                "LANG=C.UTF-8",
                "PATH=/unexpected"
            ])
        }),
        ("gone", |v| {
            v["Config"].as_object_mut().unwrap().remove("Env");
        }),
    ];
    for (test, edit) in edits {
        let sim = Sim::new(&format!("env-{test}"), "line", LINE);
        sim.made(edit);
        let line = sim.run();
        never_started(&sim, &line, "environment");
        assert_eq!(line["removed"], true, "{line}");
    }
    // An image whose inspection reports no environment: nothing is made.
    let sim = Sim::new("env-image", "image-no-env", LINE);
    let line = sim.run();
    assert_eq!(line["reason"], "isolation_unavailable", "{line}");
    assert_eq!(line["detail"], "environment");
    assert_eq!(line["removed"], false);
    assert_eq!(sim.verbs(), ["image"], "{:?}", sim.trace());
}

#[test]
fn a_device_request_or_a_device_rule_never_starts_the_program() {
    let edits: [Edit; 2] = [
        (
            "gpu",
            |v| {
                v["HostConfig"]["DeviceRequests"] =
                    json!([{"Driver": "nvidia", "Count": 1, "Capabilities": [["gpu"]]}])
            },
        ),
        ("rule", |v| {
            v["HostConfig"]["DeviceCgroupRules"] = json!(["c 1:3 r"])
        }),
    ];
    for (test, edit) in edits {
        let sim = Sim::new(&format!("dev-{test}"), "line", LINE);
        sim.made(edit);
        let line = sim.run();
        never_started(&sim, &line, "devices");
    }
    // Neither list reported, by the baseline or the container: none, in the
    // form this runtime reports none.
    let unreported = |v: &mut Value| {
        let host = v["HostConfig"].as_object_mut().unwrap();
        host.remove("DeviceRequests");
        host.remove("DeviceCgroupRules");
    };
    let sim = Sim::new("dev-unreported", "line", LINE);
    sim.made(unreported);
    sim.baseline(unreported);
    let line = sim.run();
    assert_eq!(line["verdict"], "measured", "{line}");
    // Left out by the container where the baseline reports them: another
    // form, refused.
    let sim = Sim::new("dev-left-out", "line", LINE);
    sim.made(unreported);
    let line = sim.run();
    never_started(&sim, &line, "devices");
}

/// The runner refused its arguments as misuse: exit 2, nothing on standard
/// output, nothing asked of the runtime, the request directory as it was.
fn misused(sim: &Sim, out: Output) {
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(sim.trace().is_empty(), "{:?}", sim.trace());
    assert!(sim.request.join("topic-compare-request.json").exists());
}

#[test]
fn a_limit_not_reported_never_starts_the_program_and_an_oversized_one_is_never_asked_for() {
    let oversized = "9223372036854775808";
    for (field, setting, flag, value) in [
        ("PidsLimit", "pids-limit", "--pids", oversized),
        ("Memory", "memory", "--memory-bytes", oversized),
        ("NanoCpus", "cpus", "--cpus", "10000000000"),
    ] {
        // Not reported: the program never starts.
        let sim = Sim::new(&format!("limit-{setting}"), "line", LINE);
        sim.made(|v| {
            let host = v["HostConfig"].as_object_mut().unwrap();
            host.remove(field);
            if field == "Memory" {
                host.remove("MemorySwap");
            }
        });
        let line = sim.run();
        never_started(&sim, &line, setting);
        // Oversized, reported or not: refused before anything is asked of
        // the runtime.
        for reported in [false, true] {
            let sim = Sim::new(&format!("limit-{setting}-{reported}"), "line", LINE);
            if !reported {
                sim.made(|v| {
                    v["HostConfig"].as_object_mut().unwrap().remove(field);
                });
            }
            let mut command = sim.command(&sim.request);
            command
                .args([flag, value])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            misused(&sim, start(&mut command).wait_with_output().unwrap());
        }
    }
}

#[test]
fn conflicting_security_options_a_null_argument_or_a_key_twice_never_start_the_program() {
    // Both options: the runtime applies the last, and privilege gain is
    // allowed (the kernel's NoNewPrivs reads 0).
    let sim = Sim::new("conflict", "line", LINE);
    sim.made(|v| {
        v["HostConfig"]["SecurityOpt"] = json!(["no-new-privileges", "no-new-privileges=false"])
    });
    let line = sim.run();
    never_started(&sim, &line, "no-new-privileges");
    // A command with a null after the program's argument.
    let sim = Sim::new("null-arg", "line", LINE);
    sim.made(|v| v["Config"]["Cmd"] = json!(["/request", null]));
    let line = sim.run();
    never_started(&sim, &line, "entrypoint");
    // A key twice: the device request, then null (a reader that keeps the
    // last would see none).
    let sim = Sim::new("dup-devices", "line", LINE);
    sim.made_text(|t| {
        t.replace(
            r#""DeviceRequests":null"#,
            r#""DeviceRequests":[{"Count":1,"Capabilities":[["gpu"]]}],"DeviceRequests":null"#,
        )
    });
    let line = sim.run();
    never_started(&sim, &line, "duplicate_key");
}

#[test]
fn a_cpu_figure_that_would_overflow_is_never_asked_for() {
    // Once wrapped to --cpus=0.250 in a release build; the stand-in here
    // reports exactly that limit, so only the argument's own check stops it.
    let sim = Sim::new("cpu-overflow", "line", LINE);
    sim.made(|v| v["HostConfig"]["NanoCpus"] = json!(250_000_000));
    let mut command = sim.command(&sim.request);
    command
        .args(["--cpus", "18446744073709551.866"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    misused(&sim, start(&mut command).wait_with_output().unwrap());
}

#[test]
fn a_value_that_could_carry_an_option_is_never_put_in_the_runtime_s_command() {
    for (flag, value) in [
        ("--image", "--privileged"),
        ("--image", "a,b"),
        ("--program", "/bin/sh -c"),
        ("--program", "relative"),
        ("--container-name", "-x-"),
        ("--pids", "+16"),
        ("--memory-bytes", "1e9"),
        ("--user", "0:0"),
    ] {
        let sim = Sim::new("arg", "line", LINE);
        let mut command = sim.command(&sim.request);
        command
            .args([flag, value])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        misused(&sim, start(&mut command).wait_with_output().unwrap());
    }
}

#[test]
fn an_unknown_field_in_a_compared_part_never_starts_the_program() {
    let edits: [Edit; 5] = [
        ("unknown:Generated", |v| v["Generated"] = json!(true)),
        ("unknown:HostConfig.Annotations", |v| {
            v["HostConfig"]["Annotations"] = json!({"generated": "x"})
        }),
        ("unknown:Config.Generated", |v| {
            v["Config"]["Generated"] = json!(null)
        }),
        ("unknown:Mounts.Generated", |v| {
            v["Mounts"][0]["Generated"] = json!(0)
        }),
        ("unknown:NetworkSettings.Networks.bridge", |v| {
            v["NetworkSettings"]["Networks"]["bridge"] = json!({})
        }),
    ];
    for (detail, edit) in edits {
        let sim = Sim::new("unknown", "line", LINE);
        sim.made(edit);
        let line = sim.run();
        never_started(&sim, &line, detail);
        assert_eq!(line["removed"], true);
    }
}

#[test]
fn a_kill_without_the_memory_flag_is_read_again_before_it_is_reported() {
    let killed = |flag: bool| {
        move |v: &mut Value| {
            v["State"]["ExitCode"] = json!(137);
            v["State"]["OOMKilled"] = json!(flag);
        }
    };
    // The flag set at the second reading: the memory limit.
    let sim = Sim::new("oom-late", "line", LINE);
    sim.made(killed(false));
    sim.made_late(killed(true));
    let line = sim.run();
    assert_eq!(line["verdict"], "not_compared");
    assert_eq!(line["reason"], "memory_limit", "{line}");
    assert_eq!(line["oom_killed"], true);
    assert_eq!(line["observation"], Value::Null);
    let after_start = |sim: &Sim| {
        let verbs = sim.verbs();
        let at = verbs.iter().position(|v| v == "start").unwrap();
        verbs[at + 1..]
            .iter()
            .take_while(|v| *v != "rm")
            .filter(|v| *v == "container")
            .count()
    };
    assert_eq!(after_start(&sim), 2, "{:?}", sim.trace());
    // Still false: the program failed, and the line says the flag was not
    // confirmed.
    let sim = Sim::new("oom-never", "line", LINE);
    sim.made(killed(false));
    let line = sim.run();
    assert_eq!(line["verdict"], "not_compared");
    assert_eq!(line["reason"], "program_failed", "{line}");
    assert_eq!(line["detail"], "oom_unconfirmed");
    assert_eq!(line["oom_killed"], false);
    assert_eq!(after_start(&sim), 2, "{:?}", sim.trace());
    // The flag set at the first reading, or another failure: read once.
    let sim = Sim::new("oom-first", "line", LINE);
    sim.made(killed(true));
    let line = sim.run();
    assert_eq!(line["reason"], "memory_limit", "{line}");
    assert_eq!(after_start(&sim), 1, "{:?}", sim.trace());
    let sim = Sim::new("exit-3", "line", LINE);
    sim.made(|v| v["State"]["ExitCode"] = json!(3));
    let line = sim.run();
    assert_eq!(line["reason"], "program_failed", "{line}");
    assert_eq!(line["detail"], Value::Null);
    assert_eq!(after_start(&sim), 1, "{:?}", sim.trace());
}

#[test]
fn a_removal_that_failed_or_was_not_confirmed_is_never_removed() {
    for scenario in ["rm-fails", "inspect-fails"] {
        let equal = |v: &mut Value| {
            v["chain"] = json!({"map": "equal", "layers": "equal"});
            v["chain_identical"] = json!({"map": true, "layers": true});
            v["measured"] = json!(0);
            v["verdict"] = json!("equal");
        };
        let sim = Sim::new(scenario, scenario, &line_with(equal));
        let line = sim.run();
        assert_eq!(line["removed"], false, "{scenario}: {line}");
        assert_eq!(line["verdict"], "not_compared", "{scenario}: {line}");
        assert_eq!(line["reason"], "runtime_failed", "{scenario}: {line}");
        assert_eq!(line["detail"], "remove", "{scenario}: {line}");
        assert_eq!(line["observation"], Value::Null);
        sim.only_the_id_after_create();
    }
}

#[test]
fn equal_with_both_chain_flags_false_is_not_relayed() {
    let sim = Sim::new(
        "false-equal",
        "line",
        &line_with(|v| {
            v["chain"] = json!({"map": "equal", "layers": "equal"});
            v["measured"] = json!(0);
            v["verdict"] = json!("equal");
        }),
    );
    let line = sim.run();
    assert_eq!(line["reason"], "line_inconsistent", "{line}");
    assert_eq!(line["detail"], "chain_identical");
    assert_eq!(line["verdict"], "not_compared");
}

#[test]
fn bytes_after_the_one_line_put_the_stream_over_its_bound() {
    // The line padded to the bound, newline included, then four bytes more:
    // the first 4,096 bytes are a valid line, the stream is 4,100.
    let text = String::from_utf8_lossy(LINE).trim_end().to_owned();
    let padded = format!("{text:<4095}\ntail");
    assert_eq!(padded.len(), 4100);
    let sim = Sim::new("extra", "line", padded.as_bytes());
    let line = sim.run();
    assert_eq!(line["reason"], "output_over_bound", "{line}");
    assert_eq!(line["detail"], "stdout");
    assert_eq!(line["stdout_bytes"], 4100);
    assert_eq!(line["observation"], Value::Null);
    // Bytes after the line but within the bound: not one line.
    let sim = Sim::new("tail", "line", format!("{text}\ntail").as_bytes());
    let line = sim.run();
    assert_eq!(line["reason"], "line_inconsistent", "{line}");
    assert_eq!(line["detail"], "not_one_line");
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
    sim.only_the_id_after_create();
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

/// A test's name, whether it asks for scratch, the detail its refusal
/// names, and an edit of the inspection before the program starts.
type FieldCase = (&'static str, bool, &'static str, fn(&mut Value));

/// An edit of an inspection.
type Change = fn(&mut Value);

/// One run as the runner's line and the stand-in's trace show it: how many
/// times the program was started, how many properties were claimed, and
/// the line's verdict and detail.
fn outcome(sim: &Sim, line: &Value) -> String {
    let starts = sim.verbs().iter().filter(|v| *v == "start").count();
    let claims = line["isolation"].as_array().map_or(0, Vec::len);
    format!(
        "starts={starts} claims={claims} verdict={} detail={}",
        line["verdict"], line["detail"]
    )
}

#[test]
fn a_change_to_any_field_once_left_uncompared_or_a_mount_covered_never_starts_the_program() {
    // Each of these started the program, claiming every property, before
    // every field was compared: the ten fields then known and not compared,
    // the four masked or read-only paths that cover the request or the
    // scratch, and an extra masked path the runtime's own default list for
    // this host does not hold.
    let cases: [FieldCase; 15] = [
        ("created", false, "created", |v| {
            v["Created"] = json!("2001-01-01T00:00:00Z")
        }),
        ("state", false, "state", |v| {
            v["State"]["Status"] = json!("exited")
        }),
        ("resolver", false, "network-files", |v| {
            v["ResolvConfPath"] = json!("/generated/other/resolv.conf")
        }),
        ("hostname", false, "network-files", |v| {
            v["HostnamePath"] = json!("/generated/other/hostname")
        }),
        ("hosts", false, "network-files", |v| {
            v["HostsPath"] = json!("/generated/other/hosts")
        }),
        ("driver", false, "storage", |v| {
            v["Driver"] = json!("overlay2")
        }),
        ("storage", false, "storage", |v| {
            v["Storage"]["RootFS"]["Snapshot"]["Name"] = json!("other")
        }),
        (
            "graph",
            false,
            "storage",
            |v| {
                v["GraphDriver"] =
                    json!({"Name": "overlay2", "Data": {"MergedDir": "/generated/merged"}})
            },
        ),
        ("descriptor", false, "image", |v| {
            v["ImageManifestDescriptor"]["digest"] = json!(format!("sha256:{}", "1".repeat(64)))
        }),
        ("shm", false, "ipc", |v| {
            v["HostConfig"]["ShmSize"] = json!(1_073_741_824)
        }),
        ("hide-input", false, "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/request"))
        }),
        ("hide-file", false, "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/request/topic-compare-request.json"))
        }),
        ("hide-scratch", true, "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/tmp"))
        }),
        ("readonly-scratch", true, "readonly-paths", |v| {
            v["HostConfig"]["ReadonlyPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/tmp"))
        }),
        ("cpu-mask", false, "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/sys/devices/system/cpu/cpu7/thermal_throttle"))
        }),
    ];
    let mut wrong = Vec::new();
    for (test, scratch, detail, edit) in cases {
        let sim = Sim::new(&format!("field-{test}"), "line", LINE);
        sim.made(|v| {
            if scratch {
                v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw,noexec,nosuid,nodev,size=1048576"});
            }
        });
        // Before the program starts: the state too.
        sim.made_before(|v| {
            if scratch {
                v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw,noexec,nosuid,nodev,size=1048576"});
            }
            edit(v);
        });
        let mut command = sim.command(&sim.request);
        if scratch {
            command.args(["--scratch-bytes", "1048576"]);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let line = sim.line_of(start(&mut command).wait_with_output().unwrap());
        let seen = outcome(&sim, &line);
        println!("case={test} scratch={scratch} {seen}");
        let refused = line["reason"] == "isolation_unavailable"
            && line["detail"] == detail
            && line["isolation"] == json!([])
            && line["removed"] == true
            && !sim.verbs().iter().any(|v| v == "start");
        if !refused {
            wrong.push(format!("{test}: {seen}"));
        }
        sim.only_the_id_after_create();
    }
    assert!(
        wrong.is_empty(),
        "started or refused for another reason: {wrong:?}"
    );
}

#[test]
fn the_runtime_s_own_lists_are_the_baseline_s_exactly() {
    // A host with more CPUs hides more: the same extra entries in the
    // baseline and the container are its default, with and without scratch.
    let more = |v: &mut Value| {
        let masked = v["HostConfig"]["MaskedPaths"].as_array_mut().unwrap();
        for cpu in 0..12 {
            masked.push(json!(format!(
                "/sys/devices/system/cpu/cpu{cpu}/thermal_throttle"
            )));
        }
    };
    for scratch in [false, true] {
        let sim = Sim::new(&format!("cpus-{scratch}"), "line", LINE);
        sim.baseline(more);
        sim.made(|v| {
            more(v);
            if scratch {
                v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw,noexec,nosuid,nodev,size=1048576"});
            }
        });
        let mut command = sim.command(&sim.request);
        if scratch {
            command.args(["--scratch-bytes", "1048576"]);
        }
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let line = sim.line_of(start(&mut command).wait_with_output().unwrap());
        assert_eq!(line["verdict"], "measured", "{line}");
        assert_eq!(line["isolation"].as_array().unwrap().len(), 23);
        // Fewer than the baseline's, or the same in another order: refused.
        for (test, edit) in [
            (
                "fewer",
                (|v: &mut Value| {
                    v["HostConfig"]["MaskedPaths"].as_array_mut().unwrap().pop();
                }) as fn(&mut Value),
            ),
            ("order", |v| {
                v["HostConfig"]["ReadonlyPaths"]
                    .as_array_mut()
                    .unwrap()
                    .reverse();
            }),
        ] {
            let sim = Sim::new(&format!("cpus-{test}-{scratch}"), "line", LINE);
            sim.baseline(more);
            sim.made(|v| {
                more(v);
                edit(v);
            });
            let line = sim.run();
            let detail = if test == "fewer" {
                "masked-paths"
            } else {
                "readonly-paths"
            };
            never_started(&sim, &line, detail);
        }
    }
}

#[test]
fn a_baseline_that_covers_the_request_or_is_not_the_runtime_s_default_makes_nothing_else() {
    let cases: [(&str, &str, Change); 8] = [
        ("masks-scratch", "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/tmp"))
        }),
        ("masks-request", "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/request/x"))
        }),
        ("masks-above", "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/"))
        }),
        ("readonly-request", "readonly-paths", |v| {
            v["HostConfig"]["ReadonlyPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!("/request"))
        }),
        ("too-few", "masked-paths", |v| {
            v["HostConfig"]["MaskedPaths"]
                .as_array_mut()
                .unwrap()
                .remove(0);
        }),
        ("not-text", "readonly-paths", |v| {
            v["HostConfig"]["ReadonlyPaths"]
                .as_array_mut()
                .unwrap()
                .push(json!(1))
        }),
        ("apparmor", "apparmor", |v| {
            v["AppArmorProfile"] = json!("unconfined")
        }),
        ("other-name", "inspect", |v| {
            v["Name"] = json!("/generated-other-baseline")
        }),
    ];
    for (test, detail, edit) in cases {
        let sim = Sim::new(&format!("baseline-{test}"), "line", LINE);
        sim.baseline(edit);
        let line = sim.run();
        assert_eq!(line["reason"], "isolation_unavailable", "{test}: {line}");
        assert_eq!(line["detail"], detail, "{test}: {line}");
        assert_eq!(line["isolation"], json!([]));
        // The baseline was read and removed; the request's container was
        // never made.
        assert_eq!(
            sim.verbs(),
            ["image", "create", "container", "rm", "container"],
            "{test}: {:?}",
            sim.trace()
        );
        sim.only_the_id_after_create();
    }
    // A baseline whose removal is not confirmed: nothing else is made.
    let sim = Sim::new("baseline-kept", "baseline-rm-fails", LINE);
    let line = sim.run();
    assert_eq!(line["reason"], "runtime_failed", "{line}");
    assert_eq!(line["detail"], "remove", "{line}");
    assert_eq!(line["removed"], false);
    assert_eq!(
        sim.verbs(),
        ["image", "create", "container", "rm", "container"]
    );
}
