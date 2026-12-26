//! `polis-topic-probe-reader`: see README.md.

use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::transport::Connector;
use polis_topic_probe_reader::shared::{interrupt, scratch};
use polis_topic_probe_reader::{access, run};
use postgres::{Client, IsolationLevel, Transaction};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// The two connection strings, one per login, and their transport.
const QUEUE_URL: &str = "TOPIC_PROBE_QUEUE_DATABASE_URL";
const TEXT_URL: &str = "TOPIC_PROBE_TEXT_DATABASE_URL";
const QUEUE_PASSWORD_FILE: &str = "TOPIC_PROBE_QUEUE_PASSWORD_FILE";
const TEXT_PASSWORD_FILE: &str = "TOPIC_PROBE_TEXT_PASSWORD_FILE";
const TRANSPORT: &str = "TOPIC_PROBE_TRANSPORT";
const CA_FILE: &str = "TOPIC_PROBE_CA_FILE";
const HOST_ALLOWLIST: &str = "TOPIC_PROBE_HOST_ALLOWLIST";
/// The most comments a run may have for it to be read: the comparison
/// program's own default limit.
const MAX_COMMENTS_BOUND: usize = 5_000;
const APPLICATION: &str = "polis-topic-probe-reader/1";

const USAGE: &str = "usage: polis-topic-probe-reader --max-comments <1..5000> --env <env> \
    --out <new directory> --conversation <zid> [--conversation <zid>...] \
    [--embedding-model <name>...]";

/// Exit statuses: usage, a refusal before anything is read, a failure while
/// reading, a hang-up, interrupt or terminate signal.
const EXIT_USAGE: u8 = 2;
const EXIT_REFUSED: u8 = 3;
const EXIT_FAILED: u8 = 4;
const EXIT_INTERRUPTED: u8 = 5;

struct Args {
    max_comments: Option<usize>,
    env: Option<String>,
    out: Option<PathBuf>,
    conversations: Vec<i32>,
    models: Vec<String>,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        max_comments: None,
        env: None,
        out: None,
        conversations: Vec::new(),
        models: Vec::new(),
    };
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--max-comments" => {
                let n: usize = value()?
                    .parse()
                    .map_err(|_| "--max-comments is a whole number".to_owned())?;
                if !(1..=MAX_COMMENTS_BOUND).contains(&n) {
                    return Err(format!("--max-comments is 1 to {MAX_COMMENTS_BOUND}"));
                }
                a.max_comments = Some(n);
            }
            "--env" => a.env = Some(value()?),
            "--out" => a.out = Some(PathBuf::from(value()?)),
            "--conversation" => {
                let zid: i32 = value()?
                    .parse()
                    .map_err(|_| "--conversation is a conversation's zid".to_owned())?;
                if zid <= 0 {
                    return Err("--conversation is a conversation's zid".into());
                }
                if !a.conversations.contains(&zid) {
                    a.conversations.push(zid);
                }
            }
            "--embedding-model" => a.models.push(value()?),
            _ => return Err(format!("unknown argument {flag}")),
        }
    }
    Ok(a)
}

fn get(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// One login's connection, with the job daemon's transport rules.
fn connect(url: &str, password_file: &str) -> Result<Client, String> {
    let transport = match get(TRANSPORT).as_deref().unwrap_or("tls") {
        "tls" => TransportKind::Tls {
            ca_file: get(CA_FILE)
                .ok_or(format!("{TRANSPORT}=tls needs {CA_FILE}"))?
                .into(),
            host_allowlist: get(HOST_ALLOWLIST)
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        },
        "local" => TransportKind::Local,
        "loopback" => TransportKind::Loopback,
        _ => return Err(format!("{TRANSPORT} is tls, local or loopback")),
    };
    let dsn = get(url).ok_or(format!("{url} is required"))?;
    let password = get(password_file).map(PathBuf::from);
    Connector::from_parts(&dsn, &transport, password.as_deref(), APPLICATION)
        .and_then(|c| c.connect())
        .map_err(|e| format!("{url}: {e}"))
}

/// The run's one transaction on a connection: one snapshot, no writes.
fn open(client: &mut Client) -> Result<Transaction<'_>, postgres::Error> {
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()?;
    tx.batch_execute(
        "SET LOCAL statement_timeout = '120s'; SET LOCAL lock_timeout = '5s'; \
         SET LOCAL idle_in_transaction_session_timeout = '600s'; SET LOCAL TimeZone = 'UTC'",
    )?;
    Ok(tx)
}

fn line(v: &Value) {
    println!("{v}");
}

/// The scratch (`--out`), cleared when it goes out of scope, on every exit
/// path, unless its requests were handed over to the runner.
struct Scratch {
    path: PathBuf,
    handed_over: bool,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.handed_over {
            let _ = scratch::clear(&self.path);
        }
    }
}

fn interrupted() -> ExitCode {
    eprintln!("polis-topic-probe-reader: interrupted: the scratch directory is removed");
    ExitCode::from(EXIT_INTERRUPTED)
}

/// Writes a run's directory whole, or not at all: into a hidden directory
/// beside it, renamed once every file is written. The directories and files
/// are readable by the container's user (through its one mount); nobody
/// else can enter the scratch.
fn write_dir(out: &Path, name: &str, files: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let partial = out.join(format!(".{name}.partial"));
    scratch::make_dir(&partial, scratch::DIR_MODE)?;
    let result = (|| {
        scratch::make_dir(&partial.join("inputs"), scratch::DIR_MODE)?;
        for (path, bytes) in files {
            scratch::write_file(&partial.join(path), bytes, scratch::FILE_MODE)?;
        }
        std::fs::rename(&partial, out.join(name))
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&partial);
    }
    result
}

fn main() -> ExitCode {
    // A hang-up, interrupt or terminate signal from here on ends the run
    // with the scratch removed.
    interrupt::catch();
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("polis-topic-probe-reader: {e}\n{USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let Some(max_comments) = args.max_comments else {
        eprintln!(
            "polis-topic-probe-reader: off (no --max-comments): nothing read, nothing written"
        );
        return ExitCode::SUCCESS;
    };
    let (Some(env), Some(out)) = (args.env.clone(), args.out.clone()) else {
        eprintln!("polis-topic-probe-reader: --env and --out are required\n{USAGE}");
        return ExitCode::from(EXIT_USAGE);
    };
    if args.conversations.is_empty() {
        eprintln!("polis-topic-probe-reader: name at least one --conversation\n{USAGE}");
        return ExitCode::from(EXIT_USAGE);
    }
    let models: Vec<String> = if args.models.is_empty() {
        run::MODELS.iter().map(|m| (*m).to_owned()).collect()
    } else {
        args.models.clone()
    };
    if get(QUEUE_URL).is_some() && get(QUEUE_URL) == get(TEXT_URL) {
        eprintln!("polis-topic-probe-reader: {QUEUE_URL} and {TEXT_URL} must name two logins");
        return ExitCode::from(EXIT_REFUSED);
    }
    // The one scratch: owner-only, in a parent of the same user that nobody
    // else may write in, and cleared on every exit from here that hands no
    // request over.
    if let Err(refusal) = scratch::create(&out) {
        eprintln!(
            "polis-topic-probe-reader: {}: {}",
            out.display(),
            refusal.as_str()
        );
        return ExitCode::from(EXIT_USAGE);
    }
    let mut held = Scratch {
        path: out.clone(),
        handed_over: false,
    };
    let (mut queue_client, mut text_client) = match (
        connect(QUEUE_URL, QUEUE_PASSWORD_FILE),
        connect(TEXT_URL, TEXT_PASSWORD_FILE),
    ) {
        (Ok(q), Ok(t)) => (q, t),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("polis-topic-probe-reader: {e}");
            return ExitCode::from(EXIT_REFUSED);
        }
    };
    let (mut queue, mut text) = match (open(&mut queue_client), open(&mut text_client)) {
        (Ok(q), Ok(t)) => (q, t),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("polis-topic-probe-reader: a read-only transaction could not be opened: {e}");
            return ExitCode::from(EXIT_REFUSED);
        }
    };
    // The login check, before anything is read.
    if let Err(refusal) =
        access::check_queue(&mut queue).and_then(|()| access::check_text(&mut text))
    {
        eprintln!("polis-topic-probe-reader: refused: {refusal}");
        return ExitCode::from(EXIT_REFUSED);
    }
    if interrupt::raised() {
        return interrupted();
    }
    let selected = match run::select(&mut queue, &env, &args.conversations) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("polis-topic-probe-reader: the runs could not be selected: {e:#}");
            return ExitCode::from(EXIT_FAILED);
        }
    };
    let mut requests = 0usize;
    let mut reasons: BTreeMap<&'static str, usize> = BTreeMap::new();
    for selected_run in &selected {
        let result = run::read(
            &mut queue,
            &mut text,
            &env,
            selected_run,
            max_comments,
            &models,
        );
        let base = json!({
            "schema": "polis-topic-probe-reader.run/2",
            "env": env,
            "job_id": selected_run.job_id,
            "zid": selected_run.zid,
        });
        let mut record = base.clone();
        if interrupt::raised() {
            return interrupted();
        }
        match result {
            Err(e) => {
                eprintln!(
                    "polis-topic-probe-reader: run {}: {e:#}",
                    selected_run.job_id
                );
                return ExitCode::from(EXIT_FAILED);
            }
            Ok(Err(reason)) => {
                *reasons.entry(reason.as_str()).or_default() += 1;
                record["outcome"] = json!("not_compared");
                record["reason"] = json!(reason.as_str());
            }
            Ok(Ok(built)) => {
                if let Err(e) = write_dir(&out, &selected_run.job_id, &built.files) {
                    eprintln!("polis-topic-probe-reader: run {}: {e}", selected_run.job_id);
                    return ExitCode::from(EXIT_FAILED);
                }
                requests += 1;
                record["outcome"] = json!("request");
                record["attempt_id"] = json!(built.attempt_id);
                record["directory"] = json!(selected_run.job_id);
                record["texts_total"] = json!(built.texts_total);
                record["texts_bound"] = json!(built.texts_bound);
                record["texts_withheld"] = json!(built.texts_withheld);
                record["python_fell_back"] = json!(built.python_fell_back);
            }
        }
        line(&record);
    }
    if interrupt::raised() {
        return interrupted();
    }
    line(&json!({
        "schema": "polis-topic-probe-reader.summary/1",
        "env": env,
        "runs": selected.len(),
        "requests": requests,
        "not_compared": reasons,
    }));
    let _ = queue.rollback();
    let _ = text.rollback();
    // The requests are the runner's now: it clears each request directory,
    // and the scratch with the last. With none, the scratch goes now.
    held.handed_over = requests > 0;
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn the_bound_is_one_to_the_program_s_own_limit() {
        assert!(parsed(&["--max-comments", "0"]).is_err());
        assert!(parsed(&["--max-comments", "5001"]).is_err());
        assert!(parsed(&["--max-comments", "x"]).is_err());
        assert_eq!(
            parsed(&["--max-comments", "1000"]).map(|a| a.max_comments),
            Ok(Some(1000))
        );
        assert_eq!(parsed(&[]).map(|a| a.max_comments), Ok(None));
        assert!(parsed(&["--other"]).is_err());
        assert!(parsed(&["--conversation", "-3"]).is_err());
        assert_eq!(
            parsed(&[
                "--conversation",
                "7",
                "--conversation",
                "7",
                "--conversation",
                "9"
            ])
            .map(|a| a.conversations),
            Ok(vec![7, 9])
        );
    }
}
