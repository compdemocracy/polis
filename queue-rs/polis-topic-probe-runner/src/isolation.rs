//! The container the program runs in, and the checks that it is the one asked
//! for before the program starts.
//!
//! The runner creates the container with the runtime's command line
//! (`create`), reads back what the runtime made of every setting
//! (`container inspect`, and `image inspect` for the image's own
//! environment) and starts it only when every setting is there as asked. A
//! runtime that refuses a setting, warns that it dropped one, or accepted it
//! and made something else is `isolation_unavailable`, with the setting's
//! name, and the program never runs.
//!
//! The settings: no network (`--network=none`); a read-only root; the request
//! directory mounted read-only at [`MOUNT_TARGET`] as the only mount; a user
//! that is not root; every capability dropped; no privilege gain; no IPC
//! namespace shared and no `/dev/shm`; a private cgroup namespace; a private
//! PID namespace; limits on CPU, memory (with no swap beyond it) and process
//! count; scratch either none or a size-capped `tmpfs` at
//! [`SCRATCH_TARGET`]; no log kept by the runtime; no image pulled; no
//! environment variable passed, no socket, no device and no secret mounted.
//!
//! Each is proven by the inspection, affirmatively: a field the runtime
//! always reports must be there and say the setting; a field that is
//! missing is no evidence and the setting is `isolation_unavailable`. Only
//! `Tmpfs`, which the runtime leaves out when there is none, may be absent,
//! and only when no scratch was asked for. What is proven is [`PROVEN`],
//! the fixed set the runner's line names.
//!
//! Three of them are held exactly. The environment: the container's must be
//! the image's own, entry for entry and in order, with nothing added or
//! changed (`PATH` included), and the image's inspection must report one.
//! The devices: no device mapped, no device request (a GPU among them) and
//! no device permission rule. The limits: each of CPU, memory, memory with
//! swap and process count must be reported as a whole number, above zero,
//! equal to what the runner asked for; a limit the runner cannot express as
//! the runtime's number is never compared with a missing one.
//!
//! Not promised: a user namespace of its own. The runtime's command line
//! offers none per container (only a daemon set to remap users gives one),
//! so the container shares the host's user namespace, and its user (65534 by
//! default) is that user on the host too, without capabilities.

use serde_json::Value;
use std::path::PathBuf;

/// Where the request directory is mounted, read-only, and the program's
/// working directory and only argument.
pub const MOUNT_TARGET: &str = "/request";
/// Where the size-capped scratch is, when there is any.
pub const SCRATCH_TARGET: &str = "/tmp";

/// The limits on the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// CPU, in thousandths of one processor.
    pub cpus_milli: u64,
    /// Memory, and memory with swap: the same, so no swap.
    pub memory_bytes: u64,
    /// Processes and threads at once.
    pub pids: u64,
    /// The scratch `tmpfs`'s size; 0 for no scratch at all.
    pub scratch_bytes: u64,
    /// From the start of the program to the container's removal.
    pub time_limit_ms: u64,
    /// Standard error is counted and dropped; past this many bytes the
    /// container is removed.
    pub stderr_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            cpus_milli: 1000,
            memory_bytes: 1536 << 20,
            pids: 16,
            scratch_bytes: 0,
            time_limit_ms: 135_000,
            stderr_bytes: 64 << 10,
        }
    }
}

/// One run: the runtime, the image, the program in it, the directory, the
/// container's name, the user and the limits.
#[derive(Debug, Clone)]
pub struct Plan {
    pub runtime: PathBuf,
    pub image: String,
    pub program: String,
    pub dir: PathBuf,
    pub name: String,
    pub user: String,
    pub limits: Limits,
}

/// The settings by the names `isolation_unavailable` gives them, each with
/// the flag of the runtime's command line that asks for it (searched for in
/// a refusal).
pub const FLAGS: [(&str, &str); 17] = [
    ("pull", "--pull"),
    ("name", "--name"),
    ("network", "--network"),
    ("read-only", "--read-only"),
    ("user", "--user"),
    ("cap-drop", "--cap-drop"),
    ("no-new-privileges", "--security-opt"),
    ("ipc", "--ipc"),
    ("cgroupns", "--cgroupns"),
    ("cpus", "--cpus"),
    // Before `memory`, whose flag is a prefix of it.
    ("memory-swap", "--memory-swap"),
    ("memory", "--memory"),
    ("pids-limit", "--pids-limit"),
    ("tmpfs", "--tmpfs"),
    ("mount", "--mount"),
    ("log-driver", "--log-driver"),
    ("entrypoint", "--entrypoint"),
];

impl Plan {
    /// The scratch's `tmpfs` options, or none.
    pub fn tmpfs_options(&self) -> Option<String> {
        (self.limits.scratch_bytes > 0)
            .then(|| format!("rw,noexec,nosuid,nodev,size={}", self.limits.scratch_bytes))
    }

    fn cpus_text(&self) -> String {
        format!(
            "{}.{:03}",
            self.limits.cpus_milli / 1000,
            self.limits.cpus_milli % 1000
        )
    }

    fn mount_text(&self) -> String {
        format!(
            "type=bind,source={},target={MOUNT_TARGET},readonly",
            self.dir.display()
        )
    }

    /// The runtime's `create` command, after the runtime's path.
    pub fn create_args(&self) -> Vec<String> {
        let mut args = vec![
            "create".to_owned(),
            "--pull=never".to_owned(),
            format!("--name={}", self.name),
            "--network=none".to_owned(),
            "--read-only".to_owned(),
            format!("--user={}", self.user),
            "--cap-drop=ALL".to_owned(),
            "--security-opt=no-new-privileges".to_owned(),
            "--ipc=none".to_owned(),
            "--cgroupns=private".to_owned(),
            format!("--cpus={}", self.cpus_text()),
            format!("--memory={}", self.limits.memory_bytes),
            format!("--memory-swap={}", self.limits.memory_bytes),
            format!("--pids-limit={}", self.limits.pids),
        ];
        if let Some(options) = self.tmpfs_options() {
            args.push(format!("--tmpfs={SCRATCH_TARGET}:{options}"));
        }
        args.extend([
            format!("--mount={}", self.mount_text()),
            format!("--workdir={MOUNT_TARGET}"),
            "--log-driver=none".to_owned(),
            format!("--entrypoint={}", self.program),
            self.image.clone(),
            MOUNT_TARGET.to_owned(),
        ]);
        args
    }
}

/// The setting a refused `create` names, from the runtime's own message
/// (which is never copied anywhere).
pub fn refused_setting(message: &str) -> Option<&'static str> {
    FLAGS
        .iter()
        .find(|(_, flag)| message.contains(flag))
        .map(|(name, _)| *name)
}

/// Whether a refused `create` is about the image (not on this host: nothing
/// is pulled).
pub fn image_missing(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("no such image")
        || m.contains("unable to find image")
        || m.contains("pull access denied")
}

/// The setting a runtime's warning says it dropped (a kernel without swap
/// accounting, or without the process controller), or `runtime_warning`
/// for a warning this does not know: any warning is a setting not honoured.
pub fn warned_setting(message: &str) -> Option<&'static str> {
    let warning = message
        .lines()
        .find(|line| line.to_ascii_lowercase().contains("warning"))?
        .to_ascii_lowercase();
    Some(if warning.contains("pids") {
        "pids-limit"
    } else if warning.contains("swap") {
        "memory-swap"
    } else if warning.contains("memory") || warning.contains("oom") {
        "memory"
    } else if warning.contains("cpu") {
        "cpus"
    } else if warning.contains("seccomp") || warning.contains("apparmor") {
        "no-new-privileges"
    } else {
        "runtime_warning"
    })
}

fn text<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, key| v.get(*key))?.as_str()
}

fn number(v: &Value, path: &[&str]) -> Option<i64> {
    path.iter().try_fold(v, |v, key| v.get(*key))?.as_i64()
}

fn flag(v: &Value, path: &[&str]) -> Option<bool> {
    path.iter().try_fold(v, |v, key| v.get(*key))?.as_bool()
}

fn strings<'a>(v: &'a Value, path: &[&str]) -> Vec<&'a str> {
    path.iter()
        .try_fold(v, |v, key| v.get(*key))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// There, and null, an empty list or an empty object: the runtime reports
/// the field and it holds nothing. Absent is no evidence.
fn empty(v: &Value, path: &[&str]) -> bool {
    match path.iter().try_fold(v, |v, key| v.get(*key)) {
        Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        None | Some(_) => false,
    }
}

/// Absent, or as [`empty`]: only for a field the runtime leaves out when
/// it holds nothing.
fn absent_or_empty(v: &Value, path: &[&str]) -> bool {
    path.iter().try_fold(v, |v, key| v.get(*key)).is_none() || empty(v, path)
}

/// The isolation properties the inspection proves before the program
/// starts, by the names `isolation_unavailable` gives them: the fixed set
/// on the runner's line. A private user namespace is not one of them.
pub const PROVEN: [&str; 21] = [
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
];

/// Whether a refused `create` is a name already taken: a container this run
/// did not make, which it never touches.
pub fn name_in_use(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("is already in use")
}

/// The container id a successful `create` printed: 64 lowercase hex
/// digits on one line, or none.
pub fn created_id(stdout: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(stdout).ok()?;
    let id = text.strip_suffix('\n').unwrap_or(text);
    (id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| id.to_owned())
}

/// Whether the runtime's inspection is of the container this run created:
/// its id and its name.
pub fn is_the_created(container: &Value, id: &str, name: &str) -> bool {
    container.get("Id").and_then(Value::as_str) == Some(id)
        && container
            .get("Name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.strip_prefix('/').unwrap_or(n) == name)
}

/// Whether the runtime's refusal of an inspection says the container does
/// not exist (any other failure proves nothing).
pub fn no_such_container(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    m.contains("no such container") || m.contains("no such object")
}

/// The first setting the created container does not have as asked, or none.
/// `container` is the runtime's inspection of it (one object);
/// `image_env` the image's own environment, which is all the container may
/// hold.
pub fn unhonoured(plan: &Plan, container: &Value, image_env: &[String]) -> Option<&'static str> {
    let host = |key: &'static str| ["HostConfig", key];
    // What the runner asked for, as the runtime reports it; none when it
    // cannot be (above the runtime's range, or zero), and then no limit
    // holds.
    let asked = |n: Option<u64>| n.and_then(|n| i64::try_from(n).ok()).filter(|n| *n > 0);
    let memory = asked(Some(plan.limits.memory_bytes));
    let nano_cpus = asked(plan.limits.cpus_milli.checked_mul(1_000_000));
    let pids = asked(Some(plan.limits.pids));
    // Both there, and the same.
    let limit = |key: &'static str, asked: Option<i64>| matches!((number(container, &host(key)), asked), (Some(seen), Some(asked)) if seen == asked);
    let mounts = container.get("Mounts").and_then(Value::as_array);
    let env = container
        .get("Config")
        .and_then(|c| c.get("Env"))
        .and_then(Value::as_array);
    let checks: [(&'static str, bool); 21] = [
        (
            "network",
            text(container, &host("NetworkMode")) == Some("none"),
        ),
        (
            "read-only",
            flag(container, &host("ReadonlyRootfs")) == Some(true),
        ),
        (
            "user",
            text(container, &["Config", "User"]) == Some(plan.user.as_str()),
        ),
        (
            "cap-drop",
            strings(container, &host("CapDrop"))
                .iter()
                .any(|c| c.eq_ignore_ascii_case("all"))
                && empty(container, &host("CapAdd")),
        ),
        (
            "privileged",
            flag(container, &host("Privileged")) == Some(false),
        ),
        (
            "no-new-privileges",
            strings(container, &host("SecurityOpt"))
                .iter()
                .any(|o| *o == "no-new-privileges" || *o == "no-new-privileges:true"),
        ),
        ("ipc", text(container, &host("IpcMode")) == Some("none")),
        (
            "cgroupns",
            text(container, &host("CgroupnsMode")) == Some("private"),
        ),
        // Reported as "" (the runtime's own PID namespace for the
        // container) or "private"; "host" or "container:<id>" shares one.
        (
            "pid-namespace",
            matches!(text(container, &host("PidMode")), Some("" | "private")),
        ),
        ("cpus", limit("NanoCpus", nano_cpus)),
        ("memory", limit("Memory", memory)),
        ("memory-swap", limit("MemorySwap", memory)),
        ("pids-limit", limit("PidsLimit", pids)),
        ("tmpfs", tmpfs_holds(plan, container)),
        (
            "mount",
            mounts.is_some_and(|m| {
                m.len() == 1
                    && text(&m[0], &["Type"]) == Some("bind")
                    && text(&m[0], &["Destination"]) == Some(MOUNT_TARGET)
                    && plan
                        .dir
                        .to_str()
                        .is_some_and(|dir| text(&m[0], &["Source"]) == Some(dir))
                    && flag(&m[0], &["RW"]) == Some(false)
            }) && empty(container, &host("Binds"))
                && empty(container, &host("VolumesFrom")),
        ),
        (
            "devices",
            empty(container, &host("Devices"))
                && empty(container, &host("DeviceRequests"))
                && empty(container, &host("DeviceCgroupRules")),
        ),
        (
            "log-driver",
            text(container, &["HostConfig", "LogConfig", "Type"]) == Some("none"),
        ),
        (
            "entrypoint",
            strings(container, &["Config", "Entrypoint"]) == [plan.program.as_str()]
                && strings(container, &["Config", "Cmd"]) == [MOUNT_TARGET]
                && text(container, &["Config", "WorkingDir"]) == Some(MOUNT_TARGET),
        ),
        (
            "stdin",
            flag(container, &["Config", "OpenStdin"]) == Some(false)
                && flag(container, &["Config", "Tty"]) == Some(false),
        ),
        (
            "environment",
            env.is_some_and(|e| {
                e.len() == image_env.len()
                    && e.iter()
                        .zip(image_env)
                        .all(|(e, i)| e.as_str() == Some(i.as_str()))
            }),
        ),
        (
            "ports",
            empty(container, &host("PortBindings"))
                && flag(container, &host("PublishAllPorts")) == Some(false),
        ),
    ];
    checks.iter().find(|(_, ok)| !ok).map(|(name, _)| *name)
}

fn tmpfs_holds(plan: &Plan, container: &Value) -> bool {
    match plan.tmpfs_options() {
        None => absent_or_empty(container, &["HostConfig", "Tmpfs"]),
        Some(options) => container
            .get("HostConfig")
            .and_then(|h| h.get("Tmpfs"))
            .and_then(Value::as_object)
            .is_some_and(|t| {
                t.len() == 1
                    && t.get(SCRATCH_TARGET).and_then(Value::as_str) == Some(options.as_str())
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plan() -> Plan {
        Plan {
            runtime: PathBuf::from("/usr/bin/docker"),
            image: "local/compare:test".to_owned(),
            program: "/opt/compare/polis-topic-compare".to_owned(),
            dir: PathBuf::from("/work/request"),
            name: "probe-test-1".to_owned(),
            user: "65534:65534".to_owned(),
            limits: Limits {
                scratch_bytes: 1 << 20,
                ..Limits::default()
            },
        }
    }

    /// What a runtime that honours every setting reports for `plan()`.
    fn honoured() -> Value {
        json!({
            "Config": {
                "User": "65534:65534",
                "Env": ["PATH=/usr/local/bin:/usr/bin:/bin", "LANG=C.UTF-8"],
                "Entrypoint": ["/opt/compare/polis-topic-compare"],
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
                "Tmpfs": {"/tmp": "rw,noexec,nosuid,nodev,size=1048576"},
                "Binds": null,
                "VolumesFrom": null,
                "Devices": [],
                "DeviceRequests": null,
                "DeviceCgroupRules": null,
                "LogConfig": {"Type": "none", "Config": {}},
                "PortBindings": {},
                "PublishAllPorts": false
            },
            "Mounts": [{"Type": "bind", "Source": "/work/request", "Destination": "/request", "Mode": "", "RW": false}]
        })
    }

    fn image_env() -> Vec<String> {
        vec![
            "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
            "LANG=C.UTF-8".to_owned(),
        ]
    }

    #[test]
    fn the_create_command_asks_for_every_setting() {
        let args = plan().create_args();
        for wanted in [
            "create",
            "--pull=never",
            "--name=probe-test-1",
            "--network=none",
            "--read-only",
            "--user=65534:65534",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--ipc=none",
            "--cgroupns=private",
            "--cpus=1.000",
            "--memory=1610612736",
            "--memory-swap=1610612736",
            "--pids-limit=16",
            "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=1048576",
            "--mount=type=bind,source=/work/request,target=/request,readonly",
            "--workdir=/request",
            "--log-driver=none",
            "--entrypoint=/opt/compare/polis-topic-compare",
        ] {
            assert!(args.iter().any(|a| a == wanted), "{wanted}");
        }
        // The image and the program's one argument come last.
        assert_eq!(args[args.len() - 2..], ["local/compare:test", "/request"]);
        // No environment, no other mount, no port, no device, no privilege.
        for absent in [
            "-e",
            "--env",
            "--env-file",
            "-v",
            "--volume",
            "-p",
            "--publish",
            "--device",
            "--privileged",
            "--cap-add",
        ] {
            assert!(
                !args
                    .iter()
                    .any(|a| a == absent || a.starts_with(&format!("{absent}="))),
                "{absent}"
            );
        }
        let none = Plan {
            limits: Limits::default(),
            ..plan()
        };
        assert!(!none.create_args().iter().any(|a| a.starts_with("--tmpfs")));
    }

    #[test]
    fn a_container_with_every_setting_is_honoured() {
        assert_eq!(unhonoured(&plan(), &honoured(), &image_env()), None);
    }

    /// A setting's name and an edit of the inspection that undoes it.
    type Undone = (&'static str, fn(&mut Value));

    #[test]
    fn each_setting_the_runtime_did_not_make_is_named() {
        let cases: [Undone; 16] = [
            ("network", |v| {
                v["HostConfig"]["NetworkMode"] = json!("bridge")
            }),
            ("read-only", |v| {
                v["HostConfig"]["ReadonlyRootfs"] = json!(false)
            }),
            ("user", |v| v["Config"]["User"] = json!("")),
            ("cap-drop", |v| {
                v["HostConfig"]["CapAdd"] = json!(["NET_RAW"])
            }),
            ("privileged", |v| {
                v["HostConfig"]["Privileged"] = json!(true)
            }),
            ("no-new-privileges", |v| {
                v["HostConfig"]["SecurityOpt"] = json!(null)
            }),
            ("ipc", |v| v["HostConfig"]["IpcMode"] = json!("private")),
            ("cpus", |v| v["HostConfig"]["NanoCpus"] = json!(0)),
            ("memory", |v| v["HostConfig"]["Memory"] = json!(0)),
            ("memory-swap", |v| v["HostConfig"]["MemorySwap"] = json!(-1)),
            ("pids-limit", |v| v["HostConfig"]["PidsLimit"] = json!(null)),
            ("tmpfs", |v| {
                v["HostConfig"]["Tmpfs"] = json!({"/tmp": "rw"})
            }),
            ("mount", |v| v["Mounts"][0]["RW"] = json!(true)),
            ("mount", |v| {
                v["Mounts"] = json!([
                    {"Type": "bind", "Source": "/work/request", "Destination": "/request", "RW": false},
                    {"Type": "volume", "Source": "", "Destination": "/data", "RW": true}
                ])
            }),
            ("log-driver", |v| {
                v["HostConfig"]["LogConfig"]["Type"] = json!("json-file")
            }),
            ("environment", |v| {
                v["Config"]["Env"] = json!(["LANG=C.UTF-8", "LEAKED=x"])
            }),
        ];
        for (name, edit) in cases {
            let mut v = honoured();
            edit(&mut v);
            assert_eq!(unhonoured(&plan(), &v, &image_env()), Some(name), "{name}");
        }
    }

    #[test]
    fn a_setting_whose_evidence_is_missing_is_named_and_never_assumed() {
        // Each field the runtime always reports, taken out of the
        // inspection: the setting it proves is not proven.
        let cases: [(&str, &[&str]); 22] = [
            ("network", &["HostConfig", "NetworkMode"]),
            ("read-only", &["HostConfig", "ReadonlyRootfs"]),
            ("user", &["Config", "User"]),
            ("cap-drop", &["HostConfig", "CapAdd"]),
            ("privileged", &["HostConfig", "Privileged"]),
            ("no-new-privileges", &["HostConfig", "SecurityOpt"]),
            ("ipc", &["HostConfig", "IpcMode"]),
            ("cgroupns", &["HostConfig", "CgroupnsMode"]),
            ("pid-namespace", &["HostConfig", "PidMode"]),
            ("cpus", &["HostConfig", "NanoCpus"]),
            ("memory", &["HostConfig", "Memory"]),
            ("memory-swap", &["HostConfig", "MemorySwap"]),
            ("pids-limit", &["HostConfig", "PidsLimit"]),
            ("mount", &["HostConfig", "Binds"]),
            ("mount", &["HostConfig", "VolumesFrom"]),
            ("devices", &["HostConfig", "Devices"]),
            ("devices", &["HostConfig", "DeviceRequests"]),
            ("devices", &["HostConfig", "DeviceCgroupRules"]),
            ("log-driver", &["HostConfig", "LogConfig"]),
            ("stdin", &["Config", "OpenStdin"]),
            ("environment", &["Config", "Env"]),
            ("ports", &["HostConfig", "PublishAllPorts"]),
        ];
        for (name, path) in cases {
            let mut v = honoured();
            let (last, parents) = match path.split_last() {
                Some(split) => split,
                None => panic!("empty path"),
            };
            let mut at = &mut v;
            for key in parents {
                at = &mut at[*key];
            }
            if let Some(object) = at.as_object_mut() {
                object.remove(*last);
            }
            assert_eq!(
                unhonoured(&plan(), &v, &image_env()),
                Some(name),
                "{path:?}"
            );
        }
        // A PID namespace shared with the host is named too.
        let mut v = honoured();
        v["HostConfig"]["PidMode"] = json!("host");
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("pid-namespace"));
        // The user namespace is not promised: whatever the inspection says
        // of it, nothing is refused for it, and it is not in the fixed set.
        let mut v = honoured();
        v["HostConfig"]["UsernsMode"] = json!("host");
        assert_eq!(unhonoured(&plan(), &v, &image_env()), None);
        assert!(!PROVEN.iter().any(|p| p.contains("user") && *p != "user"));
        // Tmpfs may be absent when no scratch was asked for, and only then.
        let none = Plan {
            limits: Limits::default(),
            ..plan()
        };
        let mut v = honoured();
        if let Some(h) = v["HostConfig"].as_object_mut() {
            h.remove("Tmpfs");
        }
        assert_eq!(unhonoured(&none, &v, &image_env()), None);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("tmpfs"));
    }

    #[test]
    fn the_environment_must_be_the_image_s_own_exactly() {
        let refused = |edit: fn(&mut Value)| {
            let mut v = honoured();
            edit(&mut v);
            unhonoured(&plan(), &v, &image_env())
        };
        // PATH changed, an entry changed, one added, one taken away, the
        // order changed, an entry that is not text: each is named.
        for edit in [
            (|v: &mut Value| v["Config"]["Env"][0] = json!("PATH=/unexpected:/usr/bin:/bin"))
                as fn(&mut Value),
            |v| v["Config"]["Env"][1] = json!("LANG=unexpected"),
            |v| {
                v["Config"]["Env"] = json!([
                    "PATH=/usr/local/bin:/usr/bin:/bin",
                    "LANG=C.UTF-8",
                    "LANG=C.UTF-8"
                ])
            },
            |v| v["Config"]["Env"] = json!(["LANG=C.UTF-8"]),
            |v| v["Config"]["Env"] = json!(["LANG=C.UTF-8", "PATH=/usr/local/bin:/usr/bin:/bin"]),
            |v| v["Config"]["Env"][1] = json!(7),
        ] {
            assert_eq!(refused(edit), Some("environment"));
        }
        // An image with no environment of its own leaves the container none.
        let mut v = honoured();
        v["Config"]["Env"] = json!([]);
        assert_eq!(unhonoured(&plan(), &v, &[]), None);
        assert_eq!(unhonoured(&plan(), &honoured(), &[]), Some("environment"));
    }

    #[test]
    fn a_device_request_or_a_device_rule_is_named() {
        let mut v = honoured();
        v["HostConfig"]["DeviceRequests"] =
            json!([{"Driver": "nvidia", "Count": 1, "Capabilities": [["gpu"]]}]);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("devices"));
        let mut v = honoured();
        v["HostConfig"]["DeviceCgroupRules"] = json!(["c 1:3 r"]);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("devices"));
        let mut v = honoured();
        v["HostConfig"]["Devices"] = json!([{"PathOnHost": "/dev/null"}]);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("devices"));
        // Reported as an empty list: none.
        let mut v = honoured();
        v["HostConfig"]["DeviceRequests"] = json!([]);
        v["HostConfig"]["DeviceCgroupRules"] = json!([]);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), None);
    }

    #[test]
    fn a_limit_is_held_only_when_both_are_there_and_equal() {
        let oversized = 1u64 << 63;
        for (name, key, limits) in [
            (
                "pids-limit",
                "PidsLimit",
                Limits {
                    pids: oversized,
                    ..plan().limits
                },
            ),
            (
                "memory",
                "Memory",
                Limits {
                    memory_bytes: oversized,
                    ..plan().limits
                },
            ),
            (
                "cpus",
                "NanoCpus",
                Limits {
                    cpus_milli: 10_000_000_000_000,
                    ..plan().limits
                },
            ),
        ] {
            let too_big = Plan { limits, ..plan() };
            // The field missing and the runner's own figure not expressible:
            // never taken as the same.
            let mut v = honoured();
            if let Some(h) = v["HostConfig"].as_object_mut() {
                h.remove(key);
                if key == "Memory" {
                    h.remove("MemorySwap");
                }
            }
            assert_eq!(unhonoured(&too_big, &v, &image_env()), Some(name), "{key}");
            // Nor with the field there.
            assert_eq!(
                unhonoured(&too_big, &honoured(), &image_env()),
                Some(name),
                "{key}"
            );
            // A figure that is not a whole number, or not the one asked for.
            for seen in [json!(null), json!("16"), json!(1.5), json!(-1), json!(17)] {
                let mut v = honoured();
                v["HostConfig"][key] = seen.clone();
                if key == "Memory" {
                    v["HostConfig"]["MemorySwap"] = seen.clone();
                }
                assert_eq!(
                    unhonoured(&plan(), &v, &image_env()),
                    Some(name),
                    "{key} {seen}"
                );
            }
        }
        // Memory with swap must be the memory asked for, there and numeric.
        let mut v = honoured();
        v["HostConfig"]["MemorySwap"] = json!(1_610_612_737i64);
        assert_eq!(unhonoured(&plan(), &v, &image_env()), Some("memory-swap"));
    }

    #[test]
    fn only_the_created_container_s_own_id_is_acted_on() {
        let id = "a".repeat(64);
        assert_eq!(created_id(format!("{id}\n").as_bytes()), Some(id.clone()));
        assert_eq!(created_id(b"probe-test-1\n"), None);
        assert_eq!(created_id(format!("WARNING: x\n{id}\n").as_bytes()), None);
        assert_eq!(created_id(b""), None);
        let made = json!({"Id": id, "Name": "/probe-test-1"});
        assert!(is_the_created(&made, &id, "probe-test-1"));
        assert!(!is_the_created(&made, &"b".repeat(64), "probe-test-1"));
        assert!(!is_the_created(&json!({"Id": id}), &id, "probe-test-1"));
        assert!(name_in_use(
            "Error response from daemon: Conflict. The container name \"/probe-test-1\" is already in use by container \"abc\"."
        ));
        assert!(!name_in_use("unknown flag: --pids-limit"));
        assert!(no_such_container("Error: No such container: abc"));
        assert!(!no_such_container("Cannot connect to the Docker daemon"));
    }

    #[test]
    fn a_refusal_or_a_warning_names_its_setting() {
        assert_eq!(
            refused_setting("unknown flag: --pids-limit"),
            Some("pids-limit")
        );
        assert_eq!(
            refused_setting("invalid argument \"x\" for \"--memory-swap\" flag"),
            Some("memory-swap")
        );
        assert_eq!(
            refused_setting("invalid value for --memory"),
            Some("memory")
        );
        assert_eq!(refused_setting("Cannot connect to the daemon"), None);
        assert!(image_missing(
            "Error response from daemon: No such image: local/x:y"
        ));
        assert_eq!(
            warned_setting(
                "WARNING: Your kernel does not support pids limit capabilities or the cgroup is not mounted. PIDs limit discarded."
            ),
            Some("pids-limit")
        );
        assert_eq!(
            warned_setting(
                "WARNING: Your kernel does not support swap limit capabilities or the cgroup is not mounted. Memory limited without swap."
            ),
            Some("memory-swap")
        );
        assert_eq!(
            warned_setting("WARNING: something new"),
            Some("runtime_warning")
        );
        assert_eq!(warned_setting("0123abcd\n"), None);
    }
}
