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

use polis_topic_probe_runner::isolation::{self, Limits, Plan};
use polis_topic_probe_runner::{interrupt, request, run, scratch};
use std::io::Write;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: polis-topic-probe-runner --runtime <path> --image <image> --program <path in the image> --request-dir <dir> [--container-name <name>] [--cpus <n>] [--memory-bytes <n>] [--pids <n>] [--scratch-bytes <n>] [--time-limit-ms <n>] [--stderr-bytes <n>]";

fn misuse(what: &str) -> ! {
    eprintln!("polis-topic-probe-runner: {what}\n{USAGE}");
    std::process::exit(2)
}

/// A limit: decimal digits only, within its range ([`isolation::LIMIT_RANGES`]).
fn limit(flag: &str, text: &str, at: usize) -> u64 {
    let (_, least, most) = isolation::LIMIT_RANGES[at];
    match isolation::whole(text, least, most) {
        Some(n) => n,
        None => misuse(&format!(
            "{flag} takes a whole number in decimal digits, from {least} to {most}"
        )),
    }
}

fn request_dir(text: &str) -> PathBuf {
    let dir = match Path::new(text).canonicalize() {
        Ok(dir) if dir.is_dir() => dir,
        _ => misuse("--request-dir is not a directory"),
    };
    if !dir.to_str().is_some_and(isolation::source_fits) {
        misuse(
            "--request-dir must be an absolute path of letters, digits and . _ - / + only (the mount's syntax has separators)",
        );
    }
    dir
}

/// The plan from the command line. Only values go into the runtime's
/// command: each checked here (and again by [`Plan::check`]); no option of the
/// runtime's is taken from an argument.
fn plan(arguments: &[String]) -> Plan {
    let mut runtime = None;
    let mut image = None;
    let mut program = None;
    let mut dir = None;
    let mut name = None;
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
            "--container-name" => name = Some(value.clone()),
            "--cpus" => {
                limits.cpus_milli = isolation::cpus_milli(value)
                    .unwrap_or_else(|| misuse("--cpus takes a decimal such as 1 or 0.5, from 0.01 to 1024, at most three places"))
            }
            "--memory-bytes" => limits.memory_bytes = limit(flag, value, 1),
            "--pids" => limits.pids = limit(flag, value, 2),
            "--scratch-bytes" => limits.scratch_bytes = limit(flag, value, 3),
            "--time-limit-ms" => limits.time_limit_ms = limit(flag, value, 4),
            "--stderr-bytes" => limits.stderr_bytes = limit(flag, value, 5),
            _ => misuse(&format!("{flag} is not an argument")),
        }
    }
    let runtime = match runtime {
        Some(r) if r.is_absolute() && r.is_file() => r,
        _ => misuse("--runtime takes the absolute path of the container runtime's command"),
    };
    let image = match image {
        Some(i) if isolation::image_fits(&i) => i,
        _ => misuse(
            "--image takes an image already on this host, named with letters, digits and . _ - / : @, starting with a letter or digit (there is no default; nothing is pulled)",
        ),
    };
    let program = match program {
        Some(p) if isolation::program_fits(&p) => p,
        _ => misuse(
            "--program takes the program's absolute path inside the image, of letters, digits and . _ - / + only",
        ),
    };
    let Some(dir) = dir else {
        misuse("--request-dir is required")
    };
    let name = match name {
        Some(n) if isolation::name_fits(&n) => n,
        Some(_) => misuse(
            "--container-name takes letters, digits, '-', '_' and '.', at most 63, starting with a letter or digit, with at least one '-'",
        ),
        None => {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            format!("polis-topic-probe-{}-{nanos}", std::process::id())
        }
    };
    let plan = Plan {
        runtime,
        image,
        program,
        dir,
        name,
        limits,
    };
    if let Err(what) = plan.check() {
        misuse(&format!("the value for {what} does not fit"));
    }
    plan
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
