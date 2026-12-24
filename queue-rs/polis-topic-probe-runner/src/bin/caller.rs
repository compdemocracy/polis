//! `polis-topic-probe-caller`: the topic comparison probe's two programs
//! started as one, by a caller that owns the directory they share.
//!
//! ```text
//! polis-topic-probe-caller --reader <path> --runner <path> --work <new directory> \
//!     -- <the reader's arguments> -- <the runner's arguments>
//! ```
//!
//! The caller makes `--work` (new, owner-only, in a parent of the same user
//! that nobody else may write in), starts the reader with `--out
//! <work>/scratch` added, and then, for each run the reader wrote a request
//! directory for, in the reader's order, the runner with `--request-dir
//! <work>/scratch/<directory>` added. Then it removes `--work` whole and
//! checks that it is gone, on every exit after it was made: every run done,
//! the reader refused or failed, a runner failed, a hang-up, interrupt or
//! terminate signal (passed on to the program running at the time, which
//! clears what it made and ends), or what the reader printed could not be
//! read.
//!
//! Only the reader is given the database settings: it is started with the
//! caller's environment, less the container runtime's own variables. The
//! runner is given those variables (`HOME`, `PATH` and the runtime's) and
//! nothing else. The caller itself reads no setting of either: it names no
//! connection string.
//!
//! On standard output, one line per selected run, in the reader's order:
//! the runner's line for a run the reader wrote a directory for, else the
//! reader's own `not_compared` line, byte for byte; nothing else (not the
//! reader's summary, not a line from a reader that did not end with 0).
//! What goes wrong is said on standard error.
//!
//! Exit status: 0 every selected run has its line; 2 its own misuse,
//! nothing made; 3 the reader ended with another status than 0, or printed
//! what the caller cannot read; 4 a runner ended with another status than
//! 0 or did not print one line; 5 a signal; 6 something that one of the two
//! programs should have removed was still there (the caller removed it), or
//! `--work` could not be removed.

use polis_topic_probe_runner::{interrupt, run, scratch, strict};
use serde_json::Value;
use std::ffi::c_int;
use std::fs::{self, DirBuilder};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const USAGE: &str = "usage: polis-topic-probe-caller --reader <path> --runner <path> --work <new directory> -- <the reader's arguments> -- <the runner's arguments>";

const EXIT_USAGE: u8 = 2;
const EXIT_READER: u8 = 3;
const EXIT_RUNNER: u8 = 4;
const EXIT_INTERRUPTED: u8 = 5;
const EXIT_LEFT: u8 = 6;

/// The most the reader may print (one short line per selected run), and the
/// most a runner may (its one line).
const READER_OUTPUT_BYTES: usize = 16 << 20;
const RUNNER_OUTPUT_BYTES: usize = 1 << 20;
/// How often a running program is looked at.
const POLL: Duration = Duration::from_millis(10);
/// The terminate signal, the same number on Linux and macOS.
const SIGTERM: c_int = 15;
/// The scratch's name inside `--work`.
const SCRATCH: &str = "scratch";

unsafe extern "C" {
    fn kill(pid: c_int, signal: c_int) -> c_int;
}

fn misuse(what: &str) -> ExitCode {
    eprintln!("polis-topic-probe-caller: {what}\n{USAGE}");
    ExitCode::from(EXIT_USAGE)
}

struct Args {
    reader: PathBuf,
    runner: PathBuf,
    work: PathBuf,
    reader_args: Vec<String>,
    runner_args: Vec<String>,
}

fn parse(arguments: &[String]) -> Result<Args, String> {
    let mut groups = arguments.split(|a| a == "--");
    let own = groups.next().unwrap_or_default();
    let reader_args = groups
        .next()
        .ok_or("give the reader's arguments after --")?;
    let runner_args = groups
        .next()
        .ok_or("give the runner's arguments after a second --")?;
    if groups.next().is_some() {
        return Err("-- given more than twice".into());
    }
    let (mut reader, mut runner, mut work) = (None, None, None);
    let mut rest = own.iter();
    while let Some(flag) = rest.next() {
        let value = rest.next().ok_or(format!("{flag} takes a value"))?;
        match flag.as_str() {
            "--reader" => reader = Some(PathBuf::from(value)),
            "--runner" => runner = Some(PathBuf::from(value)),
            "--work" => work = Some(PathBuf::from(value)),
            _ => return Err(format!("{flag} is not an argument")),
        }
    }
    let program = |p: Option<PathBuf>, name: &str| match p {
        Some(p) if p.is_absolute() && p.is_file() => Ok(p),
        _ => Err(format!(
            "--{name} takes the absolute path of the {name}'s binary"
        )),
    };
    let reader = program(reader, "reader")?;
    let runner = program(runner, "runner")?;
    let work = work.ok_or("--work is required")?;
    // The caller gives these two itself.
    if reader_args.iter().any(|a| a == "--out") {
        return Err("the reader's --out is the caller's to give".into());
    }
    if runner_args.iter().any(|a| a == "--request-dir") {
        return Err("the runner's --request-dir is the caller's to give".into());
    }
    Ok(Args {
        reader,
        runner,
        work,
        reader_args: reader_args.to_vec(),
        runner_args: runner_args.to_vec(),
    })
}

/// Makes `--work`: new, owner-only, in a parent of the same user that nobody
/// else may write in. Its absolute path.
fn make_work(work: &Path) -> Result<PathBuf, &'static str> {
    if fs::symlink_metadata(work).is_ok() {
        return Err("--work already exists; give a new directory");
    }
    let parent = match work.parent() {
        Some(p) if p.as_os_str().is_empty() => Path::new("."),
        Some(p) => p,
        None => return Err("--work has no parent"),
    };
    let above = fs::metadata(parent).map_err(|_| "--work's parent is not there")?;
    DirBuilder::new()
        .mode(0o700)
        .create(work)
        .map_err(|_| "--work could not be made")?;
    let made = (|| {
        let own = fs::symlink_metadata(work).map_err(|_| "--work could not be made")?;
        if !above.is_dir() || above.uid() != own.uid() || above.mode() & 0o022 != 0 {
            return Err(
                "--work's parent is not a directory of the same user that only that user may write in",
            );
        }
        fs::set_permissions(work, fs::Permissions::from_mode(0o700))
            .map_err(|_| "--work could not be made")?;
        work.canonicalize().map_err(|_| "--work could not be made")
    })();
    if made.is_err() {
        let _ = fs::remove_dir_all(work);
    }
    made
}

/// `--work`, removed when it goes out of scope if it was not before.
struct Work {
    path: PathBuf,
    cleared: bool,
}

impl Work {
    /// Removes it whole; true when it is gone: only the system's own "no
    /// such file" proves that (a failure to look, such as a parent that
    /// can no longer be searched, is not absence).
    fn clear(&mut self) -> bool {
        let _ = fs::remove_dir_all(&self.path);
        self.cleared = matches!(
            fs::symlink_metadata(&self.path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        );
        self.cleared
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if !self.cleared {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// A program run to its end, its standard output kept up to `keep` bytes.
struct Ended {
    status: Option<ExitStatus>,
    stdout: Vec<u8>,
    over: bool,
    interrupted: bool,
}

fn reader_of(mut stream: impl Read + Send + 'static, keep: usize) -> JoinHandle<(Vec<u8>, bool)> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut over = false;
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = keep.saturating_sub(kept.len());
                    over |= n > room;
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                }
            }
        }
        (kept, over)
    })
}

/// Starts `command` and waits for its end; a signal to the caller is passed
/// on to it once, as a terminate signal, and it is waited for still.
fn run_to_end(command: &mut Command, keep: usize) -> Result<Ended, String> {
    let mut child: Child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| e.to_string())?;
    let out = child.stdout.take().map(|s| reader_of(s, keep));
    let mut passed_on = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        if interrupt::raised() && !passed_on {
            passed_on = true;
            if let Ok(pid) = c_int::try_from(child.id()) {
                // SAFETY: `kill` is the C library's; the pid is this
                // caller's own child, not yet waited for.
                unsafe {
                    kill(pid, SIGTERM);
                }
            }
        }
        thread::sleep(POLL);
    };
    let (stdout, over) = out.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Ended {
        status,
        stdout,
        over,
        interrupted: passed_on || interrupt::raised(),
    })
}

/// A reader's line: a request (its directory), a decline (printed as it
/// is), the summary, or what the caller cannot read.
enum Said {
    Request(String),
    Declined,
    Summary(u64),
}

fn said(line: &[u8]) -> Option<Said> {
    let v = strict::parse(line).ok()?;
    match v.get("schema").and_then(Value::as_str)? {
        "polis-topic-probe-reader.run/2" => match v.get("outcome").and_then(Value::as_str)? {
            "request" => {
                let dir = v.get("directory").and_then(Value::as_str)?;
                // One name, directly inside the scratch.
                let plain = !dir.is_empty()
                    && !dir.starts_with('.')
                    && dir
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                plain.then(|| Said::Request(dir.to_owned()))
            }
            "not_compared" => Some(Said::Declined),
            _ => None,
        },
        "polis-topic-probe-reader.summary/1" => {
            v.get("requests").and_then(Value::as_u64).map(Said::Summary)
        }
        _ => None,
    }
}

fn print(bytes: &[u8]) -> bool {
    let mut out = std::io::stdout().lock();
    out.write_all(bytes).and_then(|()| out.flush()).is_ok()
}

/// The variables the reader is not given: the container runtime's own.
fn runtime_only() -> impl Iterator<Item = &'static str> {
    run::PASSED_TO_RUNTIME
        .iter()
        .copied()
        .filter(|name| *name != "HOME" && *name != "PATH")
}

/// Everything after `--work` was made; the exit status before `--work` is
/// removed, and whether something was left that a program should have
/// removed.
fn probe(args: &Args, scratch_dir: &Path) -> (u8, bool) {
    let mut left = false;
    if interrupt::raised() {
        return (EXIT_INTERRUPTED, left);
    }
    let mut reader = Command::new(&args.reader);
    reader.args(&args.reader_args).arg("--out").arg(scratch_dir);
    for name in runtime_only() {
        reader.env_remove(name);
    }
    let read = match run_to_end(&mut reader, READER_OUTPUT_BYTES) {
        Ok(read) => read,
        Err(e) => {
            eprintln!("polis-topic-probe-caller: the reader could not be started: {e}");
            return (EXIT_READER, left);
        }
    };
    if read.interrupted {
        left |= scratch_dir.exists();
        return (EXIT_INTERRUPTED, left);
    }
    if read.status.is_none_or(|s| !s.success()) {
        eprintln!(
            "polis-topic-probe-caller: the reader ended with {}; no run is started",
            read.status
                .map_or("no status".to_owned(), |s| s.to_string())
        );
        left |= scratch_dir.exists();
        return (EXIT_READER, left);
    }
    // Every line read before anything is run.
    let lines: Vec<&[u8]> = read.stdout.split_inclusive(|b| *b == b'\n').collect();
    let parsed: Option<Vec<Said>> = lines.iter().map(|l| said(l)).collect();
    let requests = parsed.as_ref().map_or(0, |p| {
        p.iter().filter(|s| matches!(s, Said::Request(_))).count() as u64
    });
    let summaries: Vec<u64> = parsed
        .iter()
        .flatten()
        .filter_map(|s| match s {
            Said::Summary(n) => Some(*n),
            _ => None,
        })
        .collect();
    let readable = !read.over
        && read.stdout.last().is_none_or(|b| *b == b'\n')
        && parsed.is_some()
        // A reader that is off (no --max-comments) prints nothing at all.
        && (summaries == [requests] || lines.is_empty());
    let Some(parsed) = parsed.filter(|_| readable) else {
        eprintln!(
            "polis-topic-probe-caller: what the reader printed cannot be read; no run is started"
        );
        return (EXIT_READER, left);
    };
    if requests == 0 {
        // The reader clears its scratch when it hands nothing over.
        left |= scratch_dir.exists();
    }
    // Every directory the reader named is one it wrote in its scratch,
    // before any run is started.
    for said in &parsed {
        if let Said::Request(dir) = said
            && !scratch::holds_request(&scratch_dir.join(dir))
        {
            eprintln!(
                "polis-topic-probe-caller: the reader named a request directory that is not in its scratch: {dir}; no run is started"
            );
            return (EXIT_READER, left);
        }
    }
    for (line, said) in lines.iter().zip(&parsed) {
        match said {
            Said::Summary(_) => {}
            Said::Declined => {
                if !print(line) {
                    return (EXIT_RUNNER, left);
                }
            }
            Said::Request(dir) => {
                if interrupt::raised() {
                    return (EXIT_INTERRUPTED, left);
                }
                let request = scratch_dir.join(dir);
                let mut runner = Command::new(&args.runner);
                runner
                    .env_clear()
                    .envs(run::runtime_environment())
                    .args(&args.runner_args)
                    .arg("--request-dir")
                    .arg(&request);
                let ran = match run_to_end(&mut runner, RUNNER_OUTPUT_BYTES) {
                    Ok(ran) => ran,
                    Err(e) => {
                        eprintln!("polis-topic-probe-caller: the runner could not be started: {e}");
                        return (EXIT_RUNNER, left);
                    }
                };
                let one_line = !ran.over
                    && ran.stdout.last() == Some(&b'\n')
                    && ran.stdout.iter().filter(|b| **b == b'\n').count() == 1;
                if ran.status.is_some_and(|s| s.success()) && one_line {
                    if !print(&ran.stdout) {
                        return (EXIT_RUNNER, left);
                    }
                    // The runner removes the request directory after its run.
                    left |= request.exists();
                } else {
                    eprintln!(
                        "polis-topic-probe-caller: the runner ended with {} on {dir}; no further run is started",
                        ran.status.map_or("no status".to_owned(), |s| s.to_string())
                    );
                    return (
                        if ran.interrupted {
                            EXIT_INTERRUPTED
                        } else {
                            EXIT_RUNNER
                        },
                        left,
                    );
                }
                if ran.interrupted {
                    return (EXIT_INTERRUPTED, left);
                }
            }
        }
    }
    // The runner removes the scratch with the last request directory.
    left |= scratch_dir.exists();
    (0, left)
}

fn main() -> ExitCode {
    // A hang-up, interrupt or terminate signal from here on is passed on to
    // the program running, and ends the probe with --work removed.
    interrupt::catch();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse(&arguments) {
        Ok(args) => args,
        Err(e) => return misuse(&e),
    };
    let path = match make_work(&args.work) {
        Ok(path) => path,
        Err(e) => return misuse(e),
    };
    let mut work = Work {
        path,
        cleared: false,
    };
    let scratch_dir = work.path.join(SCRATCH);
    let (mut code, left) = probe(&args, &scratch_dir);
    if left {
        eprintln!(
            "polis-topic-probe-caller: a program left what it should have removed in {}; removed",
            work.path.display()
        );
    }
    if !work.clear() {
        eprintln!(
            "polis-topic-probe-caller: {} could not be removed",
            work.path.display()
        );
        code = EXIT_LEFT;
    } else if left && code == 0 {
        code = EXIT_LEFT;
    }
    ExitCode::from(code)
}
