//! `polis-math-observer`: the whole-document observer as a program
//! (`polis_math_observer`'s notes).
//!
//! Off unless `POLIS_MATH_OBSERVER=1`: otherwise it says so on standard error
//! and exits 0 having opened no connection.
//!
//! Settings (environment): `POLIS_MATH_OBSERVER_DATABASE_URL` (the math
//! login's connection string), `POLIS_MATH_OBSERVER_TRANSPORT` (`tls`,
//! `local` or `loopback`, the math jobs' own transport rules), with `tls`
//! `POLIS_MATH_OBSERVER_CA_FILE` and `POLIS_MATH_OBSERVER_HOST_ALLOWLIST`
//! (comma separated), and optionally `POLIS_MATH_OBSERVER_PASSWORD_FILE`.
//!
//! Arguments: `--env <queue environment>`, `--math-env <math label>`,
//! `--conversations <zid,zid,...>`, `--pace-ms <ms>` (the wait after each
//! sample, with no connection open), `--rounds <n>` (passes over the list;
//! 0, the default, is no end).
//!
//! Standard output: one line per sample that is not a duplicate, and the
//! counters' line after each pass over the list. Standard error: why it did
//! not start. The CPU and memory limits are the caller's (the module notes of
//! `polis_math_observer` and its README say what to set).
use anyhow::{Context, Result, bail};
use polis_math_observer::{APPLICATION_NAME, Bounds, Observer, Settings, Timeouts, privileges};
use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::transport::Connector;
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

/// The switch.
const SWITCH: &str = "POLIS_MATH_OBSERVER";

struct Args {
    settings: Settings,
    conversations: Vec<i32>,
    pace: Duration,
    rounds: u64,
}

fn args() -> Result<Args> {
    let mut env = None;
    let mut math_env = None;
    let mut conversations = Vec::new();
    let mut pace = Duration::from_secs(1);
    let mut rounds = 0;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || it.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--env" => env = Some(value()?),
            "--math-env" => math_env = Some(value()?),
            "--conversations" => {
                for part in value()?.split(',').filter(|s| !s.is_empty()) {
                    conversations.push(
                        part.trim()
                            .parse::<i32>()
                            .context("--conversations: a zid")?,
                    );
                }
            }
            "--pace-ms" => pace = Duration::from_millis(value()?.parse().context("--pace-ms")?),
            "--rounds" => rounds = value()?.parse().context("--rounds")?,
            _ => bail!("unknown argument {arg}"),
        }
    }
    conversations.sort_unstable();
    conversations.dedup();
    if conversations.is_empty() {
        bail!("--conversations names no conversation");
    }
    Ok(Args {
        settings: Settings {
            env: env.context("--env is required")?,
            math_env: math_env.context("--math-env is required")?,
            bounds: Bounds::default(),
            timeouts: Timeouts::default(),
        },
        conversations,
        pace,
        rounds,
    })
}

fn connector() -> Result<Connector> {
    let dsn = std::env::var("POLIS_MATH_OBSERVER_DATABASE_URL")
        .context("POLIS_MATH_OBSERVER_DATABASE_URL is required")?;
    let transport = match std::env::var("POLIS_MATH_OBSERVER_TRANSPORT").as_deref() {
        Ok("tls") => TransportKind::Tls {
            ca_file: std::env::var("POLIS_MATH_OBSERVER_CA_FILE")
                .context("POLIS_MATH_OBSERVER_CA_FILE is required with tls")?
                .into(),
            host_allowlist: std::env::var("POLIS_MATH_OBSERVER_HOST_ALLOWLIST")
                .context("POLIS_MATH_OBSERVER_HOST_ALLOWLIST is required with tls")?
                .split(',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        Ok("local") => TransportKind::Local,
        Ok("loopback") => TransportKind::Loopback,
        _ => bail!("POLIS_MATH_OBSERVER_TRANSPORT must be tls, local or loopback"),
    };
    let password = std::env::var("POLIS_MATH_OBSERVER_PASSWORD_FILE")
        .ok()
        .map(std::path::PathBuf::from);
    Connector::from_parts(&dsn, &transport, password.as_deref(), APPLICATION_NAME)
}

/// Every session of the observer is read-only by default, with the
/// transaction's own bounds set again inside each sample.
const SESSION: &str = "-c default_transaction_read_only=on -c statement_timeout=5000 \
     -c lock_timeout=500 -c idle_in_transaction_session_timeout=10000";

fn connect(connector: &Connector) -> Result<postgres::Client> {
    let mut client = connector.connect_with_options(SESSION)?;
    client.set_io_timeout(Some(Duration::from_secs(60)));
    Ok(client)
}

fn print(out: &mut impl Write, line: &str) -> Result<()> {
    out.write_all(line.as_bytes())?;
    out.write_all(b"\n")?;
    out.flush()?;
    Ok(())
}

fn refuse(what: &str) -> ExitCode {
    let line = serde_json::json!({
        "event": "math_shadow_document_not_started",
        "version": polis_math_observer::VERSION,
        "reason": what,
    });
    eprintln!("{line}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    if std::env::var(SWITCH).as_deref() != Ok("1") {
        eprintln!("polis-math-observer: off ({SWITCH} is not 1); nothing read");
        return ExitCode::SUCCESS;
    }
    let args = match args() {
        Ok(args) => args,
        Err(e) => return refuse(&format!("arguments: {e}")),
    };
    let connector = match connector() {
        Ok(c) => c,
        Err(e) => return refuse(&format!("settings: {e}")),
    };
    // The login may read every atom, or nothing starts.
    match connect(&connector).and_then(|mut c| privileges::missing(&mut c)) {
        Ok(None) => {}
        Ok(Some(missing)) => return refuse(&format!("the login lacks {missing}")),
        Err(e) => return refuse(&format!("startup check failed: {}", e.root_cause())),
    }
    let mut observer = Observer::default();
    let stdout = std::io::stdout();
    let mut round = 0;
    loop {
        for &zid in &args.conversations {
            if let Some(line) = observer.observe(&args.settings, zid, || connect(&connector))
                && print(&mut stdout.lock(), &line).is_err()
            {
                return ExitCode::from(3);
            }
            std::thread::sleep(args.pace);
        }
        if print(&mut stdout.lock(), &observer.counters.line()).is_err() {
            return ExitCode::from(3);
        }
        round += 1;
        if args.rounds != 0 && round >= args.rounds {
            return ExitCode::SUCCESS;
        }
    }
}
