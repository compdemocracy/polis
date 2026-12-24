//! The observer's database tests' harness: a throwaway PostgreSQL 17 holding
//! the repository's whole release chain (applied by the migration runner), a
//! made-up conversation (zid 1), and the public exports replayed as live votes
//! through the math job daemon's own library (`polis_queue_adapter`'s math
//! worker, edge's code, unchanged), with Python's whole documents written to
//! `math_main` from the four public recordings
//! (`polis-math-parity/tests/fixtures/math-document-replay`, its
//! PROVENANCE.txt). The pattern of the math jobs' own replay tests.
//!
//! Every valid vote is stored as `StorageConvention::CURRENT.encode(choice)`,
//! decoded from the export by the contracts' own decoder with the export's
//! declared agree value: no sign is spelled here.
//!
//! `POLIS_JOBS_TEST_DATABASE_URL` (a superuser DSN on a loopback port) is
//! required: without it these tests fail, never pass.
#![allow(dead_code)]

use polis_math_observer::{Bounds, Observer, Settings, Timeouts};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, Vote};
use polis_queue_adapter::jobs::config::{self, KeepResults, Load};
use polis_queue_adapter::jobs::math::due::MathSettings;
use polis_queue_adapter::jobs::math::pace::Pace;
use polis_queue_adapter::jobs::math::retention::exec::{PassOutcome, PassPolicy, RetentionState};
use polis_queue_adapter::jobs::math::{self, Outcome, Pass, Steps};
use postgres::{Client, NoTls};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

pub const ENV: &str = "test";
pub const LABEL: &str = "prod";
pub const ZID: i32 = 1;
/// The math login: the daemon's, and the observer's.
pub const LOGIN: &str = "polis_math_observer_test";
const TEMPLATE: &str = "math_observer_release";
const FORM: &str = "polis-math-whole-document-recording/1";
static BUILT: Mutex<bool> = Mutex::new(false);

pub fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL").expect(
        "POLIS_JOBS_TEST_DATABASE_URL is required: a superuser DSN of a throwaway PostgreSQL 17",
    )
}

pub fn host() -> String {
    let base = admin_url();
    let rest = base.split_once('@').map(|x| x.1).unwrap();
    rest.split('/').next().unwrap().to_owned()
}

pub fn url_for(db: &str, user: &str) -> String {
    format!("postgresql://{user}@{}/{db}", host())
}

pub fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn ensure_template() {
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if *built {
        return;
    }
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    admin
        .batch_execute(&format!("DROP DATABASE IF EXISTS {TEMPLATE} WITH (FORCE)"))
        .unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {TEMPLATE}"))
        .unwrap();
    let dsn = url_for(TEMPLATE, "postgres");
    let release = polis_migrate::load(&root().join("../../server/postgres/migrations")).unwrap();
    let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    drop(runner);
    let mut t = Client::connect(&dsn, NoTls).unwrap();
    t.batch_execute(
        "INSERT INTO users DEFAULT VALUES;
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'fixture one' FROM users;
         INSERT INTO participants(zid,uid) SELECT 1,max(uid) FROM users;",
    )
    .unwrap();
    drop(t);
    admin
        .batch_execute(&format!(
            "DO $$ BEGIN
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN
                 CREATE ROLE {LOGIN} LOGIN; END IF;
             END $$;
             GRANT polis_queue_executor, polis_math_worker TO {LOGIN};"
        ))
        .unwrap();
    *built = true;
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// One public export.
pub struct Export {
    pub votes_csv: &'static str,
}

pub const VW: Export = Export {
    votes_csv: "../polis-pca-kmeans/tests/fixtures/vw/votes.csv",
};
pub const BIODIVERSITY: Export = Export {
    votes_csv: "../polis-math-parity/tests/fixtures/real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
};

/// One recorded update: what the database held, and what Python wrote.
pub struct Update {
    pub update: i64,
    /// "v": a votes update; "m": a moderation update.
    pub kind: String,
    pub db_rows: usize,
    pub db_comments: usize,
    pub t: i64,
    pub document: Value,
}

pub struct Recording {
    pub name: &'static str,
    pub header: Value,
    lines: Vec<String>,
}

impl Recording {
    fn text(path: &PathBuf) -> String {
        let out = match Command::new("xz").arg("-dc").arg(path).output() {
            Ok(out) => out,
            Err(_) => {
                let python =
                    std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
                Command::new(python)
                    .args([
                        "-I",
                        "-c",
                        "import lzma,sys;sys.stdout.buffer.write(lzma.open(sys.argv[1]).read())",
                    ])
                    .arg(path)
                    .output()
                    .expect("neither xz nor a Python with lzma could be run")
            }
        };
        assert!(out.status.success(), "{}: {:?}", path.display(), out.status);
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn read(name: &'static str, export: &Export) -> Self {
        let dir = root().join("../polis-math-parity/tests/fixtures/math-document-replay");
        let xz = std::fs::read(dir.join(format!("{name}.jsonl.xz"))).unwrap();
        let sums = std::fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
        assert!(
            sums.contains(&format!("{}  {name}.jsonl.xz", sha256_hex(&xz))),
            "{name}: not the recording SHA256SUMS lists"
        );
        let text = Self::text(&dir.join(format!("{name}.jsonl.xz")));
        let mut lines = text.lines().map(str::to_owned);
        let header: Value = serde_json::from_str(&lines.next().unwrap()).unwrap();
        let lines: Vec<String> = lines.collect();
        assert_eq!(header["form"], FORM);
        assert_eq!(header["name"], name);
        assert_eq!(header["zid"], ZID);
        assert_eq!(header["updates"], lines.len());
        let csv = std::fs::read(root().join(export.votes_csv)).unwrap();
        assert_eq!(header["votes_csv_sha256"], sha256_hex(&csv));
        let schedule = std::fs::read(dir.join(format!("{name}.schedule"))).unwrap();
        assert_eq!(header["schedule_sha256"], sha256_hex(&schedule));
        Self {
            name,
            header,
            lines,
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn update(&self, n: usize) -> Update {
        let v: Value = serde_json::from_str(&self.lines[n]).unwrap();
        let count = |key: &str| usize::try_from(v[key].as_u64().unwrap()).unwrap();
        let update = Update {
            update: v["update"].as_i64().unwrap(),
            kind: v["kind"].as_str().unwrap().to_owned(),
            db_rows: count("db_rows"),
            db_comments: count("db_comments"),
            t: v["t"].as_i64().unwrap(),
            document: v["document"].clone(),
        };
        assert_eq!(update.update, n as i64);
        update
    }

    /// Every comment's `(tid, mod)`, in tid order from 0.
    pub fn comments(&self) -> Vec<(i32, i32)> {
        self.header["comments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    i32::try_from(c[0].as_i64().unwrap()).unwrap(),
                    i32::try_from(c[1].as_i64().unwrap()).unwrap(),
                )
            })
            .collect()
    }

    /// The export's first `rows` votes in time order (a stable sort), each
    /// given the `created` the recorder gave it: the epoch plus its position.
    pub fn votes(&self, export: &Export) -> Vec<Vote> {
        let source = StorageConvention {
            agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
        };
        let text = std::fs::read_to_string(root().join(export.votes_csv)).unwrap();
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().unwrap().split(',').collect();
        let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
        let (time, pid, tid, choice) = (
            at("timestamp"),
            at("voter-id"),
            at("comment-id"),
            at("vote"),
        );
        let mut rows: Vec<(i64, Vote)> = lines
            .filter(|l| !l.is_empty())
            .map(|line| {
                let cells: Vec<&str> = line.split(',').collect();
                let t: i64 = cells[time].parse().unwrap();
                let vote = Vote {
                    pid: Pid(cells[pid].parse().unwrap()),
                    tid: Tid(cells[tid].parse().unwrap()),
                    choice: source.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                    created: 0,
                };
                (t, vote)
            })
            .collect();
        rows.sort_by_key(|(t, _)| *t);
        let epoch = self.header["epoch_ms"].as_i64().unwrap();
        let recorded = usize::try_from(self.header["rows"].as_u64().unwrap()).unwrap();
        assert!(rows.len() >= recorded);
        rows.into_iter()
            .take(recorded)
            .enumerate()
            .map(|(i, (_, v))| Vote {
                created: epoch + i as i64,
                ..v
            })
            .collect()
    }
}

pub struct Db {
    pub name: String,
    pub su: Client,
}

impl Db {
    pub fn new() -> Self {
        ensure_template();
        let name = format!("o_{}", Uuid::new_v4().simple());
        {
            let _serial = BUILT.lock().unwrap_or_else(|e| e.into_inner());
            let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
            let mut tries = 0;
            while let Err(e) =
                admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
            {
                tries += 1;
                assert!(tries < 100, "{e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        let su = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        Db { name, su }
    }

    /// The math job daemon's worker, as `polis-jobs` builds it, keeping one
    /// result of each kind.
    pub fn worker(&self) -> math::Worker {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            (
                "POLIS_JOBS_MATH_KINDS",
                "math_pca,math_kmeans,math_repness".to_owned(),
            ),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
            ("POLIS_JOBS_MATH_KEEP_RESULTS", "1".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let cfg = match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        };
        math::start(&cfg, Steps::built()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// The observer's connection: the math login, read-only by default as
    /// the program sets it.
    pub fn observer_client(&self) -> anyhow::Result<Client> {
        let mut config: postgres::Config = url_for(&self.name, LOGIN).parse()?;
        config.options("-c default_transaction_read_only=on");
        Ok(config.connect(NoTls)?)
    }

    pub fn store_votes(&mut self, votes: &[Vote]) {
        let mut tx = self.su.transaction().unwrap();
        let insert = tx
            .prepare("INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,$3,$4,$5)")
            .unwrap();
        for v in votes {
            let stored = StorageConvention::CURRENT.encode(v.choice) as i16;
            tx.execute(&insert, &[&ZID, &v.pid.0, &v.tid.0, &stored, &v.created])
                .unwrap();
        }
        tx.commit().unwrap();
    }

    /// Comments as the server stores a participant's comment, then, where the
    /// export records a moderation, with the server's moderation statement.
    pub fn store_comments(&mut self, comments: &[(i32, i32)]) {
        let mut tx = self.su.transaction().unwrap();
        let add = tx
            .prepare(
                "INSERT INTO comments(pid, zid, txt, velocity, active, mod, uid, anon, is_seed)
                 SELECT p.pid, p.zid, $2, 1, true, 0, p.uid, false, false
                 FROM participants p WHERE p.zid = $1 RETURNING tid",
            )
            .unwrap();
        for (tid, _) in comments {
            let text = format!("generated comment {tid}");
            let got: i32 = tx.query_one(&add, &[&ZID, &text]).unwrap().get(0);
            assert_eq!(got, *tid, "the database numbered a comment {got}");
        }
        tx.commit().unwrap();
        for (tid, moderation) in comments {
            if *moderation != 0 {
                self.moderate(*tid, *moderation);
            }
        }
    }

    /// The server's moderation statement.
    pub fn moderate(&mut self, tid: i32, moderation: i32) {
        self.su
            .execute(
                "UPDATE comments SET active = $1, mod = $2, is_meta = false,
                 modified = now_as_millis() WHERE zid = $3 AND tid = $4",
                &[&(moderation >= 0), &moderation, &ZID, &tid],
            )
            .unwrap();
    }

    /// Python's update `tick` with the document `data` as written.
    pub fn python_document(&mut self, tick: i64, t: i64, data: &Value) {
        self.su
            .execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3,$4,$5,1,$6)
                 ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
                   last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
                   modified=EXCLUDED.modified",
                &[&ZID, &LABEL, data, &t, &tick, &(100 + tick)],
            )
            .unwrap();
    }

    pub fn count(&mut self, sql: &str) -> i64 {
        self.su.query_one(sql, &[]).unwrap().get(0)
    }

    /// Every stored result's (kind, tick, output digest), in that order.
    pub fn results(&mut self) -> Vec<(String, i64, String)> {
        self.su
            .query(
                "SELECT c.kind, r.order_key, r.output_sha256 FROM math_job_results r
                 JOIN math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id
                 ORDER BY r.order_key, c.kind",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }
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

pub fn math_settings() -> MathSettings {
    MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    }
}

pub fn observer_settings() -> Settings {
    Settings {
        env: ENV.into(),
        math_env: LABEL.into(),
        bounds: Bounds::default(),
        timeouts: Timeouts::default(),
    }
}

/// Admission passes and worker passes until nothing is admitted and nothing
/// is ready; every job must succeed. The jobs that ran, in order.
pub fn drive(w: &mut math::Worker) -> Vec<Uuid> {
    let s = math_settings();
    let mut ran = Vec::new();
    loop {
        let report = w.admit(&s).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let mut any = false;
        while let Pass::Ran { outcome, job_id } = w.pass().unwrap() {
            assert_eq!(outcome, Outcome::Succeeded, "job {job_id}");
            any = true;
            ran.push(job_id);
        }
        if report.admitted().is_empty() && !any {
            return ran;
        }
    }
}

/// A recording replayed update by update through the math job daemon's
/// worker, with the daemon's removal pass after each update as its loop runs
/// it.
pub struct Replay<'a> {
    pub recording: &'a Recording,
    pub db: Db,
    pub w: math::Worker,
    /// The daemon's own lines (`math_shadow_observation`), as it writes them.
    pub daemon_lines: Arc<Mutex<Vec<String>>>,
    votes: Vec<Vote>,
    comments: Vec<(i32, i32)>,
    rows_stored: usize,
    comments_stored: usize,
    /// The comments Python had polled at its last moderation read.
    pub comments_polled: usize,
    retention: RetentionState,
}

impl<'a> Replay<'a> {
    pub fn new(recording: &'a Recording, export: &Export) -> Self {
        let db = Db::new();
        let mut w = db.worker();
        let daemon_lines = Arc::new(Mutex::new(Vec::new()));
        let to = daemon_lines.clone();
        w.observations_to(Box::new(move |l| to.lock().unwrap().push(l.to_owned())));
        Self {
            recording,
            db,
            w,
            daemon_lines,
            votes: recording.votes(export),
            comments: recording.comments(),
            rows_stored: 0,
            comments_stored: 0,
            comments_polled: 0,
            retention: RetentionState::default(),
        }
    }

    /// The database comes to hold what it held at `update`, and Python
    /// writes its document of it.
    pub fn python_writes(&mut self, update: &Update) {
        assert!(update.db_rows >= self.rows_stored && update.db_comments >= self.comments_stored);
        let comments = self.comments[self.comments_stored..update.db_comments].to_vec();
        self.db.store_comments(&comments);
        self.comments_stored = update.db_comments;
        let votes = self.votes[self.rows_stored..update.db_rows].to_vec();
        self.db.store_votes(&votes);
        self.rows_stored = update.db_rows;
        if update.kind == "m" || update.update == 0 {
            self.comments_polled = update.db_comments;
        }
        self.db
            .python_document(update.update, update.t, &update.document);
    }

    /// The daemon runs until it has nothing left to do, then its removal
    /// pass; the jobs that ran.
    pub fn daemon_runs(&mut self) -> Vec<Uuid> {
        let ran = drive(&mut self.w);
        let keep = KeepResults::Newest(std::num::NonZeroUsize::new(1).unwrap());
        let policy = PassPolicy {
            pass_limit: Duration::from_secs(3600),
            ..PassPolicy::new(keep)
        };
        let (report, _) = self
            .w
            .retain_pass(
                ENV,
                LABEL,
                ZID,
                policy,
                &mut self.retention,
                &mut Pace::none(),
            )
            .unwrap();
        assert!(
            matches!(
                report.outcome,
                PassOutcome::Completed | PassOutcome::NoChains
            ),
            "{:?}",
            report.outcome
        );
        ran
    }

    /// One update: Python's document, then the daemon.
    pub fn update(&mut self, n: usize) -> Update {
        let update = self.recording.update(n);
        self.python_writes(&update);
        let ran = self.daemon_runs();
        assert_eq!(ran.len(), 3, "update {n}: one job of each kind");
        update
    }

    /// The daemon's own line of the representativeness job it ran last.
    pub fn daemon_line(&self) -> Value {
        let lines = self.daemon_lines.lock().unwrap();
        serde_json::from_str(lines.last().expect("the daemon wrote no line")).unwrap()
    }

    /// One sample by the observer, through the library, on the math login.
    pub fn sample(&self, observer: &mut Observer, settings: &Settings) -> Option<Value> {
        observer
            .observe(settings, ZID, || self.db.observer_client())
            .map(|l| {
                assert!(
                    l.len() <= polis_math_observer::MAX_LINE_BYTES && !l.contains('\n'),
                    "{l}"
                );
                serde_json::from_str(&l).unwrap()
            })
    }

    /// Whether the database holds comments Python has not polled.
    pub fn in_moderation_window(&self, update: &Update) -> bool {
        update.db_comments != self.comments_polled
    }
}

/// What a line says: its verdict, and with it the reason of a
/// `not_compared` or the rule and field of a `differs`.
pub fn says(line: &Value) -> String {
    let verdict = line["verdict"].as_str().unwrap();
    match verdict {
        "not_compared" => format!(
            "not_compared({}{})",
            line["reason"].as_str().unwrap(),
            line["reason_field"]
                .as_str()
                .map(|f| format!(" {f}"))
                .unwrap_or_default()
        ),
        "differs" => format!(
            "differs({} {})",
            line["rule"].as_str().unwrap(),
            line["field"].as_str().unwrap()
        ),
        other => other.to_owned(),
    }
}
