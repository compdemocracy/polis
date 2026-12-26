//! The container the program runs in, and the proof that it is the one asked
//! for before the program starts.
//!
//! The runner creates the container with the runtime's command line
//! (`create`) from a fixed argument vector ([`Plan::create_args`]): every option in
//! it is the runner's own, and only values the runner has checked go into it
//! (the image, the program's path, the request directory, the container's
//! name and the limits, each by [`Plan::check`]). It then reads back what the
//! runtime made (`container inspect`, and `image inspect` for the image's own
//! configuration), parsed strictly (a key twice in any object, at any depth,
//! refuses it), and compares it with the configuration it expects, built from
//! the same values ([`unhonoured`]): the container's configuration, its host
//! configuration, its mounts and its network settings, field by field. Every
//! field is compared, each in one of two ways ([`Want::kind`]): exactly with
//! a value written in [`expected`], or with a value derived from what the
//! runner itself knows (its id, its name, the request directory, the image
//! and its inspection, the limits, its own clock at `create`, and the
//! runtime's own defaults, read once per run from a [`Baseline`] container
//! made from the same image with the same settings and no request). A field
//! the runner does not know is refused with its name (`unknown:<path>`), so a
//! runtime that adds a setting, or reports one twice or in another form,
//! never runs the program.
//!
//! The settings: no network (`--network=none`); a read-only root; the request
//! directory mounted read-only at [`MOUNT_TARGET`] as the only mount; the user
//! [`USER`], not root; every capability dropped; no privilege gain; no IPC
//! namespace shared and no `/dev/shm`; a private cgroup namespace; a private
//! PID namespace; limits on CPU, memory (with no swap beyond it) and process
//! count; scratch either none or a size-capped `tmpfs` at [`SCRATCH_TARGET`];
//! no log kept by the runtime; no image pulled; no environment variable
//! passed (the container's is the image's own, exactly), no socket, no
//! device and no secret mounted. What is proven is [`PROVEN`], the fixed set
//! the runner's line names.
//!
//! Not promised: a user namespace of its own. The runtime's command line
//! offers none per container (only a daemon set to remap users gives one),
//! so the container shares the host's user namespace, and its user is that
//! user on the host too, without capabilities.

use serde_json::{Value, json};
use std::borrow::Cow;
use std::path::PathBuf;

/// Where the request directory is mounted, read-only, and the program's
/// working directory and only argument.
pub const MOUNT_TARGET: &str = "/request";
/// Where the size-capped scratch is, when there is any.
pub const SCRATCH_TARGET: &str = "/tmp";
/// The container's user: not root, and not taken from any argument.
pub const USER: &str = "65534:65534";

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

/// Each limit's name (as `detail` and the misuse message give it), its
/// least and its most. The most keeps every figure the runner writes inside
/// the runtime's signed 64-bit range, in the runtime's own units.
pub const LIMIT_RANGES: [(&str, u64, u64); 6] = [
    // 0.01 to 1,024 processors, in thousandths.
    ("cpus", 10, 1_024_000),
    // The runtime's least, 6 MiB, to 1 TiB.
    ("memory", 6 << 20, 1 << 40),
    // The kernel's largest PID count.
    ("pids-limit", 1, 1 << 22),
    // None, or up to 1 TiB.
    ("tmpfs", 0, 1 << 40),
    // A tenth of a second to a day.
    ("time-limit", 100, 86_400_000),
    // Up to 1 GiB.
    ("stderr-bytes", 0, 1 << 30),
];

impl Limits {
    fn figures(&self) -> [u64; 6] {
        [
            self.cpus_milli,
            self.memory_bytes,
            self.pids,
            self.scratch_bytes,
            self.time_limit_ms,
            self.stderr_bytes,
        ]
    }

    /// The first limit outside its range, by name; none when all are in.
    pub fn check(&self) -> Result<(), &'static str> {
        for ((name, least, most), n) in LIMIT_RANGES.iter().zip(self.figures()) {
            if n < *least || n > *most {
                return Err(name);
            }
        }
        Ok(())
    }

    /// CPU in the runtime's own unit: billionths of a processor.
    pub fn nano_cpus(&self) -> i64 {
        // In range by [`Limits::check`]: at most 1,024 * 10^9.
        i64::try_from(self.cpus_milli.saturating_mul(1_000_000)).unwrap_or(i64::MAX)
    }
}

/// One run: the runtime, the image, the program in it, the directory, the
/// container's name and the limits.
#[derive(Debug, Clone)]
pub struct Plan {
    pub runtime: PathBuf,
    pub image: String,
    pub program: String,
    pub dir: PathBuf,
    pub name: String,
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

/// Bytes allowed in an image reference: letters, digits and `. _ - / : @`.
fn image_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b':' | b'@')
}

/// Bytes allowed in a path the runner puts in its vector: letters, digits
/// and `. _ - / +` (no comma, quote, equals sign, space, colon or control).
fn path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b'+')
}

/// An absolute path of [`path_byte`]s with no empty, `.` or `..` part.
fn plain_absolute(text: &str) -> bool {
    text.len() <= 4096
        && text.starts_with('/')
        && text.len() > 1
        && text.bytes().all(path_byte)
        && text[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// An image reference the vector can hold as its one positional value
/// before the program's argument: 1 to 255 bytes of [`image_byte`], starting
/// with a letter or digit (so never an option).
pub fn image_fits(text: &str) -> bool {
    (1..=255).contains(&text.len())
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text.bytes().all(image_byte)
}

/// The program's path inside the image: absolute and plain.
pub fn program_fits(text: &str) -> bool {
    plain_absolute(text)
}

/// The request directory as the mount names it: absolute and plain, so it
/// can hold none of the mount's separators.
pub fn source_fits(text: &str) -> bool {
    plain_absolute(text)
}

/// A container name the runtime cannot read as an id (it holds a `-`) and
/// that starts with a letter or digit: letters, digits, `-`, `_` and `.`,
/// at most 63.
pub fn name_fits(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 63
        && text.contains('-')
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A whole number written in decimal digits only (no sign, no space, no
/// other base), at most 20 of them, within `least..=most`.
pub fn whole(text: &str, least: u64, most: u64) -> Option<u64> {
    if text.is_empty() || text.len() > 20 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>()
        .ok()
        .filter(|n| (least..=most).contains(n))
}

/// Processors as a decimal with at most three places (`1`, `0.5`, `2.125`), in
/// thousandths, within [`LIMIT_RANGES`]; every step checked, so a figure that
/// would overflow is refused, never wrapped.
pub fn cpus_milli(text: &str) -> Option<u64> {
    let (units, fraction) = match text.split_once('.') {
        Some((u, f)) if !f.is_empty() && f.len() <= 3 => (u, f),
        Some(_) => return None,
        None => (text, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if units.is_empty() || units.len() > 20 || !digits(units) || !digits(fraction) {
        return None;
    }
    let padded = format!("{fraction:0<3}");
    let (_, least, most) = LIMIT_RANGES[0];
    units
        .parse::<u64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(padded.parse::<u64>().ok()?)
        .filter(|m| (least..=most).contains(m))
}

impl Plan {
    /// Every value the vector holds, checked: the first that does not fit,
    /// by name. Nothing is created from a plan that does not pass.
    pub fn check(&self) -> Result<(), &'static str> {
        if !image_fits(&self.image) {
            return Err("image");
        }
        if !program_fits(&self.program) {
            return Err("entrypoint");
        }
        if !self.dir.to_str().is_some_and(source_fits) {
            return Err("mount");
        }
        if !name_fits(&self.name) {
            return Err("name");
        }
        self.limits.check()
    }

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

    fn source(&self) -> &str {
        self.dir.to_str().unwrap_or("")
    }

    /// The runtime's `create` command, after the runtime's path: a fixed
    /// vector. Each option is written here and nowhere else; the values in
    /// it are the runner's own figures and the values [`Plan::check`] passed. The
    /// image is the one positional value before the program's argument.
    pub fn create_args(&self) -> Vec<String> {
        self.vector(&self.name, true)
    }

    /// The baseline's `create` command ([`Baseline`]): the same vector, named
    /// [`baseline_name`], with no request (no mount of the request directory
    /// and no scratch). It is never started.
    pub fn baseline_args(&self) -> Vec<String> {
        self.vector(&baseline_name(&self.name), false)
    }

    fn vector(&self, name: &str, request: bool) -> Vec<String> {
        let mut args = vec![
            "create".to_owned(),
            "--pull=never".to_owned(),
            format!("--name={name}"),
            "--network=none".to_owned(),
            "--read-only".to_owned(),
            format!("--user={USER}"),
            "--cap-drop=ALL".to_owned(),
            "--security-opt=no-new-privileges".to_owned(),
            "--ipc=none".to_owned(),
            "--cgroupns=private".to_owned(),
            format!("--cpus={}", self.cpus_text()),
            format!("--memory={}", self.limits.memory_bytes),
            format!("--memory-swap={}", self.limits.memory_bytes),
            format!("--pids-limit={}", self.limits.pids),
        ];
        if request {
            if let Some(options) = self.tmpfs_options() {
                args.push(format!("--tmpfs={SCRATCH_TARGET}:{options}"));
            }
            args.push(format!(
                "--mount=type=bind,source={},target={MOUNT_TARGET},readonly",
                self.source()
            ));
        }
        args.extend([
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

/// The isolation properties the inspection proves before the program
/// starts, by the names `isolation_unavailable` gives them: the fixed set
/// on the runner's line. A private user namespace is not one of them.
/// `image`: the container is made from the image whose configuration was
/// read. `configuration`: every field of the inspection is one the runner
/// knows, compared exactly or with a value derived from what the runner
/// knows (the baseline's defaults among them).
pub const PROVEN: [&str; 23] = [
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

/// The source of a value the runner derives from what it knows itself, and
/// the rule that derives it (for the comparison's own description, and its
/// test).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    /// The id the runner's own `create` printed.
    Id,
    /// The first 12 digits of that id: the runtime names the container's
    /// host after it.
    Hostname,
    /// The container's name, as the runner gave it, after a `/`.
    Name,
    /// The request directory's canonical path, the mount's source.
    RequestDir,
    /// The program's path, as the runner gave it.
    Program,
    /// The image as the runner names it.
    Image,
    /// The id of the image the runner inspected before its `create`.
    ImageId,
    /// The environment of the image the runner inspected, entry for entry.
    ImageEnv,
    /// A limit the runner checked and wrote into its vector, in the
    /// runtime's own unit.
    Limit,
}

impl Known {
    /// The rule, in words.
    pub fn rule(self) -> &'static str {
        match self {
            Known::Id => "the id the runner's create printed",
            Known::Hostname => "the first 12 digits of the id the runner's create printed",
            Known::Name => "a slash and the name the runner gave the container",
            Known::RequestDir => "the request directory's canonical path, read-only at /request",
            Known::Program => "the program's path the runner was given",
            Known::Image => "the image as the runner names it",
            Known::ImageId => "the id of the image the runner inspected before its create",
            Known::ImageEnv => "the inspected image's own environment, entry for entry",
            Known::Limit => "the limit the runner checked and asked for, in the runtime's unit",
        }
    }
}

/// What one field of the inspection must hold. Every field the runner reads
/// is of one of two kinds, and there is no third (nothing is "known and not
/// compared"): compared exactly with a value written here ([`Want::Is`],
/// [`Want::Absent`]), or compared with a value derived from what the runner
/// itself knows ([`Want::From`], [`Want::Created`], [`Want::AsImage`],
/// [`Want::Baseline`], [`Want::Paths`]). An object of fields
/// ([`Want::Fields`]) holds exactly those keys, each one of the two kinds.
#[derive(Debug, Clone)]
pub enum Want {
    /// Reported, and exactly this value: the same type, the same figure (an
    /// integer is never equal to a fraction), every object with exactly
    /// these keys (another key is refused by name), every list of this
    /// length.
    Is(Value),
    /// Not reported: the runtime leaves the field out.
    Absent,
    /// Exactly this value, as [`Want::Is`], derived from what the runner knows.
    From(Known, Value),
    /// A time, `YYYY-MM-DDTHH:MM:SS` with up to nine places of a second and
    /// `Z`, not before this many nanoseconds after 1970: the runner's own
    /// clock just before its `create`.
    Created(i128),
    /// What the container takes from its image. When the inspected image's
    /// own value (`image`) is something, exactly that; when it is none
    /// (absent, null, an empty list or an empty object), exactly what the
    /// baseline reports (`baseline`; absent when it reports nothing),
    /// which must itself be none.
    AsImage {
        image: Value,
        baseline: Option<Value>,
    },
    /// Exactly what the baseline reports for the field; absent when it
    /// reports nothing.
    Baseline(Option<Value>),
    /// None, in the form the baseline reports it (absent, or exactly its
    /// null, empty list or empty object); the baseline's own must be none.
    NoneAs(Option<Value>),
    /// A list of paths the runtime hides or makes read-only: exactly the
    /// baseline's list, nothing appended, removed or reordered, and no entry
    /// at, above or under [`MOUNT_TARGET`] or [`SCRATCH_TARGET`].
    Paths(Value),
    /// An object with these fields and no other.
    Fields(Vec<Field>),
}

impl Want {
    /// Which of the two kinds: `exact` or `derived`; `fields` for an object
    /// whose fields each say.
    pub fn kind(&self) -> &'static str {
        match self {
            Want::Is(_) | Want::Absent => "exact",
            Want::From(..)
            | Want::Created(_)
            | Want::AsImage { .. }
            | Want::Baseline(_)
            | Want::NoneAs(_)
            | Want::Paths(_) => "derived",
            Want::Fields(_) => "fields",
        }
    }
}

/// One field: its key, the property a difference in it is named by, and
/// what it must hold.
#[derive(Debug, Clone)]
pub struct Field {
    pub key: &'static str,
    pub property: &'static str,
    pub want: Want,
}

fn f(key: &'static str, property: &'static str, want: Want) -> Field {
    Field {
        key,
        property,
        want,
    }
}

fn is(v: Value) -> Want {
    Want::Is(v)
}

/// The paths the runtime hides inside every container: the baseline must
/// hold at least these (a host with more devices hides more: the
/// thermal-throttle entry of each CPU, for one). Fewer would show the
/// container more of the host's `/proc` and `/sys`.
pub const MASKED: [&str; 12] = [
    "/proc/acpi",
    "/proc/asound",
    "/proc/interrupts",
    "/proc/kcore",
    "/proc/keys",
    "/proc/latency_stats",
    "/proc/sched_debug",
    "/proc/scsi",
    "/proc/timer_list",
    "/proc/timer_stats",
    "/sys/devices/virtual/powercap",
    "/sys/firmware",
];

/// The paths the runtime makes read-only inside every container: the
/// baseline must hold at least these.
pub const READ_ONLY_PATHS: [&str; 5] = [
    "/proc/bus",
    "/proc/fs",
    "/proc/irq",
    "/proc/sys",
    "/proc/sysrq-trigger",
];

/// The fields of the configuration the container takes from its image,
/// each with the property a difference in it is named by.
pub const FROM_IMAGE: [(&str, &str); 7] = [
    ("ExposedPorts", "ports"),
    ("Volumes", "mount"),
    ("Labels", "labels"),
    ("StopSignal", "stop-signal"),
    ("Healthcheck", "healthcheck"),
    ("OnBuild", "configuration"),
    ("Shell", "configuration"),
];

/// The baseline's name for a run whose container is `name`: at most 54 of
/// its bytes and `-baseline`, so at most 63.
pub fn baseline_name(name: &str) -> String {
    format!(
        "{}-baseline",
        name.get(..name.len().min(54)).unwrap_or(name)
    )
}

/// Whether `path` is `target`, above it or under it.
fn touches(path: &str, target: &str) -> bool {
    path == target
        || target
            .strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('/'))
        || path
            .strip_prefix(target)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A list of plain absolute paths, none at, above or under the request's
/// mount or the scratch, holding every one of `base`.
fn clear_paths(list: &Value, base: &[&str]) -> bool {
    let Some(paths) = list
        .as_array()
        .and_then(|a| a.iter().map(Value::as_str).collect::<Option<Vec<&str>>>())
    else {
        return false;
    };
    paths
        .iter()
        .all(|p| plain_absolute(p) && !touches(p, MOUNT_TARGET) && !touches(p, SCRATCH_TARGET))
        && base.iter().all(|b| paths.contains(b))
}

/// The runtime's own defaults, read from a container the runner creates
/// from the same image with the same settings and no request (no mount of
/// the request directory, no scratch: [`Plan::baseline_args`]), never
/// started and removed before the request's container is made. The fields
/// read from it are those whose value is the host's or the runtime's own
/// and cannot be a constant here: the masked and read-only paths (the
/// runtime's default lists, which grow with the host's CPUs), the storage
/// driver and where it keeps layers, the image's manifest as the runtime
/// chose it, the size of `/dev/shm` (the daemon's default), the AppArmor
/// profile (whether the host has the module) and the configuration the
/// container takes from its image when the image has none. Nothing else of
/// it is read.
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline {
    inspection: Value,
}

impl Baseline {
    fn get(&self, path: &[&str]) -> Option<Value> {
        path.iter()
            .try_fold(&self.inspection, |at, key| at.get(*key))
            .cloned()
    }
}

/// The baseline, from the runtime's inspection of the container made with
/// [`Plan::baseline_args`] (its id and name are the ones the runner gave and
/// its create printed): its masked and read-only paths must each be a list
/// of plain absolute paths holding [`MASKED`] and [`READ_ONLY_PATHS`], none at,
/// above or under `/request` or the scratch, and its AppArmor profile none
/// or the runtime's default. `Err` names what is not.
pub fn baseline(inspection: &Value, id: &str, name: &str) -> Result<Baseline, &'static str> {
    if !is_the_created(inspection, id, name) {
        return Err("inspect");
    }
    let host = inspection.get("HostConfig").ok_or("configuration")?;
    if !host
        .get("MaskedPaths")
        .is_some_and(|l| clear_paths(l, &MASKED))
    {
        return Err("masked-paths");
    }
    if !host
        .get("ReadonlyPaths")
        .is_some_and(|l| clear_paths(l, &READ_ONLY_PATHS))
    {
        return Err("readonly-paths");
    }
    if !matches!(
        inspection.get("AppArmorProfile").and_then(Value::as_str),
        Some("" | "docker-default")
    ) {
        return Err("apparmor");
    }
    Ok(Baseline {
        inspection: inspection.clone(),
    })
}

/// A time as the runtime writes it (`2026-12-24T10:39:25.280933549Z`: UTC,
/// up to nine places of a second, or none), in nanoseconds after 1970; none
/// for any other text.
pub fn time_ns(text: &str) -> Option<i128> {
    let b = text.as_bytes();
    if !text.is_ascii() || b.len() < 20 || b[b.len() - 1] != b'Z' {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let s = &text[from..to];
        s.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| s.parse().ok())
            .flatten()
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let rest = &text[19..text.len() - 1];
    let nanos = match rest.strip_prefix('.') {
        None if rest.is_empty() => 0,
        Some(fraction)
            if (1..=9).contains(&fraction.len())
                && fraction.bytes().all(|c| c.is_ascii_digit()) =>
        {
            format!("{fraction:0<9}").parse::<i64>().ok()?
        }
        _ => return None,
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month_days = usize::try_from(month - 1)
        .ok()
        .and_then(|m| days_in.get(m))?;
    if day < 1 || day > *month_days || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days after 1970-01-01 of a date in the proleptic Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(i128::from(seconds) * 1_000_000_000 + i128::from(nanos))
}

/// The state of a container that was created and never started.
pub fn created_state() -> Value {
    json!({
        "Status": "created", "Running": false, "Paused": false, "Restarting": false,
        "OOMKilled": false, "Dead": false, "Pid": 0, "ExitCode": 0, "Error": "",
        "StartedAt": "0001-01-01T00:00:00Z", "FinishedAt": "0001-01-01T00:00:00Z"
    })
}

fn image_field(image: &Value, key: &str) -> Value {
    image
        .get("Config")
        .and_then(|c| c.get(key))
        .cloned()
        .unwrap_or(Value::Null)
}

/// The whole inspection the runner expects of the container it created
/// with `plan` from `image` (the image's inspection), whose id `create` printed,
/// before it starts: `baseline` is the runtime's own defaults
/// ([`baseline`]) and `not_before` the runner's clock just before its
/// `create`, in nanoseconds after 1970. The image's id and environment must
/// be reported, the environment as text only; otherwise `Err` names what is
/// missing.
pub fn expected(
    plan: &Plan,
    id: &str,
    image: &Value,
    baseline: &Baseline,
    not_before: i128,
) -> Result<Vec<Field>, &'static str> {
    let image_id = image
        .get("Id")
        .and_then(Value::as_str)
        .filter(|i| !i.is_empty())
        .ok_or("image")?;
    let env = image_env(image).ok_or("environment")?;
    let memory = i64::try_from(plan.limits.memory_bytes).map_err(|_| "memory")?;
    let pids = i64::try_from(plan.limits.pids).map_err(|_| "pids-limit")?;
    let source = plan.dir.to_str().ok_or("mount")?;
    let tmpfs = match plan.tmpfs_options() {
        None => f("Tmpfs", "tmpfs", Want::Absent),
        Some(options) => f(
            "Tmpfs",
            "tmpfs",
            Want::From(Known::Limit, json!({ SCRATCH_TARGET: options })),
        ),
    };
    let null = || is(Value::Null);
    let list = || is(json!([]));
    let zero = || is(json!(0));
    let empty = || is(json!(""));
    let limit = |v: Value| Want::From(Known::Limit, v);
    let host = vec![
        f("Binds", "mount", null()),
        f("ContainerIDFile", "container-id-file", empty()),
        f(
            "LogConfig",
            "log-driver",
            is(json!({"Type": "none", "Config": {}})),
        ),
        f("NetworkMode", "network", is(json!("none"))),
        f("PortBindings", "ports", is(json!({}))),
        f(
            "RestartPolicy",
            "restart",
            is(json!({"Name": "no", "MaximumRetryCount": 0})),
        ),
        f("AutoRemove", "auto-remove", is(json!(false))),
        f("VolumeDriver", "mount", empty()),
        f("VolumesFrom", "mount", null()),
        // No terminal: the runtime's size of one, unset.
        f("ConsoleSize", "stdin", is(json!([0, 0]))),
        f("CapAdd", "cap-drop", null()),
        f("CapDrop", "cap-drop", is(json!(["ALL"]))),
        f("CgroupnsMode", "cgroupns", is(json!("private"))),
        f("Dns", "network", null()),
        f("DnsOptions", "network", list()),
        f("DnsSearch", "network", list()),
        f("ExtraHosts", "network", null()),
        f("GroupAdd", "user", null()),
        f("IpcMode", "ipc", is(json!("none"))),
        f("Cgroup", "cgroupns", empty()),
        f("Links", "network", null()),
        f("OomScoreAdj", "memory", zero()),
        // The runtime's own PID namespace for the container.
        f("PidMode", "pid-namespace", empty()),
        f("Privileged", "privileged", is(json!(false))),
        f("PublishAllPorts", "ports", is(json!(false))),
        f("ReadonlyRootfs", "read-only", is(json!(true))),
        // Exactly the one option asked for: another, a conflicting one
        // (`no-new-privileges=false` after it ends with privilege gain allowed)
        // or the same twice is refused.
        f(
            "SecurityOpt",
            "no-new-privileges",
            is(json!(["no-new-privileges"])),
        ),
        tmpfs,
        f("UTSMode", "uts", empty()),
        // Not promised (see the module's head), and not asked for: the
        // runtime's default.
        f("UsernsMode", "userns", empty()),
        // The size of a /dev/shm that IpcMode none (compared above) does not
        // mount: the daemon's default, which a host may set.
        f(
            "ShmSize",
            "ipc",
            Want::Baseline(baseline.get(&["HostConfig", "ShmSize"])),
        ),
        f("Runtime", "runtime", is(json!("runc"))),
        f("Isolation", "isolation", empty()),
        f("CpuShares", "cpus", zero()),
        f("Memory", "memory", limit(json!(memory))),
        // In the runtime's own integer unit, billionths of a processor.
        f("NanoCpus", "cpus", limit(json!(plan.limits.nano_cpus()))),
        f("CgroupParent", "cgroupns", empty()),
        f("BlkioWeight", "blkio", zero()),
        f("BlkioWeightDevice", "blkio", list()),
        f("BlkioDeviceReadBps", "blkio", list()),
        f("BlkioDeviceWriteBps", "blkio", list()),
        f("BlkioDeviceReadIOps", "blkio", list()),
        f("BlkioDeviceWriteIOps", "blkio", list()),
        f("CpuPeriod", "cpus", zero()),
        f("CpuQuota", "cpus", zero()),
        f("CpuRealtimePeriod", "cpus", zero()),
        f("CpuRealtimeRuntime", "cpus", zero()),
        f("CpusetCpus", "cpus", empty()),
        f("CpusetMems", "memory", empty()),
        f("Devices", "devices", list()),
        // None, as this runtime reports none (some leave both out).
        f(
            "DeviceCgroupRules",
            "devices",
            Want::NoneAs(baseline.get(&["HostConfig", "DeviceCgroupRules"])),
        ),
        f(
            "DeviceRequests",
            "devices",
            Want::NoneAs(baseline.get(&["HostConfig", "DeviceRequests"])),
        ),
        f("MemoryReservation", "memory", zero()),
        f("MemorySwap", "memory-swap", limit(json!(memory))),
        f("MemorySwappiness", "memory", null()),
        f("OomKillDisable", "memory", is(json!(false))),
        f("PidsLimit", "pids-limit", limit(json!(pids))),
        f("Ulimits", "ulimits", null()),
        f("CpuCount", "cpus", zero()),
        f("CpuPercent", "cpus", zero()),
        f("IOMaximumIOps", "blkio", zero()),
        f("IOMaximumBandwidth", "blkio", zero()),
        f(
            "Mounts",
            "mount",
            Want::From(
                Known::RequestDir,
                json!([{"Type": "bind", "Source": source, "Target": MOUNT_TARGET, "ReadOnly": true}]),
            ),
        ),
        f(
            "MaskedPaths",
            "masked-paths",
            Want::Paths(
                baseline
                    .get(&["HostConfig", "MaskedPaths"])
                    .ok_or("masked-paths")?,
            ),
        ),
        f(
            "ReadonlyPaths",
            "readonly-paths",
            Want::Paths(
                baseline
                    .get(&["HostConfig", "ReadonlyPaths"])
                    .ok_or("readonly-paths")?,
            ),
        ),
    ];
    let mut config = vec![
        f(
            "Hostname",
            "hostname",
            Want::From(Known::Hostname, json!(id.get(..12).unwrap_or(id))),
        ),
        f("Domainname", "hostname", empty()),
        f("User", "user", is(json!(USER))),
        f("AttachStdin", "stdin", is(json!(false))),
        // Standard output and error are attached (that is how they are
        // read); standard input is not.
        f("AttachStdout", "attach", is(json!(true))),
        f("AttachStderr", "attach", is(json!(true))),
        f("Tty", "stdin", is(json!(false))),
        f("OpenStdin", "stdin", is(json!(false))),
        f("StdinOnce", "stdin", is(json!(false))),
        f(
            "Env",
            "environment",
            Want::From(Known::ImageEnv, Value::from(env)),
        ),
        f("Cmd", "entrypoint", is(json!([MOUNT_TARGET]))),
        f(
            "Image",
            "image",
            Want::From(Known::Image, json!(plan.image)),
        ),
        f("WorkingDir", "entrypoint", is(json!(MOUNT_TARGET))),
        f(
            "Entrypoint",
            "entrypoint",
            Want::From(Known::Program, json!([plan.program])),
        ),
    ];
    config.extend(FROM_IMAGE.iter().map(|(key, property)| {
        f(
            key,
            property,
            Want::AsImage {
                image: image_field(image, key),
                baseline: baseline.get(&["Config", key]),
            },
        )
    }));
    let network = vec![
        f("SandboxID", "network", empty()),
        f("SandboxKey", "network", empty()),
        f("Ports", "ports", is(json!({}))),
        f(
            "Networks",
            "network",
            Want::Fields(vec![f(
                "none",
                "network",
                is(json!({
                    "IPAMConfig": null, "Links": null, "Aliases": null, "DriverOpts": null,
                    "GwPriority": 0, "NetworkID": "", "EndpointID": "", "Gateway": "",
                    "IPAddress": "", "MacAddress": "", "IPPrefixLen": 0, "IPv6Gateway": "",
                    "GlobalIPv6Address": "", "GlobalIPv6PrefixLen": 0, "DNSNames": null
                })),
            )]),
        ),
    ];
    let from_baseline = |key: &'static str, property: &'static str| {
        f(key, property, Want::Baseline(baseline.get(&[key])))
    };
    Ok(vec![
        f("Id", "inspect", Want::From(Known::Id, json!(id))),
        f("Created", "created", Want::Created(not_before)),
        f(
            "Path",
            "entrypoint",
            Want::From(Known::Program, json!(plan.program)),
        ),
        f("Args", "entrypoint", is(json!([MOUNT_TARGET]))),
        // Read before the program starts: created, never started.
        f("State", "state", is(created_state())),
        f(
            "Image",
            "image",
            Want::From(Known::ImageId, json!(image_id)),
        ),
        // The runtime's own files for the container's /etc/resolv.conf,
        // /etc/hostname and /etc/hosts: it writes them when it sets up the
        // network at start, and with no network none exists before it.
        f("ResolvConfPath", "network-files", empty()),
        f("HostnamePath", "network-files", empty()),
        f("HostsPath", "network-files", empty()),
        f("LogPath", "log-driver", empty()),
        f(
            "Name",
            "inspect",
            Want::From(Known::Name, json!(format!("/{}", plan.name))),
        ),
        f("RestartCount", "restart", zero()),
        // The storage driver the daemon is set up with, and where it keeps
        // the root's layers (the root is read-only, compared above).
        from_baseline("Driver", "storage"),
        f("Platform", "configuration", is(json!("linux"))),
        f("MountLabel", "selinux", empty()),
        f("ProcessLabel", "selinux", empty()),
        // The runtime's default profile where the host has the security
        // module, none where it has not (the baseline holds one of the two).
        from_baseline("AppArmorProfile", "apparmor"),
        f("ExecIDs", "exec", null()),
        f("HostConfig", "configuration", Want::Fields(host)),
        from_baseline("Storage", "storage"),
        from_baseline("GraphDriver", "storage"),
        f(
            "Mounts",
            "mount",
            Want::From(
                Known::RequestDir,
                json!([{"Type": "bind", "Source": source, "Destination": MOUNT_TARGET,
                       "Mode": "", "RW": false, "Propagation": "rprivate"}]),
            ),
        ),
        f("Config", "configuration", Want::Fields(config)),
        f("NetworkSettings", "network", Want::Fields(network)),
        // The image's manifest for this host's platform, as the runtime
        // chose it from the image (whose own inspection names only its index).
        from_baseline("ImageManifestDescriptor", "image"),
    ])
}

/// The image's own environment, all text; none when it reports none.
pub fn image_env(image: &Value) -> Option<Vec<String>> {
    image
        .get("Config")
        .and_then(|c| c.get("Env"))
        .and_then(Value::as_array)?
        .iter()
        .map(|e| e.as_str().map(str::to_owned))
        .collect()
}

/// A key the runtime reported, as a refusal can name it: the key when it is
/// short and plain, else a fixed word (the runtime's text is never copied
/// whole).
fn key_name(key: &str) -> &str {
    if !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
    {
        key
    } else {
        "unprintable"
    }
}

fn unknown(path: &str, key: &str) -> Cow<'static, str> {
    let name = key_name(key);
    Cow::Owned(if path.is_empty() {
        format!("unknown:{name}")
    } else {
        format!("unknown:{path}.{name}")
    })
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key_name(key).to_owned()
    } else {
        format!("{path}.{}", key_name(key))
    }
}

/// Null, an empty list or an empty object: none, for a field the container
/// takes from its image.
fn nothing(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// `seen` is exactly `want`; objects key by key (a key not in `want` named),
/// lists element by element.
fn exactly(
    path: &str,
    property: &'static str,
    want: &Value,
    seen: &Value,
) -> Result<(), Cow<'static, str>> {
    match (want, seen) {
        (Value::Object(w), Value::Object(s)) => {
            for (key, w) in w {
                let s = s.get(key).ok_or(Cow::Borrowed(property))?;
                exactly(&join(path, key), property, w, s)?;
            }
            match s.keys().find(|k| !w.contains_key(*k)) {
                Some(key) => Err(unknown(path, key)),
                None => Ok(()),
            }
        }
        (Value::Array(w), Value::Array(s)) if w.len() == s.len() => w
            .iter()
            .zip(s)
            .try_for_each(|(w, s)| exactly(path, property, w, s)),
        _ if want == seen => Ok(()),
        _ => Err(Cow::Borrowed(property)),
    }
}

/// `seen` (none when the key is absent) holds what `field` says.
fn holds(path: &str, field: &Field, seen: Option<&Value>) -> Result<(), Cow<'static, str>> {
    let refused = || Cow::Borrowed(field.property);
    let same = |want: Option<&Value>| match (want, seen) {
        (None, None) => Ok(()),
        (Some(w), Some(s)) if w == s => Ok(()),
        _ => Err(refused()),
    };
    match &field.want {
        Want::Is(want) | Want::From(_, want) => {
            exactly(path, field.property, want, seen.ok_or_else(refused)?)
        }
        Want::Absent => same(None),
        Want::Created(not_before) => seen
            .and_then(Value::as_str)
            .and_then(time_ns)
            .filter(|t| t >= not_before)
            .map(|_| ())
            .ok_or_else(refused),
        Want::AsImage { image, .. } if !nothing(image) => same(Some(image)),
        Want::AsImage { baseline, .. } | Want::NoneAs(baseline) => {
            if baseline.as_ref().is_some_and(|b| !nothing(b)) {
                Err(refused())
            } else {
                same(baseline.as_ref())
            }
        }
        Want::Baseline(want) => same(want.as_ref()),
        Want::Paths(want) => {
            let seen = seen.ok_or_else(refused)?;
            if clear_paths(seen, &[]) && seen == want {
                Ok(())
            } else {
                Err(refused())
            }
        }
        Want::Fields(fields) => compare(path, field.property, fields, seen.ok_or_else(refused)?),
    }
}

/// `seen` is an object holding every field of `fields` as it says and no
/// other key.
fn compare(
    path: &str,
    property: &'static str,
    fields: &[Field],
    seen: &Value,
) -> Result<(), Cow<'static, str>> {
    let object = seen.as_object().ok_or(Cow::Borrowed(property))?;
    for field in fields {
        holds(&join(path, field.key), field, object.get(field.key))?;
    }
    match object
        .keys()
        .find(|k| !fields.iter().any(|f| f.key == k.as_str()))
    {
        Some(key) => Err(unknown(path, key)),
        None => Ok(()),
    }
}

/// The first difference between the runtime's inspection of the container
/// this run created (`container`, one object, parsed strictly, read before
/// it starts) and the one expected ([`expected`]), or none: the property it
/// is named by, or `unknown:<path>` for a field the runner does not know.
/// `image` is the image's inspection, `baseline` the runtime's own defaults
/// and `not_before` the runner's clock just before its `create`.
pub fn unhonoured(
    plan: &Plan,
    container: &Value,
    image: &Value,
    baseline: &Baseline,
    not_before: i128,
) -> Option<Cow<'static, str>> {
    if plan.check().is_err() {
        return Some(Cow::Borrowed("arguments"));
    }
    let Some(id) = container.get("Id").and_then(Value::as_str) else {
        return Some(Cow::Borrowed("inspect"));
    };
    let fields = match expected(plan, id, image, baseline, not_before) {
        Ok(fields) => fields,
        Err(property) => return Some(Cow::Borrowed(property)),
    };
    compare("", "configuration", &fields, container).err()
}

#[cfg(test)]
mod tests;
