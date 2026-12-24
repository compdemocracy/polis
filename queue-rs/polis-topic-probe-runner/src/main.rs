//! `polis-topic-probe-runner`: see the README for every argument.
//!
//! Exit status 0 when its one line is written (whatever the line says); 2
//! for its own misuse (an argument it cannot take, a request directory
//! without a readable request, or one that is not directly inside the
//! reader's scratch), with one line on standard error naming it and nothing
//! on standard output, and nothing touched.
//!
//! Once the request is read, the request directory is the runner's: it is
//! removed after the run whatever happened, and the scratch with it once it
//! holds nothing else ([`scratch::clear_request`]).

use polis_topic_probe_runner::isolation::{Limits, Plan};
use polis_topic_probe_runner::{interrupt, request, run, scratch};
use std::io::Write;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: polis-topic-probe-runner --runtime <path> --image <image> --program <path in the image> --request-dir <dir> [--container-name <name>] [--user <uid:gid>] [--cpus <n>] [--memory-bytes <n>] [--pids <n>] [--scratch-bytes <n>] [--time-limit-ms <n>] [--stderr-bytes <n>]";

fn misuse(what: &str) -> ! {
    eprintln!("polis-topic-probe-runner: {what}\n{USAGE}");
    std::process::exit(2)
}

fn whole(name: &str, text: &str, least: u64) -> u64 {
    match text.parse::<u64>() {
        Ok(n) if n >= least => n,
        _ => misuse(&format!("{name} takes a whole number of at least {least}")),
    }
}

/// CPUs as a decimal with at most three places, in thousandths.
fn cpus_milli(text: &str) -> u64 {
    let (whole_part, fraction) = text.split_once('.').unwrap_or((text, ""));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(whole_part) || (!fraction.is_empty() && !digits(fraction)) || fraction.len() > 3 {
        misuse("--cpus takes a decimal such as 1 or 0.5");
    }
    let padded = format!("{fraction:0<3}");
    let milli = whole_part
        .parse::<u64>()
        .ok()
        .and_then(|w| w.checked_mul(1000))
        .and_then(|w| padded.parse::<u64>().ok().map(|f| w + f));
    match milli {
        Some(m) if m >= 10 => m,
        _ => misuse("--cpus takes at least 0.01"),
    }
}

/// A container name the runtime cannot read as an id (it holds a `-`) and
/// that its command line takes as one word.
fn container_name(text: &str) -> String {
    let fits = !text.is_empty()
        && text.len() <= 63
        && text.contains('-')
        && text.as_bytes()[0].is_ascii_alphanumeric()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.');
    if !fits {
        misuse(
            "--container-name takes letters, digits, '-', '_' and '.', at most 63, with at least one '-'",
        );
    }
    text.to_owned()
}

/// `uid:gid`, both numbers, neither 0.
fn user(text: &str) -> String {
    let fits = text.split_once(':').is_some_and(|(u, g)| {
        [u, g]
            .iter()
            .all(|n| n.parse::<u32>().is_ok_and(|n| n > 0) && n.bytes().all(|b| b.is_ascii_digit()))
    });
    if !fits {
        misuse("--user takes uid:gid, both numbers and neither 0 (never root)");
    }
    text.to_owned()
}

fn request_dir(text: &str) -> PathBuf {
    let dir = match Path::new(text).canonicalize() {
        Ok(dir) if dir.is_dir() => dir,
        _ => misuse("--request-dir is not a directory"),
    };
    match dir.to_str() {
        Some(s) if !s.contains(',') && !s.contains('"') && !s.contains('\n') => dir,
        _ => misuse(
            "--request-dir must be a UTF-8 path with no comma, quote or newline (the mount's syntax)",
        ),
    }
}

fn plan(arguments: &[String]) -> Plan {
    let mut runtime = None;
    let mut image = None;
    let mut program = None;
    let mut dir = None;
    let mut name = None;
    let mut uid = "65534:65534".to_owned();
    let mut limits = Limits::default();
    let mut rest = arguments.iter();
    while let Some(flag) = rest.next() {
        let Some(value) = rest.next() else {
            misuse(&format!("{flag} takes a value"))
        };
        match flag.as_str() {
            "--runtime" => runtime = Some(PathBuf::from(value)),
            "--image" => image = Some(value.clone()),
            "--program" => program = Some(value.clone()),
            "--request-dir" => dir = Some(request_dir(value)),
            "--container-name" => name = Some(container_name(value)),
            "--user" => uid = user(value),
            "--cpus" => limits.cpus_milli = cpus_milli(value),
            "--memory-bytes" => limits.memory_bytes = whole(flag, value, 6 << 20),
            "--pids" => limits.pids = whole(flag, value, 1),
            "--scratch-bytes" => limits.scratch_bytes = whole(flag, value, 0),
            "--time-limit-ms" => limits.time_limit_ms = whole(flag, value, 100),
            "--stderr-bytes" => limits.stderr_bytes = whole(flag, value, 0),
            _ => misuse(&format!("{flag} is not an argument")),
        }
    }
    let runtime = match runtime {
        Some(r) if r.is_absolute() && r.is_file() => r,
        _ => misuse("--runtime takes the absolute path of the container runtime's command"),
    };
    let image = match image {
        Some(i) if !i.is_empty() && !i.starts_with('-') && !i.contains(char::is_whitespace) => i,
        _ => misuse(
            "--image takes an image already on this host (there is no default; nothing is pulled)",
        ),
    };
    let program = match program {
        Some(p) if p.starts_with('/') && !p.contains(char::is_whitespace) => p,
        _ => misuse("--program takes the program's absolute path inside the image"),
    };
    let Some(dir) = dir else {
        misuse("--request-dir is required")
    };
    let name = name.unwrap_or_else(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        format!("polis-topic-probe-{}-{nanos}", std::process::id())
    });
    Plan {
        runtime,
        image,
        program,
        dir,
        name,
        user: uid,
        limits,
    }
}

fn main() {
    // A hang-up, interrupt or terminate signal from here on ends the run
    // with its container and its request directory removed.
    interrupt::catch();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    let plan = plan(&arguments);
    let identity = match request::read_identity(&plan.dir) {
        Ok(identity) => identity,
        Err(reason) => misuse(&format!(
            "the request directory's {}: {reason}",
            request::REQUEST_FILE
        )),
    };
    if !scratch::holds_request(&plan.dir) {
        misuse(&format!(
            "--request-dir must be a directory directly inside the reader's scratch (an owner-only directory holding {})",
            scratch::MARK
        ));
    }
    let mut report = run::run(&plan, &identity);
    report.request_cleared = scratch::clear_request(&plan.dir);
    let mut text = report.render();
    text.push('\n');
    let mut out = std::io::stdout().lock();
    if out
        .write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .is_err()
    {
        std::process::exit(1);
    }
}
