//! One run: create the container, check every setting, start the program,
//! hold it to its limits, read its one line, remove the container, and say
//! what happened.
//!
//! The runtime is driven only through its command line, with its path given
//! and an environment of [`PASSED_TO_RUNTIME`] alone. The runner acts only
//! on the container it created: after a successful `create`, every command
//! (inspect, start, remove) names the id that `create` printed, never the
//! name. A name already taken is `name_in_use` and nothing is touched; a
//! `create` that printed no id is `runtime_failed` and nothing is touched.
//! The runner keeps nothing: the line and the counts are held in memory, the
//! container (and its scratch, when it has any) is removed by its id
//! whatever happened, and it is `removed` only when the removal succeeded
//! and the runtime then says it has no such container. A removal that is not
//! confirmed is `runtime_failed` (`remove`), whatever the program said.

use crate::interrupt;
use crate::isolation::{self, Plan};
use crate::line::{self, Identity};
use crate::output::Report;
use crate::strict;
use serde_json::Value;
use std::borrow::Cow;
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
/// An exit status of 137 (killed) with the runtime's out-of-memory flag
/// false is read once more after this long: the runtime can record the
/// out-of-memory event after the exit.
pub const OOM_RECHECK: Duration = Duration::from_millis(500);

/// The variables of [`PASSED_TO_RUNTIME`] this process has, with their
/// values: the whole environment the runtime's command line is given (and,
/// from the probe's caller, the whole environment the runner is given).
pub fn runtime_environment() -> Vec<(&'static str, std::ffi::OsString)> {
    PASSED_TO_RUNTIME
        .iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (*name, value)))
        .collect()
}

fn runtime(plan: &Plan, args: &[String]) -> Command {
    let mut command = Command::new(&plan.runtime);
    command.env_clear().envs(runtime_environment());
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

/// The runtime's inspection of one container or image: its one object,
/// read with the strict reader (a key twice in any object, at any depth, is
/// `duplicate_key`); `inspect` for any other failure.
fn inspect(plan: &Plan, what: &str, target: &str) -> Result<Value, &'static str> {
    let done = short(plan, &args(&[what, "inspect", target]));
    if !done.ok() {
        return Err("inspect");
    }
    let mut all = strict::parse(&done.stdout).map_err(|e| match e {
        strict::JsonError::Duplicate => "duplicate_key",
        strict::JsonError::Invalid => "inspect",
    })?;
    match all.as_array_mut() {
        Some(list) if list.len() == 1 => list.pop().ok_or("inspect"),
        _ => Err("inspect"),
    }
}

/// The state of the container, from a fresh inspection.
fn state_of(plan: &Plan, id: &str) -> Option<Value> {
    inspect(plan, "container", id)
        .ok()
        .and_then(|c| c.get("State").cloned())
}

/// The container this run created, by the id `create` printed; removed by
/// that id when it goes out of scope if it was not removed before.
struct Container<'a> {
    plan: &'a Plan,
    id: String,
    removed: bool,
}

impl Container<'_> {
    /// Removes the container by its id (stopping it first if it runs). It is
    /// `removed` only when the removal succeeded and an inspection of the id
    /// then fails because there is no such container.
    fn remove(&mut self) -> bool {
        let removal = short(self.plan, &args(&["rm", "--force", &self.id]));
        let after = short(self.plan, &args(&["container", "inspect", &self.id]));
        self.removed = removal.ok()
            && !after.ok()
            && isolation::no_such_container(&String::from_utf8_lossy(&after.stderr));
        self.removed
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
    // A value of the vector that does not fit (the binary refuses it as
    // misuse first): nothing is asked of the runtime.
    if let Err(setting) = plan.check() {
        return refused("isolation_unavailable", Some(setting));
    }

    // The image's own id and environment: the container must be made from
    // that image and hold exactly that environment. An image whose
    // inspection reports neither, or an entry that is not text, is no
    // evidence: nothing is created.
    let image = match inspect(plan, "image", &plan.image) {
        Ok(image) => image,
        Err("duplicate_key") => return refused("isolation_unavailable", Some("duplicate_key")),
        Err(_) => return refused("image_unavailable", None),
    };
    if image
        .get("Id")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        return refused("isolation_unavailable", Some("image"));
    }
    if isolation::image_env(&image).is_none() {
        return refused("isolation_unavailable", Some("environment"));
    }

    // The runtime's own defaults, from a container made from the same image
    // with the same settings and no request, never started, removed before
    // the request's container is made.
    let baseline = match read_baseline(plan) {
        Ok(baseline) => baseline,
        Err((reason, detail)) => return refused(reason, Some(detail)),
    };
    if interrupt::raised() {
        return refused("interrupted", None);
    }

    // Nothing was made by a create that failed or printed no id: nothing is
    // touched. The container must have been made after this instant.
    let not_before = now_ns();
    let (id, message) = match create(plan, &plan.create_args()) {
        Ok(made) => made,
        Err((reason, detail)) => return refused(reason, detail),
    };
    let mut container = Container {
        plan,
        id,
        removed: false,
    };
    let mut report = with_container(
        plan,
        identity,
        started,
        &mut container,
        Evidence {
            image: &image,
            baseline: &baseline,
            not_before,
        },
        &message,
    );
    if !container.removed {
        let _ = container.remove();
    }
    report.removed = container.removed;
    if !report.removed && report.reason.is_none() {
        // The program's line is not relayed from a run that may have left
        // its container behind.
        report.verdict = "not_compared".to_owned();
        report.observation = None;
        report.reason = Some("runtime_failed");
        report.detail = Some(Cow::Borrowed("remove"));
    }
    report
}

/// The runner's clock, in nanoseconds after 1970.
fn now_ns() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
}

/// A `create` with `args`: the id it printed and its message, or why
/// nothing was made (a reason and its detail). Nothing is touched when it
/// fails or prints no id.
fn create(
    plan: &Plan,
    args: &[String],
) -> Result<(String, String), (&'static str, Option<&'static str>)> {
    let created = short(plan, args);
    let message = String::from_utf8_lossy(&created.stderr).into_owned();
    if !created.ok() {
        return Err(if isolation::name_in_use(&message) {
            ("name_in_use", None)
        } else if let Some(setting) = isolation::refused_setting(&message) {
            ("isolation_unavailable", Some(setting))
        } else if isolation::image_missing(&message) {
            ("image_unavailable", None)
        } else {
            ("runtime_failed", Some("create"))
        });
    }
    match isolation::created_id(&created.stdout) {
        Some(id) => Ok((id, message)),
        None => Err(("runtime_failed", Some("create"))),
    }
}

/// The baseline ([`isolation::Baseline`]): created with
/// [`Plan::baseline_args`], read by its id, and removed by its id whatever
/// it said; never started. A failure is a reason and its detail: the
/// create's own, `isolation_unavailable` for a warning or a baseline that
/// is not one, `runtime_failed` `remove` for a removal not confirmed.
fn read_baseline(plan: &Plan) -> Result<isolation::Baseline, (&'static str, &'static str)> {
    let (id, message) = create(plan, &plan.baseline_args())
        .map_err(|(reason, detail)| (reason, detail.unwrap_or("baseline")))?;
    let mut container = Container {
        plan,
        id,
        removed: false,
    };
    let read = match isolation::warned_setting(&message) {
        Some(warned) => Err(warned),
        None => inspect(plan, "container", &container.id).and_then(|made| {
            isolation::baseline(&made, &container.id, &isolation::baseline_name(&plan.name))
        }),
    };
    if !container.remove() {
        return Err(("runtime_failed", "remove"));
    }
    read.map_err(|detail| ("isolation_unavailable", detail))
}

/// What the request's container is compared with besides the plan: the
/// image's inspection, the baseline, and the runner's clock just before its
/// `create`.
struct Evidence<'a> {
    image: &'a Value,
    baseline: &'a isolation::Baseline,
    not_before: i128,
}

/// The run of a container this run created: everything from its inspection
/// to its line. The caller removes the container afterwards if this did not.
fn with_container(
    plan: &Plan,
    identity: &Identity,
    started: Instant,
    container: &mut Container<'_>,
    evidence: Evidence<'_>,
    create_message: &str,
) -> Report {
    let refused = |reason, detail| Report::not_compared(identity, &plan.name, reason, detail);
    let made = inspect(plan, "container", &container.id);
    let setting: Option<Cow<'static, str>> = match isolation::warned_setting(create_message) {
        Some(warned) => Some(Cow::Borrowed(warned)),
        None => match &made {
            Ok(made) if isolation::is_the_created(made, &container.id, &plan.name) => {
                isolation::unhonoured(
                    plan,
                    made,
                    evidence.image,
                    evidence.baseline,
                    evidence.not_before,
                )
            }
            Ok(_) => Some(Cow::Borrowed("inspect")),
            Err(why) => Some(Cow::Borrowed(*why)),
        },
    };
    if let Some(setting) = setting {
        let mut report = refused("isolation_unavailable", None);
        report.detail = Some(setting);
        return report;
    }
    if interrupt::raised() {
        return refused("interrupted", None);
    }

    // Every setting is proven: start the program, attached.
    let spawned = runtime(plan, &args(&["start", "--attach", &container.id]))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut client) = spawned else {
        return refused("runtime_failed", Some("start"));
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
        // The container is removed by its id; its attached client then ends.
        let _ = container.remove();
    }
    let _ = wait_until(&mut client, Instant::now() + CLIENT_GRACE);
    let join = |h: Option<JoinHandle<Vec<u8>>>| h.and_then(|h| h.join().ok()).unwrap_or_default();
    let printed = join(out);
    let _ = join(err);
    // The whole of each stream, counted to its end: more than one line's
    // bound on standard output, or more than the bound on standard error, is
    // over the bound even when the program had ended before it was seen.
    let stdout_total = stdout_bytes.load(Ordering::SeqCst);
    let stderr_total = stderr_bytes.load(Ordering::SeqCst);
    if ended.is_none() {
        if stdout_total > line::MAX_LINE_BYTES as u64 {
            ended = Some(Ended::Stdout);
        } else if stderr_total > plan.limits.stderr_bytes {
            ended = Some(Ended::Stderr);
        }
    }

    let mut state = if container.removed {
        None
    } else {
        state_of(plan, &container.id)
    };
    // Killed (137) with the out-of-memory flag false, on its own: the
    // runtime may not have recorded the out-of-memory event yet. Read once
    // more; if it still says false, the reason stays `program_failed`, with
    // `oom_unconfirmed` beside it.
    let killed_unexplained = |state: &Option<Value>| {
        state.as_ref().is_some_and(|s| {
            s.get("ExitCode").and_then(Value::as_i64) == Some(137)
                && s.get("OOMKilled").and_then(Value::as_bool) == Some(false)
        })
    };
    let mut rechecked = false;
    if ended.is_none() && !container.removed && killed_unexplained(&state) {
        thread::sleep(OOM_RECHECK);
        if let Some(again) = state_of(plan, &container.id) {
            state = Some(again);
        }
        rechecked = true;
    }
    let mut report = refused("runtime_failed", Some("state"));
    report.stdout_bytes = stdout_total;
    report.stderr_bytes = stderr_total;
    report.isolation = isolation::PROVEN.to_vec();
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
        None if report.exit_code != Some(0) => (
            Some("program_failed"),
            (rechecked && report.oom_killed != Some(true)).then_some("oom_unconfirmed"),
        ),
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
    report.detail = detail.map(Cow::Borrowed);
    report
}
