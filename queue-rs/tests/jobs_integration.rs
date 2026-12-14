//! `polis-jobs` against a throwaway PostgreSQL 17 holding the repository's
//! migration chain: `jobs_base` is 000000–000022 (polis-queue/1, no foundation),
//! `jobs_v2` adds the repository's 000023 (polis-queue/2, the Delphi job
//! table; the contract a class-delphi daemon runs on, so the Delphi tests stay
//! on it) and `jobs_v3` adds 000024 (polis-queue/3, the large worker class).
//! Run with `--features jobs-integration` and
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port); see
//! the README. Each test copies a template database, runs real daemon
//! processes and the generated fixture child, and inspects committed state.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use postgres::{Client, NoTls};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "test";
const LOGIN: &str = "polis_jobs_test";
static TEMPLATE: Mutex<bool> = Mutex::new(false);

fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .expect("POLIS_JOBS_TEST_DATABASE_URL is required with --features jobs-integration")
}

fn url_for(db: &str, user: &str) -> String {
    let base = admin_url();
    let rest = base.split_once('@').map(|x| x.1).unwrap();
    let host = rest.split('/').next().unwrap();
    format!("postgresql://{user}@{host}/{db}")
}

fn port() -> String {
    let base = admin_url();
    let rest = base.split_once('@').map(|x| x.1).unwrap();
    rest.split('/')
        .next()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap()
        .to_owned()
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn exists(admin: &mut Client, db: &str) -> bool {
    admin
        .query_opt("SELECT 1 FROM pg_database WHERE datname=$1", &[&db])
        .unwrap()
        .is_some()
}

/// Build `jobs_base` (chain to 000022), `jobs_v2` (+ the repository's 000023)
/// and `jobs_v3` (+ the repository's 000024) once.
fn ensure_templates() {
    let mut done = TEMPLATE.lock().unwrap();
    if *done {
        return;
    }
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    if !exists(&mut admin, "jobs_v3") {
        for db in ["jobs_v3", "jobs_v2", "jobs_base"] {
            admin
                .batch_execute(&format!("DROP DATABASE IF EXISTS {db}"))
                .unwrap();
        }
        admin.batch_execute("CREATE DATABASE jobs_base").unwrap();
        let mut base = Client::connect(&url_for("jobs_base", "postgres"), NoTls).unwrap();
        let dir = root().join("../server/postgres/migrations");
        let mut chain: Vec<PathBuf> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "sql")
                    && p.file_name().unwrap().to_string_lossy().as_bytes()[0].is_ascii_digit()
                    && p.file_name().unwrap().to_string_lossy()[..6]
                        .parse::<u32>()
                        .is_ok_and(|n| n <= 24)
            })
            .collect();
        chain.sort();
        let numbers: Vec<u32> = chain
            .iter()
            .map(|p| {
                p.file_name().unwrap().to_string_lossy()[..6]
                    .parse()
                    .unwrap()
            })
            .collect();
        let expected: Vec<u32> = (0..=24).filter(|n| *n != 20).collect();
        assert_eq!(numbers, expected, "complete 000000-000024 chain required");
        // `jobs_base` stops before the foundation: it is the polis-queue/1
        // shape the "contract missing" start refusal is proven against.
        for (m, n) in chain.iter().zip(&numbers).filter(|(_, n)| **n <= 22) {
            base.batch_execute(&fs::read_to_string(m).unwrap())
                .unwrap_or_else(|e| panic!("{n:06}: {e}"));
        }
        base.batch_execute(
            "INSERT INTO conversations(zid,topic) VALUES(1,'fixture'),(2,'fixture two');",
        )
        .unwrap();
        drop(base);
        admin
            .batch_execute(&format!(
                "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN
               CREATE ROLE {LOGIN} LOGIN IN ROLE polis_queue_executor; END IF; END $$;"
            ))
            .unwrap();
        admin
            .batch_execute("CREATE DATABASE jobs_v2 TEMPLATE jobs_base")
            .unwrap();
        let mut v2 = Client::connect(&url_for("jobs_v2", "postgres"), NoTls).unwrap();
        v2.batch_execute(
            &fs::read_to_string(dir.join("000023_create_delphi_foundation.sql")).unwrap(),
        )
        .unwrap();
        drop(v2);
        admin
            .batch_execute("CREATE DATABASE jobs_v3 TEMPLATE jobs_v2")
            .unwrap();
        let mut v3 = Client::connect(&url_for("jobs_v3", "postgres"), NoTls).unwrap();
        v3.batch_execute(
            &fs::read_to_string(dir.join("000024_create_polis_queue_large_class.sql")).unwrap(),
        )
        .unwrap();
    }
    *done = true;
}

struct Db {
    name: String,
    sql: Client,
    scratch: PathBuf,
}

impl Db {
    fn new(template: &str) -> Self {
        ensure_templates();
        let name = format!("t_{}", Uuid::new_v4().simple());
        {
            let _guard = TEMPLATE.lock().unwrap();
            let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
            let mut tries = 0;
            // The template's last session may still be closing on the server.
            while let Err(e) =
                admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {template}"))
            {
                tries += 1;
                assert!(tries < 100, "{e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let sql = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        let scratch = std::env::temp_dir().join(format!("polis-jobs-it-{name}"));
        fs::create_dir_all(&scratch).unwrap();
        Db { name, sql, scratch }
    }

    fn executor(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// Enqueue through the one admission RPC, as the executor login.
    fn enqueue(
        &self,
        stage: &str,
        zid: i32,
        report: Option<&str>,
        config: Value,
        max_attempts: i32,
    ) -> (Uuid, String) {
        let (reply, job, scope) =
            self.admit(stage, zid, report, config, max_attempts, "fixture-image");
        assert_eq!(reply["outcome"], "enqueued", "{reply}");
        (job, scope)
    }

    /// The admission as `pd_enqueue` answers it: (reply, the job id asked
    /// for, the scope). A rebuild's admission carries `inputs.math_env` (the
    /// staged label) as the poller's does; `image` is the run's code image.
    fn admit(
        &self,
        stage: &str,
        zid: i32,
        report: Option<&str>,
        config: Value,
        max_attempts: i32,
        image: &str,
    ) -> (Value, Uuid, String) {
        let job = Uuid::new_v4();
        let run = Uuid::new_v4();
        let inputs = match stage {
            "math_rebuild" => json!({"math_env": "python-large", "requested_math_tick": null}),
            _ => json!({}),
        };
        let admission = json!({"schema":"polis-jobs.admission/1","zid":zid,"report_id":report,
            "config":config,"inputs":inputs});
        let bytes = serde_json::to_vec(&admission).unwrap();
        let uri = polis_queue_adapter::jobs::child::encode_admission(&bytes);
        // A rebuild's scope is `math:<label>:<zid>` (P-073 r2); the Delphi
        // scopes are the fixture's own.
        let scope = match stage {
            "math_rebuild" => format!("math:python-large:{zid}"),
            _ => format!("scope-{stage}-{zid}-{}", report.unwrap_or("-")),
        };
        let product = match stage {
            "delphi_narrative" => format!("delphi:narrative:{}", report.unwrap()),
            "math_rebuild" => format!("math:rebuild:{zid}"),
            _ => format!("delphi:full:{zid}:{}", report.unwrap_or("")),
        };
        let mut ex = self.executor();
        let mut tx = ex.transaction().unwrap();
        let reply: Value = tx
            .query_one(
                "SELECT pd_enqueue($1,$2,$3,'fixture-actor',$4,repeat('a',64),$5,$6,$7,$8,repeat('c',64),$14,0::smallint,$9,$10,$11,$12,$13)",
                &[&ENV, &zid, &product, &job.to_string(), &run, &job, &uri, &sha_hex(&bytes), &max_attempts, &stage, &report, &scope, &json!({}), &image],
            )
            .unwrap()
            .get(0);
        tx.commit().unwrap();
        (reply, job, scope)
    }

    /// The root job holding a scope's guard, if any.
    fn guard(&mut self, scope: &str) -> Option<Uuid> {
        self.sql
            .query_opt(
                "SELECT root_job_id FROM delphi_job_guards WHERE env=$1 AND scope_key=$2",
                &[&ENV, &scope],
            )
            .unwrap()
            .map(|r| r.get(0))
    }

    fn job(&mut self, job: Uuid) -> (String, i32, Option<String>) {
        let r = self
            .sql
            .query_one(
                "SELECT state,attempt_count,last_error_code FROM polis_queue_jobs WHERE env=$1 AND job_id=$2",
                &[&ENV, &job],
            )
            .unwrap();
        (r.get(0), r.get(1), r.get(2))
    }

    /// (attempt_id, owner_id, lease_epoch, outcome, error_code, exit confirmed)
    fn attempts(&mut self, job: Uuid) -> Vec<(Uuid, Uuid, i64, String, Option<String>, bool)> {
        self.sql
            .query(
                "SELECT attempt_id,owner_id,lease_epoch,outcome,error_code,process_exit_confirmed_at IS NOT NULL
                 FROM polis_queue_attempts WHERE env=$1 AND job_id=$2 ORDER BY lease_epoch",
                &[&ENV, &job],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
            .collect()
    }

    fn wait<F: FnMut(&mut Db) -> bool>(&mut self, what: &str, secs: u64, mut f: F) {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if f(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!(
            "timed out waiting for {what}; scratch {}",
            self.scratch.display()
        );
    }

    fn wait_state(&mut self, job: Uuid, state: &str, secs: u64) {
        self.wait(&format!("state {state}"), secs, |d| d.job(job).0 == state);
    }

    /// `pq_class_depth` as the executor: (queued, leased).
    fn depth(&self, class: &str) -> (i64, i64) {
        let d: Value = self
            .executor()
            .query_one("SELECT pq_class_depth($1,$2)", &[&ENV, &class])
            .unwrap()
            .get(0);
        (d["queued"].as_i64().unwrap(), d["leased"].as_i64().unwrap())
    }

    fn release(&self, scope: &str) -> bool {
        let mut ex = self.executor();
        let mut tx = ex.transaction().unwrap();
        let ok: bool = tx
            .query_one("SELECT pd_release_scope($1,$2)", &[&ENV, &scope])
            .unwrap()
            .get(0);
        tx.commit().unwrap();
        ok
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.scratch);
        if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
            let _ = admin.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
        }
    }
}

struct Daemon {
    child: Child,
    stderr: PathBuf,
    journal: PathBuf,
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_polis-jobs")
}

fn fixture_app() -> PathBuf {
    root().join("tests/fixtures/fake_delphi")
}

fn python() -> String {
    static P: OnceLock<String> = OnceLock::new();
    P.get_or_init(|| std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into()))
        .clone()
}

#[derive(Clone)]
struct Opts {
    name: &'static str,
    mode: &'static str,
    boot: String,
    journal: Option<PathBuf>,
    extra: Vec<(String, String)>,
}

impl Opts {
    fn new(name: &'static str, mode: &'static str) -> Self {
        Opts {
            name,
            mode,
            boot: format!("boot-{name}"),
            journal: None,
            extra: vec![],
        }
    }
    fn set(mut self, k: &str, v: impl Into<String>) -> Self {
        self.extra.push((k.into(), v.into()));
        self
    }
}

fn base_env(db: &Db, o: &Opts, journal: &Path) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = [
        ("POLIS_JOBS_ENABLED", "1".to_owned()),
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("QUEUE_ENV", ENV.into()),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
        ("POLIS_JOBS_LEASE_SECONDS", "10".into()),
        ("POLIS_JOBS_HEARTBEAT_SECONDS", "2".into()),
        ("POLIS_JOBS_POLL_SECONDS", "1".into()),
        ("POLIS_JOBS_REAP_SECONDS", "1".into()),
        ("POLIS_JOBS_READINESS_SECONDS", "1".into()),
        ("POLIS_JOBS_KILL_GRACE_SECONDS", "2".into()),
        ("POLIS_JOBS_SHUTDOWN_GRACE_SECONDS", "3".into()),
        ("POLIS_JOBS_LOG_BATCH_MS", "200".into()),
        ("POLIS_JOBS_JOURNAL_DIR", journal.display().to_string()),
        (
            "POLIS_JOBS_WORK_DIR",
            db.scratch.join("work").display().to_string(),
        ),
        ("POLIS_JOBS_BOOT_ID", o.boot.clone()),
        ("POLIS_JOBS_CONTAINER_ID", "fixture-host".into()),
        ("POLIS_JOBS_IDENTITY", o.name.into()),
        ("DELPHI_APP_PATH", fixture_app().display().to_string()),
        ("POLIS_JOBS_PYTHON", python()),
        ("FAKE_DELPHI_MODE", o.mode.into()),
        (
            "FAKE_DELPHI_RUNS",
            db.scratch.join("runs.txt").display().to_string(),
        ),
        (
            "FAKE_DELPHI_PIDS",
            db.scratch
                .join(format!("pids-{}.txt", o.name))
                .display()
                .to_string(),
        ),
        ("ANTHROPIC_MODEL", "fixture-model".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    v.extend(o.extra.iter().cloned());
    v
}

fn start(db: &Db, o: Opts) -> Daemon {
    let journal = o
        .journal
        .clone()
        .unwrap_or_else(|| db.scratch.join(format!("journal-{}", o.name)));
    let stderr = db
        .scratch
        .join(format!("stderr-{}-{}.log", o.name, Uuid::new_v4().simple()));
    let mut cmd = Command::new(bin());
    cmd.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(base_env(db, &o, &journal))
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr).unwrap());
    Daemon {
        child: cmd.spawn().unwrap(),
        stderr,
        journal,
    }
}

impl Daemon {
    fn log(&self) -> String {
        fs::read_to_string(&self.stderr).unwrap_or_default()
    }
    fn transitions(&self) -> Vec<Value> {
        self.log()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["schema"] == "polis_jobs.transition/1")
            .collect()
    }
    fn signal(&self, sig: i32) {
        unsafe {
            libc::kill(self.child.id() as i32, sig);
        }
    }
    fn wait_exit(&mut self, secs: u64) -> Option<i32> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if let Ok(Some(s)) = self.child.try_wait() {
                return s.code();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }
    fn stop(mut self) -> Option<i32> {
        self.signal(libc::SIGTERM);
        let code = self.wait_exit(20);
        if code.is_none() {
            let _ = self.child.kill();
        }
        code
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn group_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn pids(db: &Db, name: &str) -> Vec<i32> {
    fs::read_to_string(db.scratch.join(format!("pids-{name}.txt")))
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|s| s.parse().ok())
        .filter(|p| *p > 0)
        .collect()
}

fn runs(db: &Db) -> Vec<String> {
    fs::read_to_string(db.scratch.join("runs.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn kill_tree(child_pid: i32) {
    // Stands in for the namespace teardown that kills a PID-1 daemon's children.
    unsafe {
        libc::kill(-child_pid, libc::SIGKILL);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && unsafe { libc::kill(-child_pid, 0) } == 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Journal entries (the `.lock` file and temp files are not entries).
fn journal_entries(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".json"))
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                .count()
        })
        .unwrap_or(0)
}

fn full() -> Value {
    json!({"include_moderation": false})
}

/// The typed math config a rebuild's admission carries (P-073 r2).
fn math() -> Value {
    json!({"staged_label": "python-large", "target_label": "python", "need_bytes": 850_000_000u64,
        "input_through_ms": 1_790_000_000_000i64, "binding": "0000000000000000",
        "source_commit": "0123456789abcdef0123456789abcdef01234567"})
}

/// Wait for a transition of this job to `to`.
fn wait_transition(d: &Daemon, job: Uuid, to: &str, secs: u64) -> Value {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(t) = d
            .transitions()
            .into_iter()
            .find(|t| t["job_id"] == job.to_string() && t["to"] == to)
        {
            return t;
        }
        assert!(
            Instant::now() < deadline,
            "no transition to {to} for {job}:\n{}",
            d.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------------------

#[test]
fn happy_path_claims_heartbeats_and_finalizes_with_the_manifest_row() {
    let mut db = Db::new("jobs_v2");
    let (job, scope) = db.enqueue("delphi_full_pipeline", 1, Some("r1"), full(), 3);
    let d = start(
        &db,
        Opts::new("happy", "success")
            .set("FAKE_DELPHI_LONG", "1")
            .set("POLIS_JOBS_LOG_MAX_LINES", "13"),
    );
    db.wait_state(job, "succeeded", 60);
    let a = db.attempts(job);
    assert_eq!(a.len(), 1);
    assert!(a[0].5, "exit proof recorded");
    let attempt = a[0].0;
    let rows = db
        .sql
        .query(
            "SELECT seq,stream,line,octet_length(line) FROM polis_queue_logs WHERE env=$1 AND attempt_id=$2 ORDER BY seq",
            &[&ENV, &attempt],
        )
        .unwrap();
    let streams: Vec<String> = rows.iter().map(|r| r.get(1)).collect();
    let lines: Vec<String> = rows.iter().map(|r| r.get(2)).collect();
    assert!(lines.iter().any(|l| *l == format!("DELPHI_JOB_ID={job}")));
    assert!(lines.iter().any(|l| l == "queue_dsn_visible=False"));
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("argv=--zid=1 ") && l.contains("--rid=r1"))
    );
    assert_eq!(streams.iter().filter(|s| *s == "truncated").count(), 1);
    assert_eq!(streams.iter().filter(|s| *s == "manifest").count(), 1);
    assert!(rows.iter().all(|r| r.get::<_, i32>(3) <= 1_048_576));
    assert!(
        rows.iter().any(|r| r.get::<_, i32>(3) == 1_048_576),
        "long line split at 1 MiB"
    );
    let manifest: String = rows
        .iter()
        .find(|r| r.get::<_, String>(1) == "manifest")
        .unwrap()
        .get(2);
    let digest: Vec<u8> = db
        .sql
        .query_one(
            "SELECT output_manifest_digest FROM delphi_jobs WHERE job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        sha_hex(manifest.as_bytes()),
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert!(
        manifest.ends_with('\n'),
        "exact canonical bytes, not reserialized"
    );
    // Readiness and transition lines.
    std::thread::sleep(Duration::from_millis(1500));
    let log = d.log();
    let ready: Vec<_> = log
        .lines()
        .filter_map(polis_queue_adapter::jobs::readiness::parse_readiness)
        .collect();
    assert!(!ready.is_empty());
    assert_eq!(ready.last().unwrap().2["finalized_total"], 1);
    assert_eq!(ready.last().unwrap().2["contract"], "polis-queue/2");
    assert!(
        d.transitions()
            .iter()
            .any(|t| t["to"] == "succeeded" && t["job_id"] == job.to_string())
    );
    assert!(db.release(&scope), "terminal root with exit proof releases");
    let journal = d.journal.clone();
    assert_eq!(d.stop(), Some(0));
    db.wait("journal empty", 10, |_| journal_entries(&journal) == 0);
}

#[test]
fn finalize_refuses_without_exit_proof_or_manifest_row_and_cancel_needs_confirm() {
    let db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("r2"), full(), 3);
    let mut ex = db.executor();
    let owner = Uuid::new_v4();
    let attempt = Uuid::new_v4();
    let claim: Value = ex
        .query_one(
            "SELECT pq_claim($1,0::smallint,$2,$3,60,'delphi')",
            &[&ENV, &owner, &attempt],
        )
        .unwrap()
        .get(0);
    assert_eq!(claim["outcome"], "owned");
    let epoch: i64 = claim["lease_epoch"].as_str().unwrap().parse().unwrap();
    let sha = "f".repeat(64);
    let err = ex
        .query_one(
            "SELECT pq_finalize($1,$2,$3,$4,$5,'file:///m.json',$6)",
            &[&ENV, &job, &owner, &attempt, &epoch, &sha],
        )
        .unwrap_err();
    assert!(
        err.as_db_error()
            .unwrap()
            .message()
            .contains("process exit proof required")
    );
    let c: Value = ex
        .query_one(
            "SELECT pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL,true)",
            &[&ENV, &job, &owner, &attempt, &epoch],
        )
        .unwrap()
        .get(0);
    assert_eq!(c["outcome"], "exit_confirmed");
    let f: Value = ex
        .query_one(
            "SELECT pq_finalize($1,$2,$3,$4,$5,'file:///m.json',$6)",
            &[&ENV, &job, &owner, &attempt, &epoch, &sha],
        )
        .unwrap()
        .get(0);
    assert_eq!(f["outcome"], "invalid_output", "no manifest row");

    // Cancel: the scope cannot be released until the original owner confirms exit.
    let (job2, scope2) = db.enqueue("delphi_full_pipeline", 2, Some("r3"), full(), 3);
    let owner2 = Uuid::new_v4();
    let attempt2 = Uuid::new_v4();
    let c2: Value = ex
        .query_one(
            "SELECT pq_claim($1,0::smallint,$2,$3,60,'delphi')",
            &[&ENV, &owner2, &attempt2],
        )
        .unwrap()
        .get(0);
    assert_eq!(c2["job_id"], job2.to_string());
    let epoch2: i64 = c2["lease_epoch"].as_str().unwrap().parse().unwrap();
    let mgmt: i64 = c2["mgmt_version"].as_str().unwrap().parse().unwrap();
    let cancelled: Value = ex
        .query_one("SELECT pq_cancel($1,$2,$3)", &[&ENV, &job2, &mgmt])
        .unwrap()
        .get(0);
    assert_eq!(cancelled["outcome"], "cancelled");
    assert!(!db.release(&scope2), "cancelled but exit unconfirmed");
    let view: Value = ex
        .query_one("SELECT pd_job_view($1,$2)", &[&ENV, &job2])
        .unwrap()
        .get(0);
    assert!(view["owner_id"].is_null());
    assert_eq!(view["last_attempt"]["owner_id"], owner2.to_string());
    assert_eq!(view["last_attempt"]["lease_epoch"], epoch2.to_string());
    let hb: Value = ex
        .query_one(
            "SELECT pq_heartbeat($1,$2,$3,$4,$5,60)",
            &[&ENV, &job2, &owner2, &attempt2, &epoch2],
        )
        .unwrap()
        .get(0);
    assert_eq!(hb["outcome"], "fenced");
    let c: Value = ex
        .query_one(
            "SELECT pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL,true)",
            &[&ENV, &job2, &owner2, &attempt2, &epoch2],
        )
        .unwrap()
        .get(0);
    assert_eq!(c["outcome"], "exit_confirmed");
    assert!(
        db.release(&scope2),
        "released after the original owner's confirm_exit"
    );

    // Restart-journal semantics within the lease: pq_fail(..., true) → retry_wait.
    let (job3, _) = db.enqueue("delphi_full_pipeline", 1, Some("r4"), full(), 3);
    let owner3 = Uuid::new_v4();
    let attempt3 = Uuid::new_v4();
    let c3: Value = ex
        .query_one(
            "SELECT pq_claim($1,0::smallint,$2,$3,60,'delphi')",
            &[&ENV, &owner3, &attempt3],
        )
        .unwrap()
        .get(0);
    assert_eq!(c3["job_id"], job3.to_string());
    let epoch3: i64 = c3["lease_epoch"].as_str().unwrap().parse().unwrap();
    let r: Value = ex
        .query_one(
            "SELECT pq_fail($1,$2,$3,$4,$5,false,'daemon_restarted',true)",
            &[&ENV, &job3, &owner3, &attempt3, &epoch3],
        )
        .unwrap()
        .get(0);
    assert_eq!(r["outcome"], "retry_wait");
}

#[test]
fn cancel_fences_the_heartbeat_kills_the_group_and_confirms_exit() {
    let mut db = Db::new("jobs_v2");
    let (job, scope) = db.enqueue("delphi_full_pipeline", 1, Some("c1"), full(), 3);
    let d = start(&db, Opts::new("cancel", "sleep"));
    db.wait("child pids", 60, |d| pids(d, "cancel").len() == 2);
    let p = pids(&db, "cancel");
    let mgmt: Value = db
        .executor()
        .query_one("SELECT pq_job_status($1,$2)", &[&ENV, &job])
        .unwrap()
        .get(0);
    let mgmt: i64 = mgmt["mgmt_version"].as_str().unwrap().parse().unwrap();
    let r: Value = db
        .executor()
        .query_one("SELECT pq_cancel($1,$2,$3)", &[&ENV, &job, &mgmt])
        .unwrap()
        .get(0);
    assert_eq!(r["outcome"], "cancelled");
    let cancelled_at = Instant::now();
    db.wait("exit confirmed", 30, |d| d.attempts(job)[0].5);
    // heartbeat period 2 s + kill grace 2 s
    assert!(cancelled_at.elapsed() < Duration::from_secs(12));
    assert!(
        p.iter().all(|pid| !group_alive(*pid)),
        "child and grandchild gone"
    );
    assert_eq!(db.job(job).0, "cancelled");
    // The transition line follows the final RPC (after the heartbeat stops).
    let deadline = Instant::now() + Duration::from_secs(10);
    while !d
        .transitions()
        .iter()
        .any(|t| t["to"] == "exit_confirmed:cancelled" && t["reason"] == "cancelled")
    {
        assert!(Instant::now() < deadline, "{}", d.log());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(db.release(&scope));
    assert_eq!(d.stop(), Some(0));
}

#[test]
fn stalled_daemon_is_parked_unconfirmed_then_fenced_confirms_and_the_retry_runs_once() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("s1"), full(), 3);
    let a = start(&db, Opts::new("stall-a", "sleep_first"));
    db.wait("child pids", 60, |d| pids(d, "stall-a").len() == 2);
    let child_pids = pids(&db, "stall-a");
    a.signal(libc::SIGSTOP);
    let b = start(&db, Opts::new("stall-b", "sleep_first"));
    db.wait("expiry parks exit_unconfirmed", 40, |d| {
        d.job(job).2.as_deref() == Some("exit_unconfirmed")
    });
    // B cannot claim while the attempt's exit is unconfirmed.
    std::thread::sleep(Duration::from_secs(4));
    let (state, count, _) = db.job(job);
    assert_eq!((state.as_str(), count), ("parked", 1));
    assert_eq!(db.attempts(job).len(), 1);
    a.signal(libc::SIGCONT);
    db.wait("stalled owner confirms", 40, |d| d.attempts(job)[0].5);
    assert!(child_pids.iter().all(|p| !group_alive(*p)));
    db.wait_state(job, "succeeded", 60);
    let att = db.attempts(job);
    assert_eq!(att.len(), 2);
    assert!(att[1].2 > att[0].2, "higher epoch");
    assert_eq!(att[1].3, "succeeded");
    assert_eq!(runs(&db).len(), 2);
    // The stalled owner's late finalize is fenced.
    let (attempt, owner, epoch) = (att[0].0, att[0].1, att[0].2);
    let late: Value = db
        .executor()
        .query_one(
            "SELECT pq_finalize($1,$2,$3,$4,$5,'file:///late.json',$6)",
            &[&ENV, &job, &owner, &attempt, &epoch, &"e".repeat(64)],
        )
        .unwrap()
        .get(0);
    assert_eq!(late["outcome"], "fenced");
    assert!(a.transitions().iter().any(|t| {
        t["to"]
            .as_str()
            .is_some_and(|s| s.starts_with("exit_confirmed"))
    }));
    assert!(b.log().contains("exit_unconfirmed"));
    let _ = (a.stop(), b.stop());
}

fn journal_restart(after_lease: bool) {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("j1"), full(), 3);
    let journal = db.scratch.join("journal-shared");
    let mut first = Opts::new("jr-a", "sleep");
    first.journal = Some(journal.clone());
    let a = start(&db, first);
    db.wait("child pids", 60, |d| pids(d, "jr-a").len() == 2);
    let leader = pids(&db, "jr-a")[0];
    assert_eq!(
        journal_entries(&journal),
        1,
        "journaled before the child ran"
    );
    a.signal(libc::SIGKILL);
    drop(a);
    kill_tree(leader);
    if after_lease {
        std::thread::sleep(Duration::from_secs(12));
    }
    let mut second = Opts::new("jr-b", "success");
    second.journal = Some(journal.clone());
    second.boot = "boot-after-restart".into();
    let b = start(&db, second);
    db.wait_state(job, "succeeded", 90);
    let att = db.attempts(job);
    assert_eq!(att.len(), 2);
    assert!(att[0].5, "the journaled attempt carries exit proof");
    let expected = if after_lease {
        "daemon_restarted:fenced"
    } else {
        "daemon_restarted:retry_wait"
    };
    assert!(
        b.transitions().iter().any(|t| t["reason"] == expected),
        "missing {expected}: {}",
        b.log()
    );
    // The entry is deleted once the final RPC has returned.
    db.wait("journal empty", 10, |_| journal_entries(&journal) == 0);
    let _ = b.stop();
}

#[test]
fn restart_journal_within_the_lease_gives_retry_wait() {
    journal_restart(false);
}

#[test]
fn restart_journal_after_the_lease_gives_fenced_with_proof() {
    journal_restart(true);
}

/// The journal's files as a restored snapshot of its volume would hold them
/// (the entry and the `.host` binding; never the lock, never a temp file).
fn copy_journal(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for item in fs::read_dir(from).unwrap().flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name == ".lock" || name.ends_with(".tmp") || name.starts_with(".probe-") {
            continue;
        }
        fs::copy(item.path(), to.join(&name)).unwrap();
    }
}

#[test]
fn a_cloned_host_identity_never_confirms_a_live_attempt_and_confirms_once_its_lease_expires() {
    // A bound journal restored on a second machine whose host identity file
    // is a copy of the first's (a snapshot, a template-baked machine id): the
    // binding passes and the boot differs, but the original is still alive.
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("h1"), full(), 3);
    let host = db.scratch.join("machine-id");
    fs::write(&host, "the-same-machine-id\n").unwrap();
    let original = db.scratch.join("journal-original");
    let mut first = Opts::new("clone-a", "sleep")
        .set("POLIS_JOBS_JOURNAL_HOST_FILE", host.display().to_string());
    first.journal = Some(original.clone());
    let a = start(&db, first);
    db.wait("child pids", 60, |d| pids(d, "clone-a").len() == 2);
    let leader = pids(&db, "clone-a")[0];
    let copy = db.scratch.join("journal-copy");
    copy_journal(&original, &copy);
    assert_eq!(journal_entries(&copy), 1);
    let mut second = Opts::new("clone-b", "success")
        .set("POLIS_JOBS_JOURNAL_HOST_FILE", host.display().to_string());
    second.journal = Some(copy.clone());
    second.boot = "boot-on-the-copy".into();
    let b = start(&db, second);
    // Longer than one lease (10 s) while the original keeps heartbeating.
    std::thread::sleep(Duration::from_secs(14));
    assert!(
        !db.attempts(job)[0].5,
        "a live attempt's exit is never confirmed from a copy: {}",
        b.log()
    );
    assert_eq!(db.job(job).0, "running");
    assert!(group_alive(leader), "the original's child still runs");
    assert_eq!(journal_entries(&copy), 1, "the copy keeps its entry");
    assert!(
        b.log().contains("\"reason\":\"another_boot_lease_live\""),
        "{}",
        b.log()
    );
    // The original stops; once its lease has expired by database time the
    // copy confirms the exit, and the retry runs there.
    a.signal(libc::SIGKILL);
    drop(a);
    kill_tree(leader);
    db.wait_state(job, "succeeded", 90);
    let att = db.attempts(job);
    assert_eq!(att.len(), 2);
    assert!(att[0].5, "the journaled attempt carries exit proof");
    assert!(
        b.log()
            .contains("\"reason\":\"another_boot_lease_expired\""),
        "{}",
        b.log()
    );
    db.wait("journal empty", 10, |_| journal_entries(&copy) == 0);
    let _ = b.stop();
}

#[test]
fn poison_after_max_attempts() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("p1"), full(), 3);
    let d = start(&db, Opts::new("poison", "exit:1"));
    db.wait_state(job, "dead", 120);
    let (_, count, code) = db.job(job);
    assert_eq!(count, 3);
    assert_eq!(code.as_deref(), Some("stage_failed:1"));
    assert!(
        db.attempts(job)
            .iter()
            .all(|a| a.5 && a.4.as_deref() == Some("stage_failed:1"))
    );
    std::thread::sleep(Duration::from_secs(2));
    assert!(d.transitions().iter().any(|t| t["to"] == "poison"));
    assert_eq!(runs(&db).len(), 3, "a dead job is never claimed again");
    let _ = d.stop();
}

#[test]
fn manifest_missing_and_exit_codes_map_to_fail() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("m1"), full(), 1);
    let d = start(&db, Opts::new("nomanifest", "no_manifest"));
    db.wait_state(job, "dead", 60);
    assert_eq!(db.job(job).2.as_deref(), Some("manifest_invalid"));
    let _ = d.stop();
    let (job, _) = db.enqueue("delphi_full_pipeline", 2, Some("m2"), full(), 1);
    let d = start(&db, Opts::new("exit4", "exit:4"));
    db.wait_state(job, "dead", 60);
    assert_eq!(db.job(job).2.as_deref(), Some("stage_failed:math_export"));
    let _ = d.stop();
}

#[test]
fn sigterm_mid_job_interrupts_then_the_next_daemon_retries() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("t1"), full(), 3);
    let mut a = start(&db, Opts::new("term-a", "sleep"));
    db.wait("child pids", 60, |d| pids(d, "term-a").len() == 2);
    let p = pids(&db, "term-a");
    a.signal(libc::SIGTERM);
    assert_eq!(a.wait_exit(30), Some(0));
    assert!(p.iter().all(|pid| !group_alive(*pid)));
    let att = db.attempts(job);
    assert_eq!(att[0].4.as_deref(), Some("interrupted_by_shutdown"));
    assert!(att[0].5);
    assert_eq!(db.job(job).0, "retry_wait");
    assert_eq!(journal_entries(&a.journal), 0);
    let b = start(&db, Opts::new("term-b", "success"));
    db.wait_state(job, "succeeded", 60);
    assert_eq!(db.job(job).1, 2);
    let _ = b.stop();
}

#[test]
fn start_refusals_disabled_config_and_contract() {
    let db = Db::new("jobs_base");
    let run = |env: &[(&str, String)]| {
        let mut cmd = Command::new(bin());
        cmd.env_clear().stderr(Stdio::piped()).stdout(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut c = cmd.spawn().unwrap();
        let start = Instant::now();
        loop {
            if let Some(s) = c.try_wait().unwrap() {
                let mut err = String::new();
                c.stderr.take().unwrap().read_to_string(&mut err).unwrap();
                return (s.code(), err);
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "daemon did not exit"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let journal = db.scratch.join("j").display().to_string();
    // Disabled: exit 0 immediately whatever else is set.
    assert_eq!(run(&[("QUEUE_DATABASE_URL", "x".into())]).0, Some(0));
    assert_eq!(run(&[("POLIS_JOBS_ENABLED", "true".into())]).0, Some(0));
    let on = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
        let mut v = vec![
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_JOURNAL_DIR", journal.clone()),
        ];
        v.extend(extra.iter().cloned());
        v
    };
    // A Unix socket without the explicit local setting is refused (tls default needs a CA).
    let (code, err) = run(&on(&[("QUEUE_DATABASE_URL", "host=/tmp user=x".into())]));
    assert_eq!(code, Some(2), "{err}");
    let (code, err) = run(&on(&[
        ("QUEUE_DATABASE_URL", "host=/tmp user=x".into()),
        ("POLIS_JOBS_TRANSPORT", "tls".into()),
        ("POLIS_JOBS_CA_FILE", "/nonexistent".into()),
        ("POLIS_JOBS_HOST_ALLOWLIST", "db".into()),
    ]));
    assert_eq!(code, Some(2), "{err}");
    // TLS is required for a non-loopback host.
    let (code, err) = run(&on(&[
        (
            "QUEUE_DATABASE_URL",
            "postgresql://x@10.0.0.5:5432/d".into(),
        ),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
    ]));
    assert_eq!(code, Some(2), "{err}");
    // Heartbeat ≥ lease/3.
    let (code, _) = run(&on(&[
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
        ("POLIS_JOBS_LEASE_SECONDS", "30".into()),
        ("POLIS_JOBS_HEARTBEAT_SECONDS", "10".into()),
    ]));
    assert_eq!(code, Some(2));
    // An unwritable journal refuses to start.
    let (code, _) = run(&[
        ("POLIS_JOBS_ENABLED", "1".into()),
        ("QUEUE_ENV", ENV.into()),
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
        ("POLIS_JOBS_JOURNAL_DIR", "/proc/forbidden/journal".into()),
    ]);
    assert_eq!(code, Some(2));
    // 000019 without 000023: the contract is missing → exit 3.
    let (code, err) = run(&on(&[
        ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
        ("POLIS_JOBS_TRANSPORT", "loopback".into()),
    ]));
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("contract missing"));
}

#[test]
fn narrative_intent_commits_before_the_ack_and_release_waits_for_completion() {
    let mut db = Db::new("jobs_v2");
    let (job, scope) = db.enqueue(
        "delphi_narrative",
        1,
        Some("n1"),
        json!({"model": "fixture-model"}),
        3,
    );
    let mark = db.scratch.join("acked.mark");
    let d = start(
        &db,
        Opts::new("narr", "intent_submit")
            .set("FAKE_DELPHI_MARK", mark.display().to_string())
            .set("FAKE_DELPHI_HOLD", "3"),
    );
    db.wait("first attempt", 60, |d| !d.attempts(job).is_empty());
    let attempt = db.attempts(job)[0].0;
    let ack = db
        .scratch
        .join("work")
        .join(attempt.to_string())
        .join("provider_intent.ack");
    db.wait("ack file", 60, |_| ack.exists());
    // The ack exists only after the intent RPC committed: the row is visible now.
    let state: String = db
        .sql
        .query_one(
            "SELECT state FROM delphi_provider_requests WHERE job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(state, "intent");
    let ackv: Value = serde_json::from_slice(&fs::read(&ack).unwrap()).unwrap();
    assert_eq!(ackv["schema"], "polis-jobs.provider-intent-ack/1");
    let intent = fs::read(ack.with_file_name("provider_intent.json")).unwrap();
    assert_eq!(ackv["intent_sha256"], sha_hex(&intent));
    let rid: Uuid = ackv["request_id"].as_str().unwrap().parse().unwrap();
    let digest: Vec<u8> = db
        .sql
        .query_one(
            "SELECT request_digest FROM delphi_provider_requests WHERE request_id=$1",
            &[&rid],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>(),
        sha_hex(&intent)
    );
    assert!(!db.release(&scope), "open intent refuses release");
    db.wait("parked awaiting provider", 60, |d| {
        let j = d.job(job);
        j.0 == "parked" && j.2.as_deref() == Some("awaiting_provider")
    });
    let st: String = db
        .sql
        .query_one(
            "SELECT state FROM delphi_provider_requests WHERE request_id=$1",
            &[&rid],
        )
        .unwrap()
        .get(0);
    assert!(st == "submitted" || st == "completed");
    assert!(!db.release(&scope), "submitted request refuses release");
    db.wait_state(job, "succeeded", 90);
    let st: String = db
        .sql
        .query_one(
            "SELECT state FROM delphi_provider_requests WHERE request_id=$1",
            &[&rid],
        )
        .unwrap()
        .get(0);
    assert_eq!(st, "completed");
    let r = runs(&db);
    assert!(
        r.iter().any(|l| l.contains(" 801 submit "))
            && r.iter().any(|l| l.contains(" 803 recheck "))
    );
    assert_eq!(
        db.attempts(job).len(),
        2,
        "submit then recheck, same logical job"
    );
    assert!(db.release(&scope), "released after submitted → completed");
    let _ = d.stop();
}

#[test]
fn intent_acknowledged_then_crash_records_submission_unknown_and_parks() {
    let mut db = Db::new("jobs_v2");
    let (job, scope) = db.enqueue(
        "delphi_narrative",
        1,
        Some("n2"),
        json!({"model": "fixture-model"}),
        3,
    );
    let d = start(&db, Opts::new("crash", "intent_crash"));
    db.wait("parked provider_unresolved", 60, |d| {
        d.job(job).2.as_deref() == Some("provider_unresolved")
    });
    let st: String = db
        .sql
        .query_one(
            "SELECT state FROM delphi_provider_requests WHERE job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(st, "submission_unknown");
    assert_eq!(db.job(job).0, "parked");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(db.attempts(job).len(), 1, "no blind resubmission");
    assert!(!db.release(&scope));
    let _ = d.stop();
}

#[test]
fn two_daemons_run_one_job_exactly_once() {
    let mut db = Db::new("jobs_v2");
    let a = start(&db, Opts::new("par-a", "sleep_then_success"));
    let b = start(&db, Opts::new("par-b", "sleep_then_success"));
    std::thread::sleep(Duration::from_secs(2));
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("x1"), full(), 3);
    db.wait_state(job, "succeeded", 60);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(runs(&db).len(), 1);
    assert_eq!(db.attempts(job).len(), 1);
    let _ = (a.stop(), b.stop());
}

#[test]
fn killed_daemon_blocks_the_other_until_its_restart_confirms_then_retry_runs_once() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("k1"), full(), 3);
    let journal = db.scratch.join("journal-a");
    let mut oa = Opts::new("kill-a", "parity");
    oa.journal = Some(journal.clone());
    let a = start(&db, oa.clone());
    db.wait("a running", 60, |d| !pids(d, "kill-a").is_empty());
    let b = start(
        &db,
        Opts::new("kill-b", "parity").set("FAKE_DELPHI_SLEEP", "1"),
    );
    let leader = pids(&db, "kill-a")[0];
    // Let the first attempt's opening lines reach polis_queue_logs (batch interval).
    db.wait("first attempt logged", 20, |d| {
        d.sql
            .query_one(
                "SELECT count(*) FROM polis_queue_logs l JOIN polis_queue_attempts a USING (env,attempt_id) WHERE a.job_id=$1",
                &[&job],
            )
            .unwrap()
            .get::<_, i64>(0)
            > 0
    });
    a.signal(libc::SIGKILL);
    drop(a);
    kill_tree(leader);
    db.wait("parked unconfirmed", 40, |d| {
        d.job(job).2.as_deref() == Some("exit_unconfirmed")
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(db.attempts(job).len(), 1, "the other daemon cannot claim");
    let mut restart = oa;
    restart.boot = "boot-kill-a-restarted".into();
    restart.name = "kill-a2";
    let a2 = start(&db, restart.set("FAKE_DELPHI_SLEEP", "1"));
    db.wait_state(job, "succeeded", 90);
    let att = db.attempts(job);
    assert_eq!(att.len(), 2);
    assert!(att[0].5);
    assert_eq!(runs(&db).len(), 2, "the retry ran once");
    let n: i64 = db
        .sql
        .query_one(
            "SELECT count(*) FROM delphi_provider_requests WHERE job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(n, 1, "exactly one provider intent");
    let st: String = db
        .sql
        .query_one(
            "SELECT state FROM delphi_provider_requests WHERE job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(st, "completed");
    let logged: i64 = db
        .sql
        .query_one(
            "SELECT count(DISTINCT attempt_id) FROM polis_queue_logs l JOIN polis_queue_attempts a USING (env,attempt_id) WHERE a.job_id=$1",
            &[&job],
        )
        .unwrap()
        .get(0);
    assert_eq!(logged, 2, "the logs show both attempts");
    let _ = (a2.stop(), b.stop());
}

/// Run the binary to exit with this environment only; (exit code, stderr).
fn run_to_exit(env: &[(&str, String)]) -> (Option<i32>, String) {
    let mut cmd = Command::new(bin());
    cmd.env_clear().stderr(Stdio::piped()).stdout(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut c = cmd.spawn().unwrap();
    let start = Instant::now();
    loop {
        if let Some(s) = c.try_wait().unwrap() {
            let mut err = String::new();
            c.stderr.take().unwrap().read_to_string(&mut err).unwrap();
            return (s.code(), err);
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "daemon did not exit"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The large class (polis-queue/3): a class-large worker claims only the
/// math rebuild and runs the math poller's job entry for it; a class-delphi
/// worker on the same database never sees the rebuild and still runs the
/// Delphi stages; both report the installed contract.
#[test]
fn large_worker_runs_only_the_rebuild_and_the_delphi_worker_only_delphi_jobs() {
    let mut db = Db::new("jobs_v3");
    let (rebuild, scope) = db.enqueue("math_rebuild", 1, None, math(), 3);
    let (delphi, delphi_scope) = db.enqueue("delphi_full_pipeline", 2, Some("l1"), full(), 3);
    assert_eq!(db.depth("large"), (1, 0));
    assert_eq!(db.depth("delphi"), (1, 0));
    let large = start(
        &db,
        Opts::new("large", "success").set("POLIS_JOBS_WORKER_CLASS", "large"),
    );
    db.wait_state(rebuild, "succeeded", 60);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        db.job(delphi).0,
        "queued",
        "a large worker never claims a Delphi job"
    );
    assert_eq!(db.depth("large"), (0, 0));
    assert_eq!(db.depth("delphi"), (1, 0));
    let r = runs(&db);
    assert_eq!(r.len(), 1);
    assert!(r[0].contains(" math_poller run "), "{r:?}");
    let attempt = db.attempts(rebuild)[0].0;
    let lines: Vec<String> = db
        .sql
        .query(
            "SELECT line FROM polis_queue_logs WHERE env=$1 AND attempt_id=$2 ORDER BY seq",
            &[&ENV, &attempt],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(lines.iter().any(|l| l == "argv=--job"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "rebuild zid=1"), "{lines:?}");
    // The typed math config reached the child whole, through the real frame.
    let carried: Value = lines
        .iter()
        .find_map(|l| l.strip_prefix("math_config="))
        .map(|j| serde_json::from_str(j).unwrap())
        .unwrap();
    assert_eq!(carried, math());
    assert!(lines.iter().any(|l| l == "DELPHI_STAGE=math_rebuild"));
    assert!(lines.iter().any(|l| l == "queue_dsn_visible=False"));
    let manifest: String = lines
        .iter()
        .find(|l| l.contains("\"outcome\":\"succeeded\""))
        .cloned()
        .unwrap();
    let m: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(m["stage"], "math_rebuild");
    assert_eq!(m["outputs"], json!([]));
    let digest: Option<Vec<u8>> = db
        .sql
        .query_one(
            "SELECT output_manifest_digest FROM delphi_jobs WHERE job_id=$1",
            &[&rebuild],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        digest.map(|d| d.iter().map(|b| format!("{b:02x}")).collect::<String>()),
        Some(sha_hex(manifest.as_bytes()))
    );
    // The daemon released the finished rebuild's scope itself (finding 2):
    // the guard is gone, a second release has nothing to do, and the same
    // conversation admits a fresh rebuild.
    let t = wait_transition(&large, rebuild, "scope_released", 10);
    assert_eq!(t["from"], "succeeded");
    assert_eq!(t["reason"], scope);
    assert_eq!(db.guard(&scope), None, "the guard is gone");
    assert!(!db.release(&scope), "nothing left to release");
    let (again, _) = db.enqueue("math_rebuild", 1, None, math(), 3);
    assert_ne!(again, rebuild);
    db.wait_state(again, "succeeded", 60);
    wait_transition(&large, again, "scope_released", 10);
    let delphi_worker = start(&db, Opts::new("delphi-on-v3", "success"));
    db.wait_state(delphi, "succeeded", 60);
    wait_transition(&delphi_worker, delphi, "scope_released", 10);
    assert_eq!(
        db.guard(&delphi_scope),
        None,
        "a Delphi job on /3 frees its scope too"
    );
    assert_eq!(db.attempts(rebuild).len(), 1, "the rebuild ran once");
    assert_eq!(runs(&db).len(), 3);
    assert_eq!(db.depth("delphi"), (0, 0));
    std::thread::sleep(Duration::from_millis(1500));
    for (d, class, finalized) in [(&large, "large", 2), (&delphi_worker, "delphi", 1)] {
        assert!(d.log().contains(&format!("class={class}")), "{class}");
        let ready: Vec<_> = d
            .log()
            .lines()
            .filter_map(polis_queue_adapter::jobs::readiness::parse_readiness)
            .collect();
        assert_eq!(
            ready.last().unwrap().2["contract"],
            "polis-queue/3",
            "{class}"
        );
        assert_eq!(
            ready.last().unwrap().2["finalized_total"],
            finalized,
            "{class}"
        );
        assert_eq!(
            ready.last().unwrap().2["released_total"],
            finalized,
            "{class}"
        );
    }
    assert_eq!(large.stop(), Some(0));
    assert_eq!(delphi_worker.stop(), Some(0));
}

/// A class-large worker refuses to start without the /3 contract (exit 3),
/// and refuses a Delphi stage in its stage list before any connection (exit 2);
/// class delphi still starts on /2 (the other tests) and on /3 (above).
#[test]
fn large_worker_refuses_the_second_contract_and_foreign_stages() {
    let db = Db::new("jobs_v2");
    let journal = db.scratch.join("j-large").display().to_string();
    let base = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
        let mut v = vec![
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_ENV", ENV.to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&db.name, LOGIN)),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_JOURNAL_DIR", journal.clone()),
            ("POLIS_JOBS_WORKER_CLASS", "large".to_owned()),
        ];
        v.extend(extra.iter().cloned());
        v
    };
    let (code, err) = run_to_exit(&base(&[]));
    assert_eq!(code, Some(3), "{err}");
    assert!(
        err.contains("contract missing")
            && err.contains("is polis-queue/2")
            && err.contains("class large needs polis-queue/3"),
        "{err}"
    );
    let (code, err) = run_to_exit(&base(&[(
        "POLIS_JOBS_STAGES",
        "delphi_full_pipeline".to_owned(),
    )]));
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("stages of class large"), "{err}");
    let (code, err) = run_to_exit(&base(&[("POLIS_JOBS_WORKER_CLASS", "noop".to_owned())]));
    assert_eq!(code, Some(2), "{err}");
}

/// A rebuild whose admission lacks the typed math config never spawns a
/// child: the daemon ends the attempt before dispatch (`math_config_invalid`,
/// permanent, exit proof honest), the job is dead, and its scope is free.
#[test]
fn a_rebuild_without_the_typed_math_config_is_refused_before_any_child() {
    let mut db = Db::new("jobs_v3");
    let (job, scope) = db.enqueue("math_rebuild", 1, None, json!({"need_bytes": 1}), 3);
    let d = start(
        &db,
        Opts::new("untyped", "success").set("POLIS_JOBS_WORKER_CLASS", "large"),
    );
    db.wait_state(job, "dead", 60);
    let (_, count, code) = db.job(job);
    assert_eq!((count, code.as_deref()), (1, Some("math_config_invalid")));
    assert!(db.attempts(job)[0].5, "exit proof is honest: no child ran");
    assert!(runs(&db).is_empty(), "no child ran");
    wait_transition(&d, job, "scope_released", 10);
    assert_eq!(db.guard(&scope), None);
    // The same conversation admits a typed rebuild at once.
    let (typed, _) = db.enqueue("math_rebuild", 1, None, math(), 3);
    db.wait_state(typed, "succeeded", 60);
    assert_eq!(runs(&db).len(), 1);
    assert_eq!(d.stop(), Some(0));
}

/// Scope release on the failure paths (finding 2): a cancelled rebuild frees
/// its scope once the daemon proved the child's exit; a dead rebuild frees it
/// too; and after three deaths under one code image the fourth admission is
/// `poisoned` (no job, no guard) until a new image is admitted.
#[test]
fn cancel_and_death_free_the_scope_and_three_deaths_poison_it() {
    let mut db = Db::new("jobs_v3");
    let (job, scope) = db.enqueue("math_rebuild", 1, None, math(), 3);
    let d = start(
        &db,
        Opts::new("cancel-large", "sleep").set("POLIS_JOBS_WORKER_CLASS", "large"),
    );
    db.wait("child pids", 60, |d| pids(d, "cancel-large").len() == 2);
    let mgmt: Value = db
        .executor()
        .query_one("SELECT pq_job_status($1,$2)", &[&ENV, &job])
        .unwrap()
        .get(0);
    let mgmt: i64 = mgmt["mgmt_version"].as_str().unwrap().parse().unwrap();
    let r: Value = db
        .executor()
        .query_one("SELECT pq_cancel($1,$2,$3)", &[&ENV, &job, &mgmt])
        .unwrap()
        .get(0);
    assert_eq!(r["outcome"], "cancelled");
    db.wait("exit confirmed", 30, |d| d.attempts(job)[0].5);
    let t = wait_transition(&d, job, "scope_released", 15);
    assert_eq!(t["from"], "cancelled");
    assert_eq!(db.guard(&scope), None, "cancel freed the conversation");
    // Stop before enqueueing. Otherwise the sleeping daemon can claim the
    // replacement and spend an attempt on shutdown before its child logs.
    assert_eq!(d.stop(), Some(0));
    // The same conversation admits a fresh rebuild: cancel -> re-enqueue.
    let (again, _) = db.enqueue("math_rebuild", 1, None, math(), 3);
    assert_ne!(again, job);

    // Deaths: a failing child (exit 1), one attempt per job.
    let d = start(
        &db,
        Opts::new("dying-large", "exit:1").set("POLIS_JOBS_WORKER_CLASS", "large"),
    );
    db.wait_state(again, "dead", 60);
    wait_transition(&d, again, "scope_released", 15);
    assert_eq!(db.guard(&scope), None, "death freed the conversation");
    let attempts = db.attempts(again);
    assert_eq!(attempts.len(), 3);
    for attempt in attempts {
        assert_eq!(attempt.4.as_deref(), Some("stage_failed:1"));
    }
    let mut dead = vec![again];
    for _ in 0..2 {
        let (j, _) = db.enqueue("math_rebuild", 1, None, math(), 1);
        db.wait_state(j, "dead", 60);
        wait_transition(&d, j, "scope_released", 15);
        dead.push(j);
    }
    // The latch: the last three jobs of the scope died under this image.
    let (reply, _, _) = db.admit("math_rebuild", 1, None, math(), 3, "fixture-image");
    assert_eq!(reply["outcome"], "poisoned", "{reply}");
    assert_eq!(reply["job_id"], dead.last().unwrap().to_string());
    assert_eq!(
        db.guard(&scope),
        None,
        "a poisoned admission holds no guard"
    );
    assert_eq!(db.depth("large"), (0, 0));
    std::thread::sleep(Duration::from_secs(2));
    // The cancelled job ran once, the first dead job spent its three
    // attempts, the next two one each: six child runs, and no fourth job.
    assert_eq!(runs(&db).len(), 1 + 3 + 1 + 1, "no fourth job ran");
    // A new image (a deploy) admits again.
    let (reply, fresh, _) = db.admit("math_rebuild", 1, None, math(), 1, "fixture-image-next");
    assert_eq!(reply["outcome"], "enqueued", "{reply}");
    db.wait_state(fresh, "dead", 60);
    assert_eq!(d.stop(), Some(0));
}

/// Offline profile: Unix-socket transport, no network settings, no AWS
/// environment. Docker on macOS cannot share a socket, so a local relay
/// exposes the throwaway server's TCP port as `<dir>/.s.PGSQL.<port>`.
#[test]
fn offline_profile_over_a_unix_socket_finalizes() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("o1"), full(), 3);
    let sock_dir = PathBuf::from(format!(
        "/tmp/pj-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    fs::create_dir_all(&sock_dir).unwrap();
    let path = sock_dir.join(format!(".s.PGSQL.{}", port()));
    let listener = UnixListener::bind(&path).unwrap();
    let target = format!("127.0.0.1:{}", port());
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let Ok(tcp) = std::net::TcpStream::connect(&target) else {
                continue;
            };
            let (mut a_r, mut a_w) = (conn.try_clone().unwrap(), conn);
            let (mut b_r, mut b_w) = (tcp.try_clone().unwrap(), tcp);
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut a_r, &mut b_w);
                let _ = b_w.shutdown(std::net::Shutdown::Write);
            });
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut b_r, &mut a_w);
                let _ = a_w.flush();
            });
        }
    });
    let journal = db.scratch.join("journal-offline");
    let mut cmd = Command::new(bin());
    let stderr = db.scratch.join("offline.log");
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin")
        .env("POLIS_JOBS_ENABLED", "1")
        .env("QUEUE_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "local")
        .env(
            "QUEUE_DATABASE_URL",
            format!(
                "host={} port={} user={LOGIN} dbname={}",
                sock_dir.display(),
                port(),
                db.name
            ),
        )
        .env("POLIS_JOBS_LEASE_SECONDS", "10")
        .env("POLIS_JOBS_HEARTBEAT_SECONDS", "2")
        .env("POLIS_JOBS_POLL_SECONDS", "1")
        .env("POLIS_JOBS_JOURNAL_DIR", journal.display().to_string())
        .env(
            "POLIS_JOBS_WORK_DIR",
            db.scratch.join("work").display().to_string(),
        )
        .env("DELPHI_APP_PATH", fixture_app().display().to_string())
        .env("POLIS_JOBS_PYTHON", python())
        .env("FAKE_DELPHI_MODE", "success")
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr).unwrap());
    let child = cmd.spawn().unwrap();
    let mut d = Daemon {
        child,
        stderr,
        journal,
    };
    db.wait_state(job, "succeeded", 60);
    assert!(d.log().contains("transport=local"));
    assert!(!d.log().to_lowercase().contains("aws"));
    d.signal(libc::SIGTERM);
    assert_eq!(d.wait_exit(20), Some(0));
    let _ = fs::remove_dir_all(sock_dir);
}

#[test]
fn child_timeout_kills_the_group_and_fails_timeout() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("to1"), full(), 1);
    let d = start(
        &db,
        Opts::new("timeout", "sleep").set("POLIS_JOBS_CHILD_TIMEOUT_SECONDS", "3"),
    );
    db.wait_state(job, "dead", 60);
    let a = db.attempts(job);
    assert_eq!(a[0].4.as_deref(), Some("timeout"));
    assert!(a[0].5, "exit proof after the group was emptied");
    assert!(pids(&db, "timeout").iter().all(|p| !group_alive(*p)));
    assert!(
        !d.transitions().iter().any(|t| t["to"] == "poison"),
        "timeout is not poison"
    );
    let _ = d.stop();
}

#[test]
fn exit_6_and_a_malformed_recheck_after_end_the_attempt() {
    let mut db = Db::new("jobs_v2");
    let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some("e6"), full(), 1);
    let d = start(&db, Opts::new("exit6", "exit:6"));
    db.wait_state(job, "dead", 60);
    assert_eq!(
        db.job(job).2.as_deref(),
        Some("provider_intent_unacknowledged")
    );
    assert!(!d.transitions().iter().any(|t| t["to"] == "poison"));
    let _ = d.stop();
    // A malformed recheck_after once panicked the job thread and left the
    // heartbeat renewing: now it is manifest_invalid and the lease is released.
    let (job, _) = db.enqueue("delphi_full_pipeline", 2, Some("br"), full(), 1);
    let d = start(&db, Opts::new("badrecheck", "bad_recheck"));
    db.wait_state(job, "dead", 60);
    assert_eq!(db.job(job).2.as_deref(), Some("manifest_invalid"));
    assert!(db.attempts(job)[0].5);
    let _ = d.stop();
}

#[test]
fn a_second_daemon_on_the_same_journal_refuses_to_start() {
    let db = Db::new("jobs_v2");
    let journal = db.scratch.join("journal-shared-lock");
    let mut first = Opts::new("lock-a", "success");
    first.journal = Some(journal.clone());
    let a = start(&db, first);
    std::thread::sleep(Duration::from_secs(2));
    let mut second = Opts::new("lock-b", "success");
    second.journal = Some(journal);
    second.boot = "boot-lock-a".into();
    let mut b = start(&db, second);
    assert_eq!(b.wait_exit(20), Some(2), "{}", b.log());
    assert!(b.log().contains("locked by another polis-jobs process"));
    assert_eq!(a.stop(), Some(0));
}

/// The second review's witnesses: each schema-invalid manifest once reached
/// `succeeded` through the real daemon and S1 SQL. Now each, and the
/// wrong-identity control, ends `dead` with `manifest_invalid`.
#[test]
fn schema_invalid_manifests_never_finalize() {
    let mut db = Db::new("jobs_v2");
    let modes = [
        "invalid:empty_inputs",
        "invalid:bad_tick",
        "invalid:empty_models",
        "invalid:missing_duration",
        "invalid:extra_key",
        "invalid:wrong_identity",
    ];
    for (i, mode) in modes.iter().enumerate() {
        let rid = format!("w{i}");
        let (job, _) = db.enqueue("delphi_full_pipeline", 1, Some(&rid), full(), 1);
        let d = start(&db, Opts::new("schema-witness", mode));
        db.wait_state(job, "dead", 60);
        assert_eq!(db.job(job).2.as_deref(), Some("manifest_invalid"), "{mode}");
        let a = db.attempts(job);
        assert_eq!(a.len(), 1);
        assert!(a[0].5, "{mode}: exit proof recorded");
        let digest: Option<Vec<u8>> = db
            .sql
            .query_one(
                "SELECT output_manifest_digest FROM delphi_jobs WHERE job_id=$1",
                &[&job],
            )
            .unwrap()
            .get(0);
        assert!(digest.is_none(), "{mode}: no manifest receipt");
        // The transition reason stays `manifest_invalid`, but a separate log line
        // now names which check refused this attempt, so a rejection is
        // diagnosable from the daemon's log alone.
        let rejected: Vec<Value> = d
            .log()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|v| v["schema"] == "polis_jobs.manifest_reject/1")
            .collect();
        assert!(
            rejected
                .iter()
                .any(|v| v["job_id"].as_str() == Some(job.to_string().as_str())
                    && v["check"].as_str().is_some_and(|c| !c.is_empty())),
            "{mode}: the refused manifest names a check in the log: {rejected:?}"
        );
        assert_eq!(d.stop(), Some(0));
    }
}

/// The embeddings table (migration 000038) behind the flag: the daemon's typed
/// writer (`Rpc::embedding_put`, its two-dimensional real[] matrix) and reader
/// (`Rpc::embedding_copy`, binary COPY) against a real database carrying the
/// whole release chain, scaffolded through the real graph RPCs. These paths run
/// only when the flag is on; the daemon-level flag off is covered by the unit
/// tests and leaves every existing integration test unchanged.
mod embeddings_table {
    use super::{ENV, LOGIN, admin_url, root, url_for};
    use polis_queue_adapter::jobs::config::TransportKind;
    use polis_queue_adapter::jobs::embedding;
    use polis_queue_adapter::jobs::rpc::Rpc;
    use polis_queue_adapter::jobs::transport::Connector;
    use postgres::{Client, NoTls};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;
    use uuid::Uuid;

    const MODEL: &str = embedding::MODEL_MINILM;
    const DIMS: usize = 384;

    /// A throwaway database carrying the full release chain (through 000038),
    /// an executor login and the fixture conversation (zid 1).
    struct FullDb {
        name: String,
    }

    impl FullDb {
        fn new() -> Self {
            let name = format!("emb_{}", Uuid::new_v4().simple());
            Client::connect(&admin_url(), NoTls)
                .unwrap()
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .unwrap();
            let dsn = url_for(&name, "postgres");
            // Apply the whole release chain with the runner itself: this is the
            // only template that includes 000038 and its 000027-000031 base.
            let release =
                polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
            let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
            polis_migrate::apply(&mut runner, &release).unwrap();
            drop(runner);
            Client::connect(&dsn, NoTls)
                .unwrap()
                .batch_execute(&format!(
                    "DO $$ BEGIN IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='{LOGIN}') \
                       THEN CREATE ROLE {LOGIN} LOGIN; END IF; END $$;
                     GRANT polis_queue_executor TO {LOGIN};
                     INSERT INTO users(uid,hname) VALUES(1,'generated embeddings owner') ON CONFLICT DO NOTHING;
                     INSERT INTO conversations(zid,owner,topic) VALUES(1,1,'generated embeddings proof') ON CONFLICT DO NOTHING;"
                ))
                .unwrap();
            FullDb { name }
        }

        fn admin(&self) -> Client {
            Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
        }

        fn executor(&self) -> Client {
            Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
        }

        fn rpc(&self) -> Rpc {
            let connector = Connector::from_parts(
                &url_for(&self.name, LOGIN),
                &TransportKind::Loopback,
                None,
                "embeddings-test",
            )
            .unwrap();
            Rpc::new(Arc::new(connector), ENV)
        }

        /// Admit a four-node graph and claim its embed node, returning the fence
        /// tokens `[env, job, owner, attempt, lease_epoch]` as JSON values.
        fn claim_embed(&self, scope: &str, key: &str) -> [Value; 5] {
            let texts = json!([
                "trees green leaves",
                "green leaves grow",
                "water flows river",
                "river water blue",
                "sky above clouds"
            ]);
            let data = json!({ "texts": texts });
            let mut admin = self.admin();
            let sha: String = admin
                .query_one("SELECT public.pd_graph_hash($1)", &[&data])
                .unwrap()
                .get(0);
            let code = super::sha_hex(b"generated embeddings proof");
            let stages = [
                ("e", "graph_embed", MODEL, json!([])),
                (
                    "c",
                    "graph_cluster",
                    "local-nearest-centroid/1",
                    json!([{"node":"e","role":"embeddings"}]),
                ),
                (
                    "t",
                    "graph_topics",
                    "delphi-tfidf-keywords/1",
                    json!([{"node":"c","role":"clusters"}]),
                ),
                (
                    "n",
                    "graph_narrative",
                    "local-narrative-fixture/1",
                    json!([{"node":"t","role":"topics"}]),
                ),
            ];
            let nodes: Vec<Value> = stages
                .iter()
                .map(|(k, stage, model, inputs)| {
                    json!({
                        "key": k, "stage": stage, "class": "delphi",
                        "declared": {
                            "snapshot": {"data": data, "sha256": sha}, "code": code, "model": model,
                            "runtime": "python-3.12", "seed": 0, "config": {}, "mode": "full",
                            "memory_bytes": 1048576, "work_units": 100
                        },
                        "inputs": inputs, "max_attempts": 1
                    })
                })
                .collect();
            let spec = json!({"schema": "polis-job-graph/1", "nodes": nodes});
            let mut ex = self.executor();
            let admit: Value = ex
                .query_one(
                    "SELECT public.pd_graph_admit($1,$2,$3,$4,$5,NULL)",
                    &[&ENV, &1i32, &scope, &key, &spec],
                )
                .unwrap()
                .get(0);
            assert!(admit["graph_id"].is_string(), "admit: {admit}");
            let owner = Uuid::new_v4();
            let attempt = Uuid::new_v4();
            let claim: Value = ex
                .query_one(
                    "SELECT public.pd_graph_claim($1,$2::smallint,$3::uuid,$4::uuid,$5,$6,$7)",
                    &[
                        &ENV,
                        &1i16,
                        &owner,
                        &attempt,
                        &900i32,
                        &"delphi",
                        &"graph_embed",
                    ],
                )
                .unwrap()
                .get(0);
            assert_eq!(claim["outcome"], "owned", "claim: {claim}");
            [
                json!(ENV),
                claim["job_id"].clone(),
                claim["owner_id"].clone(),
                claim["attempt_id"].clone(),
                claim["lease_epoch"].clone(),
            ]
        }
    }

    impl Drop for FullDb {
        fn drop(&mut self) {
            if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
                let _ = admin.batch_execute(&format!(
                    "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                    self.name
                ));
            }
        }
    }

    fn vector(tid: i32) -> Vec<f32> {
        (0..DIMS)
            .map(|i| ((i64::from(tid) * 31 + i as i64).rem_euclid(997)) as f32 / 997.0)
            .collect()
    }

    fn text_sha(tid: i32) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(format!("comment {tid}").as_bytes());
        h.finalize().into()
    }

    /// Put the given comment ids under one claimed embed attempt.
    fn put(rpc: &mut Rpc, identity: &[Value; 5], tids: &[i32]) -> Value {
        let shas: Vec<[u8; 32]> = tids.iter().map(|t| text_sha(*t)).collect();
        let refs: Vec<&[u8]> = shas.iter().map(|s| &s[..]).collect();
        let matrix: Vec<f32> = tids.iter().flat_map(|t| vector(*t)).collect();
        rpc.embedding_put(identity, MODEL, tids, &refs, DIMS, &matrix)
            .unwrap()
    }

    fn close(rpc: &mut Rpc, identity: &[Value; 5]) -> Value {
        let mut args = identity.to_vec();
        args.push(json!(MODEL));
        rpc.committed("pd_embedding_close", &args).unwrap()
    }

    #[test]
    fn write_read_reuse_ordering_and_digest() {
        let db = FullDb::new();
        let mut rpc = db.rpc();

        // Run one: five comments.
        let run1 = db.claim_embed("s1", "r1");
        let added = put(&mut rpc, &run1, &[0, 1, 2, 3, 4]);
        assert_eq!(added["added"], 5, "{added}");
        assert_eq!(added["existing"], 0, "{added}");
        let receipt1 = close(&mut rpc, &run1);
        assert_eq!(receipt1["row_count"], 5, "{receipt1}");
        assert_eq!(receipt1["dims"], 384, "{receipt1}");
        let batch1 = receipt1["batch_id"].as_str().unwrap().to_owned();

        // Read it back by binary COPY; the independent digest matches the receipt.
        let set1 = embedding::set_from_copy_binary(
            &rpc.embedding_copy(&batch1, MODEL).unwrap(),
            MODEL,
            DIMS as u16,
        )
        .unwrap();
        assert_eq!(set1.rows.len(), 5);
        assert_eq!(set1.content_sha, receipt1["sha256"].as_str().unwrap());
        let row0 = set1.rows.iter().find(|r| r.tid == 0).unwrap();
        assert_eq!(
            row0.vector,
            vector(0),
            "the matrix round-trips through real[]"
        );
        assert_eq!(row0.text_sha, text_sha(0));

        // Put after close is refused.
        let shas = [text_sha(9)];
        let err = rpc
            .embedding_put(&run1, MODEL, &[9], &[&shas[0][..]], DIMS, &vector(9))
            .unwrap_err();
        assert!(err.to_string().contains("embedding set closed"), "{err}");

        // Run two on the same conversation adds only the new comments.
        let run2 = db.claim_embed("s2", "r2");
        let added2 = put(&mut rpc, &run2, &[0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(added2["added"], 2, "only the two new comments: {added2}");
        assert_eq!(added2["existing"], 5, "{added2}");
        let receipt2 = close(&mut rpc, &run2);
        assert_eq!(receipt2["row_count"], 7, "{receipt2}");
        let batch2 = receipt2["batch_id"].as_str().unwrap().to_owned();

        // The first run's closed set never changes; the second holds all seven.
        let set1b = embedding::set_from_copy_binary(
            &rpc.embedding_copy(&batch1, MODEL).unwrap(),
            MODEL,
            DIMS as u16,
        )
        .unwrap();
        assert_eq!(set1b.rows.len(), 5, "a closed set never gains rows");
        let copy2 = rpc.embedding_copy(&batch2, MODEL).unwrap();
        let set2 = embedding::set_from_copy_binary(&copy2, MODEL, DIMS as u16).unwrap();
        assert_eq!(set2.rows.len(), 7);
        assert_eq!(set2.content_sha, receipt2["sha256"].as_str().unwrap());

        // A tampered stream is refused: either it no longer parses, or its
        // digest no longer matches the receipt the daemon would check against.
        let mut tampered = copy2.clone();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0x01;
        if let Ok(set) = embedding::set_from_copy_binary(&tampered, MODEL, DIMS as u16) {
            assert_ne!(
                set.content_sha,
                receipt2["sha256"].as_str().unwrap(),
                "a changed byte must change the digest"
            );
        }

        // Close must precede the batch seal: a seal first makes close refuse.
        let run3 = db.claim_embed("s3", "r3");
        put(&mut rpc, &run3, &[10, 11]);
        let seal = rpc.committed("pd_result_seal", &run3).unwrap();
        assert_eq!(seal["schema"], "delphi-result-batch/1", "{seal}");
        let mut late = run3.to_vec();
        late.push(json!(MODEL));
        let err = rpc.committed("pd_embedding_close", &late).unwrap_err();
        assert!(
            err.to_string().contains("sealed"),
            "close after seal: {err}"
        );
    }
}

/// Migration 000041's run-record read, `pd_run_record(env, job)`, against the
/// whole release chain. Checks the run record, its callers' grants, and the
/// nodes listed by a job graph's root.
mod run_record {
    use super::{ENV, LOGIN, admin_url, root, url_for};
    use postgres::{Client, NoTls};
    use serde_json::{Value, json};
    use uuid::Uuid;

    /// Roles are cluster-wide: the tests here create them one at a time.
    static ROLES: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct FullDb {
        name: String,
    }

    impl FullDb {
        fn new() -> Self {
            let name = format!("rr_{}", Uuid::new_v4().simple());
            Client::connect(&admin_url(), NoTls)
                .unwrap()
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .unwrap();
            let dsn = url_for(&name, "postgres");
            let release =
                polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
            let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
            polis_migrate::apply(&mut runner, &release).unwrap();
            drop(runner);
            let _roles = ROLES.lock().unwrap_or_else(|e| e.into_inner());
            Client::connect(&dsn, NoTls)
                .unwrap()
                .batch_execute(&format!(
                    "DO $$ BEGIN IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='{LOGIN}') \
                       THEN CREATE ROLE {LOGIN} LOGIN; END IF; \
                       IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='run_record_outsider') \
                       THEN CREATE ROLE run_record_outsider LOGIN; END IF; END $$;
                     GRANT polis_queue_executor TO {LOGIN};
                     INSERT INTO users(uid,hname) VALUES(1,'generated run-record owner') ON CONFLICT DO NOTHING;
                     INSERT INTO conversations(zid,owner,topic) VALUES(1,1,'generated run-record proof') ON CONFLICT DO NOTHING;"
                ))
                .unwrap();
            FullDb { name }
        }
        fn admin(&self) -> Client {
            Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
        }
        fn executor(&self) -> Client {
            Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
        }
        fn record(&self, job: &str) -> Option<Value> {
            self.executor()
                .query_one("SELECT pd_run_record($1,$2::text::uuid)", &[&ENV, &job])
                .unwrap()
                .get(0)
        }
        /// A synchronous statement save, as the server makes one.
        fn save(&self, key: &str) -> String {
            let item = json!({"zid_topic_jobid":{"S":format!("1#{key}#generated")},"zid":{"S":"1"},
                "statement_data":{"S":"{}"}});
            let reply: Value = self
                .executor()
                .query_one(
                    "SELECT pd_result_mutate($1,'delphi','generated-server',$2,'Delphi_CollectiveStatement','put',$3)",
                    &[&ENV, &Uuid::new_v4(), &item],
                )
                .unwrap()
                .get(0);
            assert_eq!(reply["outcome"], "succeeded", "{reply}");
            reply["job_id"].as_str().unwrap().to_owned()
        }
    }

    impl Drop for FullDb {
        fn drop(&mut self) {
            if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
                let _ = admin.batch_execute(&format!(
                    "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                    self.name
                ));
            }
        }
    }

    fn ts(admin: &mut Client, sql: &str, job: &str) -> Option<String> {
        admin
            .query_one(
                &format!("SELECT to_char(({sql}) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"+00:00\"')"),
                &[&job],
            )
            .unwrap()
            .get(0)
    }

    #[test]
    fn the_executor_reads_a_seeded_jobs_record_and_only_the_expected_roles_can_execute_it() {
        let db = FullDb::new();
        let mut admin = db.admin();
        let first = db.save("first");
        let second = db.save("second");

        // The fields the executor cannot read today come from the tables.
        let rec = db.record(&first).unwrap();
        assert_eq!(rec["job_id"], first.as_str());
        assert_eq!(rec["origin"], "queued");
        assert_eq!(rec["stage"], "delphi_full_pipeline");
        assert_eq!(rec["state"], "succeeded");
        assert_eq!(rec["pinned"], false);
        assert!(
            rec["graph"].is_null(),
            "a writer run's storage graph is not reported: {rec}"
        );
        assert_eq!(rec["nodes"], json!([]));
        assert!(rec["manifest"].is_null());
        let attempt = &rec["attempt"];
        assert_eq!(attempt["number"], 1);
        assert_eq!(attempt["outcome"], "succeeded");
        assert_eq!(
            attempt["started_at"].as_str(),
            ts(
                &mut admin,
                "SELECT started_at FROM polis_queue_attempts WHERE job_id=$1::text::uuid",
                &first
            )
            .as_deref()
        );
        assert_eq!(
            attempt["ended_at"].as_str(),
            ts(
                &mut admin,
                "SELECT ended_at FROM polis_queue_attempts WHERE job_id=$1::text::uuid",
                &first
            )
            .as_deref()
        );
        let families = rec["families"].as_array().unwrap();
        assert_eq!(families.len(), 1, "{rec}");
        let f = &families[0];
        let row = admin
            .query_one(
                "SELECT f.content_sha,f.row_count,f.batch_id::text FROM delphi_result_families f \
                 JOIN delphi_result_batches b USING(env,batch_id) WHERE b.job_id=$1::text::uuid",
                &[&first],
            )
            .unwrap();
        assert_eq!(f["family"], "Delphi_CollectiveStatement");
        assert_eq!(
            f["content_sha256"].as_str(),
            Some(row.get::<_, String>(0).as_str())
        );
        assert_eq!(f["row_count"], row.get::<_, i32>(1));
        assert_eq!(
            f["batch_id"].as_str(),
            Some(row.get::<_, String>(2).as_str())
        );
        assert_eq!(f["batch_id"], attempt["attempt_id"]);
        // The second save replaced it: published at generation 1, not served now.
        assert_eq!(f["scope"], "delphi");
        assert_eq!(f["generation"], 1);
        assert_eq!(f["served"], false);
        let artifact = f["artifact_id"].as_str().unwrap();
        assert_eq!(
            rec["bundles"][artifact]["Delphi_CollectiveStatement"]["job_id"],
            first.as_str()
        );
        let later = db.record(&second).unwrap();
        assert_eq!(later["families"][0]["generation"], 2);
        assert_eq!(later["families"][0]["served"], true);
        assert_eq!(later["families"][0]["row_count"], 2);

        // Pinned is the job row's own.
        admin
            .execute(
                "UPDATE delphi_jobs SET pinned=true WHERE job_id=$1::text::uuid",
                &[&first],
            )
            .unwrap();
        assert_eq!(db.record(&first).unwrap()["pinned"], true);

        // A queued job, then claimed: the running attempt and its start.
        let job = Uuid::new_v4();
        let reply: Value = db
            .executor()
            .query_one(
                "SELECT pd_writer_admit($1,1,'delphi','generated-server','queued-run',repeat('a',64),$2,$3,\
                 'delphi_full_pipeline',NULL,'{\"include_moderation\":true}'::jsonb,repeat('b',40))",
                &[&ENV, &job, &Uuid::new_v4()],
            )
            .unwrap()
            .get(0);
        assert_eq!(reply["outcome"], "enqueued", "{reply}");
        let queued = db.record(&job.to_string()).unwrap();
        assert_eq!(queued["state"], "queued");
        assert!(queued["attempt"].is_null());
        assert_eq!(queued["families"], json!([]));
        assert_eq!(queued["max_attempts"], 3);
        assert_eq!(queued["code_version"], "b".repeat(40));
        let claim: Value = db
            .executor()
            .query_one(
                "SELECT pq_claim($1,1::smallint,$2,$3,60,'delphi')",
                &[&ENV, &Uuid::new_v4(), &Uuid::new_v4()],
            )
            .unwrap()
            .get(0);
        assert_eq!(claim["job_id"], job.to_string().as_str(), "{claim}");
        let running = db.record(&job.to_string()).unwrap();
        assert_eq!(running["state"], "running");
        assert_eq!(running["attempt"]["outcome"], "running");
        assert!(running["attempt"]["ended_at"].is_null());
        assert_eq!(running["attempt"]["attempt_id"], claim["attempt_id"]);
        assert_eq!(
            running["attempt"]["started_at"].as_str(),
            ts(
                &mut admin,
                "SELECT started_at FROM polis_queue_attempts WHERE job_id=$1::text::uuid",
                &job.to_string()
            )
            .as_deref()
        );

        // Unknown jobs and other envs are NULL.
        assert!(db.record(&Uuid::new_v4().to_string()).is_none());
        let other: Option<Value> = db
            .executor()
            .query_one("SELECT pd_run_record('other',$1::text::uuid)", &[&first])
            .unwrap()
            .get(0);
        assert!(other.is_none());

        // The executor still cannot read the tables the function reads.
        let mut ex = db.executor();
        for table in [
            "polis_queue_attempts",
            "polis_queue_jobs",
            "polis_queue_logs",
            "delphi_jobs",
            "delphi_result_families",
            "delphi_result_batches",
            "delphi_writer_runs",
            "delphi_graph_nodes",
            "delphi_graph_served",
            "delphi_artifacts",
        ] {
            let err = ex
                .query(&format!("SELECT 1 FROM public.{table} LIMIT 1"), &[])
                .unwrap_err();
            let message = err.as_db_error().map(|e| e.message().to_owned());
            assert!(
                message
                    .as_deref()
                    .is_some_and(|m| m.contains("permission denied")),
                "{table}: {message:?}"
            );
        }
        // A login without a grant cannot call the function.
        let mut outsider =
            Client::connect(&url_for(&db.name, "run_record_outsider"), NoTls).unwrap();
        let err = outsider
            .query_one("SELECT pd_run_record($1,$2::text::uuid)", &[&ENV, &first])
            .unwrap_err();
        let message = err.as_db_error().map(|e| e.message().to_owned());
        assert!(
            message
                .as_deref()
                .is_some_and(|m| m.contains("permission denied for function pd_run_record")),
            "{message:?}"
        );
        // Its catalog shape: owned by the queue owner, a definer with a pinned
        // search path and STABLE SQL. Migration 000060 also grants EXECUTE
        // to the blocs page reader for the source run's creation time.
        let shape = admin
            .query_one(
                "SELECT pg_get_userbyid(p.proowner),p.prosecdef,p.provolatile::text,l.lanname,p.proconfig,\
                 (SELECT array_agg(g ORDER BY g) FROM (SELECT CASE WHEN a.grantee=0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee) END AS g \
                  FROM aclexplode(p.proacl) a WHERE a.privilege_type='EXECUTE') e) \
                 FROM pg_proc p JOIN pg_language l ON l.oid=p.prolang \
                 WHERE p.oid='public.pd_run_record(text,uuid)'::regprocedure",
                &[],
            )
            .unwrap();
        assert_eq!(shape.get::<_, String>(0), "polis_queue_owner");
        assert!(shape.get::<_, bool>(1));
        assert_eq!(shape.get::<_, String>(2), "s");
        assert_eq!(shape.get::<_, String>(3), "sql");
        assert_eq!(
            shape.get::<_, Vec<String>>(4),
            vec!["search_path=pg_catalog, pg_temp".to_owned()]
        );
        assert_eq!(
            shape.get::<_, Vec<String>>(5),
            vec![
                "polis_blocs_page_reader".to_owned(),
                "polis_queue_executor".to_owned(),
                "polis_queue_owner".to_owned()
            ]
        );

        // The reversal drops it and nothing else.
        let down = std::fs::read_to_string(
            root().join("../server/postgres/migrations/down/000041_drop_delphi_run_record.sql"),
        )
        .unwrap();
        admin.batch_execute(&down).unwrap();
        let gone: bool = admin
            .query_one(
                "SELECT to_regprocedure('public.pd_run_record(text,uuid)') IS NULL",
                &[],
            )
            .unwrap()
            .get(0);
        assert!(gone);
        assert!(
            admin
                .query_one(
                    "SELECT to_regprocedure('public.pd_job_view(text,uuid)') IS NOT NULL",
                    &[]
                )
                .unwrap()
                .get::<_, bool>(0)
        );
    }

    #[test]
    fn a_job_graphs_root_lists_its_other_nodes() {
        let db = FullDb::new();
        let data = json!({"texts": ["trees green leaves", "water flows river"]});
        let sha: String = db
            .admin()
            .query_one("SELECT public.pd_graph_hash($1)", &[&data])
            .unwrap()
            .get(0);
        let code = super::sha_hex(b"generated run-record proof");
        let nodes: Vec<Value> = [
            ("e", "graph_embed", embedding_model(), json!([])),
            ("c", "graph_cluster", "local-nearest-centroid/1".to_owned(), json!([{"node":"e","role":"embeddings"}])),
            ("t", "graph_topics", "delphi-tfidf-keywords/1".to_owned(), json!([{"node":"c","role":"clusters"}])),
            ("n", "graph_narrative", "local-narrative-fixture/1".to_owned(), json!([{"node":"t","role":"topics"}])),
        ]
        .iter()
        .map(|(k, stage, model, inputs)| {
            json!({"key": k, "stage": stage, "class": "delphi",
                "declared": {"snapshot": {"data": data, "sha256": sha}, "code": code, "model": model,
                    "runtime": "python-3.12", "seed": 0, "config": {}, "mode": "full",
                    "memory_bytes": 1048576, "work_units": 100},
                "inputs": inputs, "max_attempts": 2})
        })
        .collect();
        let spec = json!({"schema": "polis-job-graph/1", "nodes": nodes});
        let admit: Value = db
            .executor()
            .query_one(
                "SELECT public.pd_graph_admit($1,1,'graph-scope','graph-key',$2,NULL)",
                &[&ENV, &spec],
            )
            .unwrap()
            .get(0);
        let graph = admit["graph_id"].as_str().unwrap().to_owned();
        let root = admit["root_job_id"].as_str().unwrap().to_owned();
        let rec = db.record(&root).unwrap();
        assert_eq!(
            rec["graph"],
            json!({"graph_id": graph, "root_job_id": root})
        );
        assert!(rec["parent_job_id"].is_null());
        assert_eq!(rec["stage"], "graph_embed");
        let others = rec["nodes"].as_array().unwrap();
        let stages: Vec<&str> = others
            .iter()
            .map(|n| n["stage"].as_str().unwrap())
            .collect();
        assert_eq!(stages, ["graph_cluster", "graph_narrative", "graph_topics"]);
        assert!(
            others.iter().all(|n| n["state"] == "queued"
                && n["max_attempts"] == 2
                && n["attempt"].is_null())
        );
        let child = others[0]["job_id"].as_str().unwrap();
        let rec = db.record(child).unwrap();
        assert_eq!(rec["parent_job_id"], root.as_str());
        assert_eq!(rec["graph"]["root_job_id"], root.as_str());
        assert_eq!(rec["nodes"], json!([]), "only the root lists the nodes");
    }

    fn embedding_model() -> String {
        polis_queue_adapter::jobs::embedding::MODEL_MINILM.to_owned()
    }
}

/// The input bundle read from real Postgres. The contract's golden
/// conversation (delphi/tests/fixtures/input_bundle/basic) is inserted into a
/// database carrying the full release chain; the daemon's reader reads it back
/// and writes the bundle, which must be the golden bundle byte for byte, the
/// manifest's `inputs` block included. With `POLIS_INPUT_BUNDLE_KEEP=<dir>`
/// the database is kept and the bundle written under `<dir>/inputs`, so the
/// Delphi side can read the same rows from Postgres and compare.
mod input_bundle {
    use super::{admin_url, root, url_for};
    use polis_queue_adapter::jobs::inputs::{self, contract};
    use postgres::{Client, NoTls};
    use uuid::Uuid;

    fn golden(name: &str) -> Vec<u8> {
        std::fs::read(
            root()
                .join("../delphi/tests/fixtures/input_bundle/basic")
                .join(name),
        )
        .unwrap()
    }

    fn decode<T: serde::de::DeserializeOwned>(name: &str) -> T {
        serde_json::from_slice(&golden(name)).unwrap()
    }

    #[test]
    fn the_reader_on_real_postgres_writes_the_golden_bundle() {
        let name = format!("bundle_{}", Uuid::new_v4().simple());
        Client::connect(&admin_url(), NoTls)
            .unwrap()
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        let dsn = url_for(&name, "postgres");
        let release = polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
        // The chain provisions cluster-wide roles: one migrating database at a time.
        let serial = super::TEMPLATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        drop(serial);

        let conversation: contract::Conversation = decode("conversation.json");
        let comments: Vec<contract::Comment> = decode("comments.json");
        let selections: Vec<contract::ReportCommentSelection> =
            decode("report_comment_selections.json");
        let manifest: contract::Manifest = decode("manifest.json");
        let zid = conversation.zid;
        let owner = conversation.owner.unwrap();
        let mut db = Client::connect(&dsn, NoTls).unwrap();
        db.execute(
            "INSERT INTO users(uid,hname) VALUES($1::bigint,'generated bundle owner')",
            &[&owner],
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversations(zid,owner,topic,description,created,modified) \
             VALUES($1::bigint,$2::bigint,$3,$4,$5,$6)",
            &[
                &zid,
                &owner,
                &conversation.topic,
                &conversation.description,
                &conversation.created,
                &conversation.modified,
            ],
        )
        .unwrap();
        // One participant per pid the comments name; pid_auto numbers them from 0.
        let max_pid = comments.iter().map(|c| c.pid).max().unwrap();
        for pid in 0..=max_pid {
            let uid = 1000 + pid;
            db.execute(
                "INSERT INTO users(uid,hname) VALUES($1::bigint,'generated participant')",
                &[&uid],
            )
            .unwrap();
            let got: i32 = db
                .query_one(
                    "INSERT INTO participants(zid,uid) VALUES($1::bigint,$2::bigint) RETURNING pid",
                    &[&zid, &uid],
                )
                .unwrap()
                .get(0);
            assert_eq!(i64::from(got), pid);
        }
        // tid_auto numbers comments from 0 in insertion order, as the golden tids run.
        for c in &comments {
            let got: i32 = db
                .query_one(
                    "INSERT INTO comments(zid,pid,uid,txt,created,mod,active) \
                     VALUES($1::bigint,$2::bigint,$3::bigint,$4,$5,$6::bigint,$7) RETURNING tid",
                    &[
                        &zid,
                        &c.pid,
                        &(1000 + c.pid),
                        &c.txt,
                        &c.created,
                        &c.r#mod,
                        &c.active,
                    ],
                )
                .unwrap()
                .get(0);
            assert_eq!(i64::from(got), c.tid);
        }
        let mut rids: Vec<i64> = selections.iter().map(|s| s.rid).collect();
        rids.dedup();
        for rid in rids {
            db.execute(
                "INSERT INTO reports(rid,report_id,zid) VALUES($1,$2,$3::bigint)",
                &[&rid, &format!("rgenerated{rid}"), &zid],
            )
            .unwrap();
        }
        for s in &selections {
            db.execute(
                "INSERT INTO report_comment_selections(zid,rid,tid,selection,modified) \
                 VALUES($1::bigint,$2,$3::bigint,$4::bigint,$5)",
                &[&zid, &s.rid, &s.tid, &s.selection, &s.modified],
            )
            .unwrap();
        }
        // The bundle carries only the newest vote's created; one pass (0, the
        // same in every sign convention) at that instant sets it.
        db.execute(
            "INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1::bigint,0,0,0,$2)",
            &[&zid, &manifest.inputs.vote_hwm],
        )
        .unwrap();
        db.execute(
            "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,caching_tick,math_tick) \
             VALUES($1::bigint,$2,'{}'::jsonb,0,$3,$4)",
            &[
                &zid,
                &manifest.inputs.math_env,
                &manifest.inputs.math_caching_tick,
                &manifest.inputs.math_tick,
            ],
        )
        .unwrap();

        let bundle = inputs::read(&mut db, zid, &manifest.inputs.math_env, false).unwrap();
        drop(db);
        let keep = std::env::var("POLIS_INPUT_BUNDLE_KEEP").ok();
        let dir = match &keep {
            Some(d) => std::path::PathBuf::from(d),
            None => std::env::temp_dir().join(format!("bundle-{}", Uuid::new_v4())),
        };
        inputs::write(&dir, &bundle).unwrap();
        for file in [
            "conversation.json",
            "comments.json",
            "report_comment_selections.json",
            "manifest.json",
        ] {
            assert_eq!(
                std::fs::read(dir.join("inputs").join(file)).unwrap(),
                golden(file),
                "{file}"
            );
        }
        if keep.is_some() {
            println!("kept database {name}");
        } else {
            std::fs::remove_dir_all(&dir).unwrap();
            Client::connect(&admin_url(), NoTls)
                .unwrap()
                .batch_execute(&format!("DROP DATABASE {name}"))
                .unwrap();
        }
    }
}

/// The stored embeddings a full-pipeline run may reuse, read from real
/// Postgres carrying the full release chain. The fixture rows are written
/// with triggers off (`session_replication_role = replica`), so the foreign
/// keys to the run and attempt tables need no queue history; every CHECK
/// constraint still holds. The ids are made up.
mod embedding_reuse {
    use super::{admin_url, root, url_for};
    use polis_queue_adapter::jobs::config::TransportKind;
    use polis_queue_adapter::jobs::embedding::{self, MAX_SPOOL_BYTES, MODEL_MINILM};
    use polis_queue_adapter::jobs::{inputs, reuse};
    use postgres::{Client, NoTls};
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    const ENV: &str = "shadow-a";
    const ZID: i64 = 101;

    fn vector(tid: i32, tag: f32) -> Vec<f32> {
        (0..384)
            .map(|i| tid as f32 + i as f32 / 1024.0 + tag)
            .collect()
    }

    fn text_sha(tid: i32, tag: &str) -> Vec<u8> {
        Sha256::digest(format!("comment {tid} {tag}")).to_vec()
    }

    struct Db {
        name: String,
        dsn: String,
    }

    impl Drop for Db {
        fn drop(&mut self) {
            if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
                let _ = admin.batch_execute(&format!(
                    "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                    self.name
                ));
            }
        }
    }

    /// A database at the release head, two conversations, and stored rows:
    /// closed sets, an unclosed attempt, another env, another conversation
    /// and another model.
    fn seeded() -> Db {
        let name = format!("reuse_{}", Uuid::new_v4().simple());
        Client::connect(&admin_url(), NoTls)
            .unwrap()
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        let db = Db {
            dsn: url_for(&name, "postgres"),
            name,
        };
        let release = polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
        // The chain provisions cluster-wide roles: one migrating database at a time.
        let serial = super::TEMPLATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut runner = polis_migrate::connect(&format!("{}?sslmode=disable", db.dsn)).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        drop(serial);
        let mut c = Client::connect(&db.dsn, NoTls).unwrap();
        c.batch_execute(
            "INSERT INTO users(uid,hname) VALUES(900,'generated owner');
             INSERT INTO conversations(zid,owner,topic) VALUES(101,900,'reuse'),(102,900,'other');
             SET session_replication_role = replica;",
        )
        .unwrap();
        // (env, batch, model, zid, seq_mark): closed sets.
        let sets = [
            (ENV, 'a', 2i16, 101i32, 3i64),
            (ENV, 'c', 2, 101, 5),
            ("shadow-b", 'd', 2, 101, 7),
            (ENV, 'e', 2, 102, 8),
            (ENV, 'f', 1, 101, 9),
        ];
        for (env, batch, model, zid, mark) in sets {
            c.execute(
                "INSERT INTO delphi_embedding_sets(env,batch_id,model_id,zid,seq_mark,row_count,max_tid,content_sha) \
                 VALUES($1,$2,$3,$4,$5,1,0,repeat('0',64))",
                &[&env, &batch_id(batch), &model, &zid, &mark],
            )
            .unwrap();
        }
        // (env, zid, model, tid, seq, batch, tag). Batch b never closed; tid 4
        // lies above its set's mark.
        let rows = [
            (ENV, 101i32, 2i16, 0i32, 1i64, 'a', "kept"),
            (ENV, 101, 2, 1, 2, 'a', "kept"),
            (ENV, 101, 2, 2, 3, 'a', "kept"),
            (ENV, 101, 2, 3, 4, 'b', "unclosed"),
            (ENV, 101, 2, 5, 5, 'c', "kept"),
            (ENV, 101, 2, 4, 6, 'c', "above"),
            ("shadow-b", 101, 2, 0, 7, 'd', "env"),
            (ENV, 102, 2, 0, 8, 'e', "conversation"),
            (ENV, 101, 1, 6, 9, 'f', "model"),
        ];
        for (env, zid, model, tid, seq, batch, tag) in rows {
            c.execute(
                "INSERT INTO delphi_comment_embeddings(env,zid,model_id,tid,seq,text_sha,embedding,batch_id) \
                 OVERRIDING SYSTEM VALUE VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
                &[&env, &zid, &model, &tid, &seq, &text_sha(tid, tag), &vector(tid, tag_value(tag)), &batch_id(batch)],
            )
            .unwrap();
        }
        db
    }

    fn batch_id(letter: char) -> Uuid {
        Uuid::parse_str(&format!("00000000-0000-4000-8000-00000000000{letter}")).unwrap()
    }

    fn tag_value(tag: &str) -> f32 {
        match tag {
            "kept" => 0.0,
            "unclosed" => 10.0,
            "above" => 20.0,
            "env" => 30.0,
            "conversation" => 40.0,
            _ => 50.0,
        }
    }

    /// The shipped model's stored name, which pins its revision.
    fn granite() -> &'static str {
        polis_queue_adapter::shadow::graph::default_model().unwrap()
    }

    fn request(model: Option<&str>, max_bytes: usize) -> reuse::Request {
        reuse::Request {
            env: ENV.into(),
            model: model.map(str::to_owned),
            max_bytes,
        }
    }

    fn scratch() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("reuse-{}", Uuid::new_v4()))
    }

    #[test]
    fn the_file_holds_exactly_the_closed_set_rows_of_this_env_conversation_and_model() {
        let db = seeded();
        let mut c = Client::connect(&db.dsn, NoTls).unwrap();
        let dir = scratch();
        let value = reuse::prepare(
            &mut c,
            &dir,
            ZID,
            &request(Some(granite()), MAX_SPOOL_BYTES),
        );
        assert_eq!(value["reason"], serde_json::Value::Null, "{value}");
        assert_eq!(value["file"], reuse::FILE);
        assert_eq!(
            (value["rows"].as_u64(), value["dims"].as_u64()),
            (Some(4), Some(384))
        );
        assert_eq!(
            (value["model"].as_str(), value["model_id"].as_i64()),
            (Some(granite()), Some(2))
        );
        assert_eq!(
            (value["env"].as_str(), value["zid"].as_i64()),
            (Some(ENV), Some(ZID))
        );
        let bytes = std::fs::read(dir.join(reuse::FILE)).unwrap();
        assert_eq!(value["sha256"], super::sha_hex(&bytes));
        let (model, dims, rows) = embedding::read_spool(&bytes).unwrap();
        assert_eq!((model.as_str(), dims), (granite(), 384));
        let tids: Vec<i32> = rows.iter().map(|r| r.tid).collect();
        assert_eq!(
            tids,
            [0, 1, 2, 5],
            "closed, under the mark, this env, conversation and model"
        );
        for r in &rows {
            assert_eq!(r.text_sha.to_vec(), text_sha(r.tid, "kept"));
            assert_eq!(r.vector, vector(r.tid, 0.0), "exact f32 bytes");
        }
        // The other model (all-MiniLM-L6-v2) has a closed set of its own, but its
        // stored name pins no revision: it is never offered, and no file is written.
        let other = scratch();
        let value = reuse::prepare(
            &mut c,
            &other,
            ZID,
            &request(Some(MODEL_MINILM), MAX_SPOOL_BYTES),
        );
        assert_eq!(value["reason"], "unpinned", "{value}");
        assert!(!other.join(reuse::FILE).exists());
        std::fs::remove_dir_all(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&other);
        // The primary keys serve the read: no sequential scan in its plan.
        c.batch_execute("ANALYZE; SET enable_seqscan = off")
            .unwrap();
        let plan: Vec<String> = c
            .query(
                &format!("EXPLAIN {}", reuse::ROWS),
                &[&ENV, &(ZID as i32), &2i16, &10i64],
            )
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let plan = plan.join("\n");
        assert!(!plan.contains("Seq Scan"), "{plan}");
        // Either key of the rows table leads with (env, zid, model_id).
        assert!(
            plan.contains("delphi_comment_embeddings_pkey")
                || plan.contains("delphi_comment_embeddings_env_zid_model_id_seq_key"),
            "{plan}"
        );
        assert!(plan.contains("delphi_embedding_sets_pkey"), "{plan}");
        println!("{plan}");
    }

    /// A transport that stalls after the connection is up (a proxy that holds
    /// the transaction's first message, as a network that stops answering
    /// would): the run goes on without the file at the deadline, and the driver
    /// has closed the socket by then, before the client is even dropped.
    #[test]
    fn a_stalled_transport_ends_at_the_deadline_without_the_file_and_closes_its_socket() {
        use std::io::{Read, Write};
        use std::net::{Shutdown, TcpListener, TcpStream};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let db = seeded();
        let target = url_for(&db.name, "postgres");
        let server = target
            .split_once('@')
            .unwrap()
            .1
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let local = listener.local_addr().unwrap();
        let (held_tx, held_rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        let proxy = std::thread::spawn(move || {
            let (mut front, _) = listener.accept().unwrap();
            let mut back = TcpStream::connect(&server).unwrap();
            let mut from_client = front.try_clone().unwrap();
            let mut to_server = back.try_clone().unwrap();
            let replies = std::thread::spawn(move || {
                let _ = std::io::copy(&mut back, &mut front);
            });
            let mut buf = [0u8; 65536];
            let mut holding = false;
            let has = |chunk: &[u8], word: &[u8]| chunk.windows(word.len()).any(|w| w == word);
            loop {
                match from_client.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = closed_tx.send(Instant::now());
                        break;
                    }
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if !holding && (has(chunk, b"START TRANSACTION") || has(chunk, b"BEGIN")) {
                            holding = true;
                            let _ = held_tx.send(());
                        }
                        if !holding && to_server.write_all(chunk).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = to_server.shutdown(Shutdown::Both);
            let _ = replies.join();
        });
        let mut c =
            Client::connect(&format!("postgresql://postgres@{local}/{}", db.name), NoTls).unwrap();
        let dir = scratch();
        let bound = Duration::from_secs(2);
        let started = Instant::now();
        let value = reuse::prepare_by(
            &mut c,
            &dir,
            ZID,
            &request(Some(granite()), MAX_SPOOL_BYTES),
            started + bound,
        );
        let took = started.elapsed();
        held_rx
            .try_recv()
            .expect("the transport stalled inside the reuse transaction");
        assert_eq!(value["reason"], "timeout", "{value}");
        assert!(value["file"].is_null() && !dir.join(reuse::FILE).exists());
        assert!(
            took >= bound && took < bound + Duration::from_secs(2),
            "{took:?}"
        );
        // The driver closed the socket at the deadline; the client still exists.
        let closed = closed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the socket is closed at the deadline, not held open");
        assert!(closed.duration_since(started) < bound + Duration::from_secs(2));
        drop(c);
        proxy.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn off_means_no_file_and_the_bundle_value_is_unchanged() {
        let db = seeded();
        let dsn = format!("{}?sslmode=disable", db.dsn);
        let (off, on) = (scratch(), scratch());
        let (bundle_off, embeddings_off) = inputs::prepare(
            &dsn,
            &TransportKind::Loopback,
            &off,
            ZID,
            "prod",
            false,
            None,
        )
        .unwrap();
        assert!(embeddings_off.is_none());
        assert!(!off.join(reuse::FILE).exists());
        let req = request(Some(granite()), MAX_SPOOL_BYTES);
        let (bundle_on, embeddings_on) = inputs::prepare(
            &dsn,
            &TransportKind::Loopback,
            &on,
            ZID,
            "prod",
            false,
            Some(&req),
        )
        .unwrap();
        assert_eq!(
            bundle_on, bundle_off,
            "the bundle and its frame value do not move"
        );
        for file in [
            "manifest.json",
            "comments.json",
            "conversation.json",
            "report_comment_selections.json",
        ] {
            assert_eq!(
                std::fs::read(off.join("inputs").join(file)).unwrap(),
                std::fs::read(on.join("inputs").join(file)).unwrap()
            );
        }
        assert_eq!(embeddings_on.unwrap()["rows"], 4);
        assert!(on.join(reuse::FILE).exists());
        std::fs::remove_dir_all(&off).unwrap();
        std::fs::remove_dir_all(&on).unwrap();
    }

    #[test]
    fn each_failure_goes_on_without_the_file_and_says_why() {
        let db = seeded();
        let mut c = Client::connect(&db.dsn, NoTls).unwrap();
        let reason = |c: &mut Client, req: &reuse::Request, zid: i64| {
            let dir = scratch();
            let value = reuse::prepare(c, &dir, zid, req);
            assert!(!dir.join(reuse::FILE).exists(), "{value}");
            assert!(
                value["file"].is_null() && value["sha256"].is_null() && value["rows"].is_null()
            );
            let _ = std::fs::remove_dir_all(&dir);
            value["reason"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            reason(&mut c, &request(None, MAX_SPOOL_BYTES), ZID),
            "model"
        );
        assert_eq!(
            reason(
                &mut c,
                &request(
                    Some("unknown/model@0123456789abcdef0123456789abcdef01234567:384"),
                    MAX_SPOOL_BYTES
                ),
                ZID
            ),
            "model"
        );
        // A name that does not pin a revision is refused before any read.
        assert_eq!(
            reason(
                &mut c,
                &request(Some("unknown/model@0:384"), MAX_SPOOL_BYTES),
                ZID
            ),
            "unpinned"
        );
        // A conversation, or an env, with no closed set.
        assert_eq!(
            reason(&mut c, &request(Some(granite()), MAX_SPOOL_BYTES), 999),
            "empty"
        );
        let mut elsewhere = request(Some(granite()), MAX_SPOOL_BYTES);
        elsewhere.env = "shadow-z".into();
        assert_eq!(reason(&mut c, &elsewhere, ZID), "empty");
        // The bound: room for three of the four rows.
        let three = 16 + granite().len() + 3 * (36 + 4 * 384);
        assert_eq!(
            reason(&mut c, &request(Some(granite()), three), ZID),
            "bound"
        );
        assert_eq!(
            reason(
                &mut c,
                &request(Some(granite()), three + 36 + 4 * 384 - 1),
                ZID
            ),
            "bound"
        );
        // Exactly four rows' room is enough.
        let dir = scratch();
        let value = reuse::prepare(
            &mut c,
            &dir,
            ZID,
            &request(Some(granite()), three + 36 + 4 * 384),
        );
        assert_eq!(value["rows"], 4, "{value}");
        std::fs::remove_dir_all(&dir).unwrap();
        // The attempt directory cannot hold the file.
        let blocked = scratch();
        std::fs::write(&blocked, b"a file, not a directory").unwrap();
        let value = reuse::prepare(
            &mut c,
            &blocked,
            ZID,
            &request(Some(granite()), MAX_SPOOL_BYTES),
        );
        assert_eq!(value["reason"], "unwritable");
        std::fs::remove_file(&blocked).unwrap();
        // A lock that ACCESS SHARE waits on: the lock timeout ends the wait.
        let mut holder = Client::connect(&db.dsn, NoTls).unwrap();
        let mut held = holder.transaction().unwrap();
        held.batch_execute("LOCK TABLE delphi_comment_embeddings IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        let started = std::time::Instant::now();
        assert_eq!(
            reason(&mut c, &request(Some(granite()), MAX_SPOOL_BYTES), ZID),
            "timeout"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        held.rollback().unwrap();
        // The same connection reads again after a timeout.
        let dir = scratch();
        assert_eq!(
            reuse::prepare(
                &mut c,
                &dir,
                ZID,
                &request(Some(granite()), MAX_SPOOL_BYTES)
            )["rows"],
            4
        );
        std::fs::remove_dir_all(&dir).unwrap();
        // A login without SELECT on the tables.
        let role = format!("reuse_{}", Uuid::new_v4().simple());
        c.batch_execute(&format!("CREATE ROLE {role} LOGIN"))
            .unwrap();
        let mut nobody = Client::connect(&url_for(&db.name, &role), NoTls).unwrap();
        assert_eq!(
            reason(&mut nobody, &request(Some(granite()), MAX_SPOOL_BYTES), ZID),
            "denied"
        );
        drop(nobody);
        // A database without the tables.
        let bare = format!("reuse_bare_{}", Uuid::new_v4().simple());
        let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
        admin
            .batch_execute(&format!("CREATE DATABASE {bare}"))
            .unwrap();
        let mut empty = Client::connect(&url_for(&bare, "postgres"), NoTls).unwrap();
        assert_eq!(
            reason(&mut empty, &request(Some(granite()), MAX_SPOOL_BYTES), ZID),
            "absent"
        );
        drop(empty);
        admin
            .batch_execute(&format!("DROP DATABASE {bare} WITH (FORCE)"))
            .unwrap();
        c.batch_execute(&format!("DROP OWNED BY {role}; DROP ROLE {role}"))
            .ok();
        drop(c);
        drop(db);
        let _ = admin.batch_execute(&format!("DROP ROLE IF EXISTS {role}"));
    }
}
