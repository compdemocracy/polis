//! One run: create the container, check every setting, start the program,
//! hold it to its limits, read its one line, remove the container by its
//! name, and say what happened.
//!
//! The runtime is driven only through its command line, with its path given
//! and an environment of [`PASSED_TO_RUNTIME`] alone. The runner keeps
//! nothing: the line and the counts are held in memory, the container (and
//! its scratch, when it has any) is removed by its name whatever happened,
//! and the runner then asks the runtime whether the name is gone.

use crate::interrupt;
use crate::isolation::{self, Plan};
use crate::line::{self, Identity};
use crate::output::Report;
use serde_json::Value;
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The only variables of the runner's environment the runtime's command
/// line is given: where its daemon and its configuration are. Nothing else
/// of the runner's environment reaches the runtime, and nothing at all
/// reaches the container.
pub const PASSED_TO_RUNTIME: [&str; 8] = [
    "HOME",
    "PATH",
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CONFIG",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
    "XDG_RUNTIME_DIR",
];

/// How long one of the runtime's own commands (create, inspect, remove) may
/// take.
pub const RUNTIME_COMMAND_LIMIT: Duration = Duration::from_secs(60);
/// How much of a runtime command's output is kept to read it.
const RUNTIME_OUTPUT_BYTES: usize = 1 << 20;
/// How often a running command is looked at.
const POLL: Duration = Duration::from_millis(10);
/// After the container is removed, how long its attached client may take to
/// end before it is ended.
const CLIENT_GRACE: Duration = Duration::from_secs(10);

fn runtime(plan: &Plan, args: &[String]) -> Command {
    let mut command = Command::new(&plan.runtime);
    command.env_clear();
    for name in PASSED_TO_RUNTIME {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.args(args).stdin(Stdio::null());
    command
}

/// A reader of one stream: keeps at most `keep` bytes, counts all, and
/// raises `over` once the count passes `bound`.
fn reader(
    mut stream: impl Read + Send + 'static,
    keep: usize,
    bound: u64,
    count: Arc<AtomicU64>,
    over: Arc<AtomicBool>,
) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = keep.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                    let total = count.fetch_add(n as u64, Ordering::SeqCst) + n as u64;
                    if total > bound {
                        over.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
        kept
    })
}

/// A command run to its end, or ended at its limit.
struct Finished {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Finished {
    fn ok(&self) -> bool {
        self.status.is_some_and(|s| s.success())
    }
}

/// Waits for `child` until `deadline`; ends it there.
fn wait_until(child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// One of the runtime's own commands, within [`RUNTIME_COMMAND_LIMIT`].
fn short(plan: &Plan, args: &[String]) -> Finished {
    let spawned = runtime(plan, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = spawned else {
        return Finished {
            status: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
    };
    let never = Arc::new(AtomicBool::new(false));
    let out = child.stdout.take().map(|s| {
        reader(
            s,
            RUNTIME_OUTPUT_BYTES,
            u64::MAX,
            Arc::new(AtomicU64::new(0)),
            never.clone(),
        )
    });
    let err = child.stderr.take().map(|s| {
        reader(
            s,
            RUNTIME_OUTPUT_BYTES,
            u64::MAX,
            Arc::new(AtomicU64::new(0)),
            never.clone(),
        )
    });
    let status = wait_until(&mut child, Instant::now() + RUNTIME_COMMAND_LIMIT);
    let join = |h: Option<JoinHandle<Vec<u8>>>| h.and_then(|h| h.join().ok()).unwrap_or_default();
    Finished {
        status,
        stdout: join(out),
        stderr: join(err),
    }
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// The runtime's inspection of one container or image: its one object.
fn inspect(plan: &Plan, what: &str, name: &str) -> Option<Value> {
    let done = short(plan, &args(&[what, "inspect", name]));
    if !done.ok() {
        return None;
    }
    let mut all: Value = serde_json::from_slice(&done.stdout).ok()?;
    match all.as_array_mut() {
        Some(list) if list.len() == 1 => list.pop(),
        _ => None,
    }
}

/// The container, removed by its name when it goes out of scope if it was
/// not removed before.
struct Container<'a> {
    plan: &'a Plan,
    removed: bool,
}

impl Container<'_> {
    /// Removes the container by its name (stopping it first if it runs),
    /// then asks the runtime whether the name is gone.
    fn remove(&mut self) -> bool {
        let _ = short(self.plan, &args(&["rm", "--force", &self.plan.name]));
        self.removed = !short(self.plan, &args(&["container", "inspect", &self.plan.name])).ok();
        self.removed
    }
}

impl Drop for Container<'_> {
    fn drop(&mut self) {
        if !self.removed {
            let _ = self.remove();
        }
    }
}

fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Why the program was ended before it ended on its own.
#[derive(Clone, Copy)]
enum Ended {
    TimeLimit,
    Stdout,
    Stderr,
    Interrupted,
}

/// Runs the program for `identity`'s request as `plan` says, and reports.
pub fn run(plan: &Plan, identity: &Identity) -> Report {
    let started = Instant::now();
    let mut report = execute(plan, identity, started);
    report.dur_ms = millis(started);
    report
}

fn execute(plan: &Plan, identity: &Identity, started: Instant) -> Report {
    let refused = |reason, detail| Report::not_compared(identity, &plan.name, reason, detail);
    if interrupt::raised() {
        return refused("interrupted", None);
    }

    // The image's own environment: all the container may hold.
    let Some(image) = inspect(plan, "image", &plan.image) else {
        return refused("image_unavailable", None);
    };
    let image_env: Vec<String> = image
        .get("Config")
        .and_then(|c| c.get("Env"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let created = short(plan, &plan.create_args());
    let mut container = Container {
        plan,
        removed: false,
    };
    let message = String::from_utf8_lossy(&created.stderr).into_owned();
    if !created.ok() {
        let mut report = if let Some(setting) = isolation::refused_setting(&message) {
            refused("isolation_unavailable", Some(setting))
        } else if isolation::image_missing(&message) {
            refused("image_unavailable", None)
        } else {
            refused("runtime_failed", Some("create"))
        };
        report.removed = container.remove();
        return report;
    }
    let setting = isolation::warned_setting(&message).or_else(|| {
        match inspect(plan, "container", &plan.name) {
            Some(made) => isolation::unhonoured(plan, &made, &image_env),
            None => Some("inspect"),
        }
    });
    if let Some(setting) = setting {
        let mut report = refused("isolation_unavailable", Some(setting));
        report.removed = container.remove();
        return report;
    }

    if interrupt::raised() {
        let mut report = refused("interrupted", None);
        report.removed = container.remove();
        return report;
    }

    // Every setting is there: start the program, attached.
    let spawned = runtime(plan, &args(&["start", "--attach", &plan.name]))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut client) = spawned else {
        let mut report = refused("runtime_failed", Some("start"));
        report.removed = container.remove();
        return report;
    };
    let stdout_bytes = Arc::new(AtomicU64::new(0));
    let stderr_bytes = Arc::new(AtomicU64::new(0));
    let stdout_over = Arc::new(AtomicBool::new(false));
    let stderr_over = Arc::new(AtomicBool::new(false));
    let out = client.stdout.take().map(|s| {
        reader(
            s,
            line::MAX_LINE_BYTES,
            line::MAX_LINE_BYTES as u64,
            stdout_bytes.clone(),
            stdout_over.clone(),
        )
    });
    // Standard error is counted, never kept.
    let err = client.stderr.take().map(|s| {
        reader(
            s,
            0,
            plan.limits.stderr_bytes,
            stderr_bytes.clone(),
            stderr_over.clone(),
        )
    });
    let deadline = started + Duration::from_millis(plan.limits.time_limit_ms);
    let mut ended = None;
    loop {
        match client.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(_) => break,
        }
        if stdout_over.load(Ordering::SeqCst) {
            ended = Some(Ended::Stdout);
        } else if stderr_over.load(Ordering::SeqCst) {
            ended = Some(Ended::Stderr);
        } else if interrupt::raised() {
            ended = Some(Ended::Interrupted);
        } else if Instant::now() >= deadline {
            ended = Some(Ended::TimeLimit);
        }
        if ended.is_some() {
            break;
        }
        thread::sleep(POLL);
    }
    if ended.is_some() {
        // The container is removed by its name; its attached client then ends.
        let _ = container.remove();
    }
    let _ = wait_until(&mut client, Instant::now() + CLIENT_GRACE);
    let join = |h: Option<JoinHandle<Vec<u8>>>| h.and_then(|h| h.join().ok()).unwrap_or_default();
    let printed = join(out);
    let _ = join(err);

    let state = if container.removed {
        None
    } else {
        inspect(plan, "container", &plan.name).and_then(|c| c.get("State").cloned())
    };
    let removed = container.removed || container.remove();
    let mut report = refused("runtime_failed", Some("state"));
    report.stdout_bytes = stdout_bytes.load(Ordering::SeqCst);
    report.stderr_bytes = stderr_bytes.load(Ordering::SeqCst);
    report.removed = removed;
    report.exit_code = state
        .as_ref()
        .and_then(|s| s.get("ExitCode"))
        .and_then(Value::as_i64);
    report.oom_killed = state
        .as_ref()
        .and_then(|s| s.get("OOMKilled"))
        .and_then(Value::as_bool);
    let start_error = state
        .as_ref()
        .and_then(|s| s.get("Error"))
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
        .map(str::to_owned);

    let still_running = state
        .as_ref()
        .and_then(|s| s.get("Running"))
        .and_then(Value::as_bool)
        != Some(false);
    let (reason, detail) = match ended {
        Some(Ended::TimeLimit) => (Some("time_limit"), None),
        Some(Ended::Stdout) => (Some("output_over_bound"), Some("stdout")),
        Some(Ended::Stderr) => (Some("output_over_bound"), Some("stderr")),
        Some(Ended::Interrupted) => (Some("interrupted"), None),
        None if state.is_none() => (Some("runtime_failed"), Some("state")),
        // The attached client ended and the program had not.
        None if still_running => (Some("runtime_failed"), Some("attach")),
        None if report.oom_killed == Some(true) => (Some("memory_limit"), None),
        // The runtime could not start the program as set up: a setting it
        // accepted at create and could not apply.
        None if start_error.is_some() => (
            Some("isolation_unavailable"),
            Some(
                start_error
                    .as_deref()
                    .and_then(isolation::refused_setting)
                    .unwrap_or("start"),
            ),
        ),
        None if report.exit_code != Some(0) => (Some("program_failed"), None),
        None => match line::check(&printed, identity) {
            Ok(verdict) => {
                report.verdict = verdict;
                report.observation = Some(printed[..printed.len() - 1].to_vec());
                (None, None)
            }
            Err(check) => (Some("line_inconsistent"), Some(check.as_str())),
        },
    };
    report.reason = reason;
    report.detail = detail;
    report
}
