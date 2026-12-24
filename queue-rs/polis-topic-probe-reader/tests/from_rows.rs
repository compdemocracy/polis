//! The reader against a throwaway PostgreSQL 17 carrying the release
//! migration chain, on runs stored the way the job system stores them: a
//! Postgres writer run admitted (`pd_writer_admit`) and claimed
//! (`pq_claim`); the attempt directory Python leaves (the family files, the
//! embeddings spool and its output manifest, made here with Python's own
//! `json.dumps` the way `canonical_bytes` makes it) staged by the job
//! daemon's own `stage_writer_results` (families, embeddings, seal, sealed
//! manifest); the attempt's standard output and error stored through the
//! daemon's `LogBuffer` and `insert_logs`, then the sealed manifest's row;
//! the exit confirmed and the run finalized. The bytes the test wrote are
//! the capture the reader's directory is held to.
//!
//! The run's content is the generated contract directory
//! (`tests/fixtures/contract/directory`): 300 public comments, their
//! vectors and the five stored families of a Python run of them.
//!
//! Needs `--features db-tests`, POLIS_JOBS_TEST_DATABASE_URL (a superuser URL
//! to a throwaway cluster on a loopback address) and python3
//! (POLIS_JOBS_TEST_PYTHON to name another).
#![cfg(feature = "db-tests")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use flate2::read::GzDecoder;
use polis_queue_adapter::jobs::child::Claim;
use polis_queue_adapter::jobs::config::TransportKind;
use polis_queue_adapter::jobs::embedding::{self, Row};
use polis_queue_adapter::jobs::graph;
use polis_queue_adapter::jobs::logs::LogBuffer;
use polis_queue_adapter::jobs::manifest;
use polis_queue_adapter::jobs::rpc::Rpc;
use polis_queue_adapter::jobs::transport::Connector;
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use uuid::Uuid;

const ENV: &str = "test";
const ZID: i32 = 1001;
const SCOPE: &str = "delphi";
const RULE: &str = "participant_visible/1";
const MODEL: &str = "generated-model";
const DIMS: u16 = 384;
/// The release chain creates cluster-wide roles: databases are made one at
/// a time.
static MIGRATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .expect("POLIS_JOBS_TEST_DATABASE_URL is required with --features db-tests")
}

fn url_for(db: &str, user: &str) -> String {
    let mut config: postgres::Config = admin_url().parse().unwrap();
    config.dbname(db).user(user);
    let host = match &config.get_hosts()[0] {
        postgres::config::Host::Tcp(h) => h.clone(),
        #[allow(unreachable_patterns)]
        _ => "127.0.0.1".into(),
    };
    let port = config.get_ports().first().copied().unwrap_or(5432);
    format!("postgresql://{user}@{host}:{port}/{db}")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contract")
}

fn gunzip(path: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    GzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_end(&mut out)
        .unwrap();
    out
}

/// The generated contract directory's content.
struct Content {
    families: Vec<(String, String)>,
    rows: Vec<Row>,
    texts: Vec<(i32, String)>,
}

fn content() -> Content {
    let dir = fixtures().join("directory");
    let families = polis_topic_probe_reader::run::FAMILIES
        .iter()
        .map(|f| {
            let wire = String::from_utf8(gunzip(&dir.join(format!("{f}.jsonl.gz")))).unwrap();
            ((*f).to_owned(), wire)
        })
        .collect();
    let (model, dims, rows) =
        embedding::read_spool(&gunzip(&dir.join("embeddings.spool.gz"))).unwrap();
    assert_eq!((model.as_str(), dims), (MODEL, DIMS));
    let comments: Value = serde_json::from_slice(&gunzip(&dir.join("comments.json.gz"))).unwrap();
    let texts = comments
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["tid"].as_i64().unwrap() as i32,
                c["txt"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    Content {
        families,
        rows,
        texts,
    }
}

/// Python's own bytes for a value: `canonical_bytes` in
/// `delphi/polismath/job_child/__init__.py`.
fn python_bytes(v: &Value) -> Vec<u8> {
    let python = std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let mut child = Command::new(python)
        .args([
            "-I",
            "-c",
            "import json,sys\nv=json.load(sys.stdin)\nsys.stdout.buffer.write((json.dumps(v, sort_keys=True, separators=(',', ':'), ensure_ascii=False, allow_nan=False) + '\\n').encode('utf-8'))",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(v).unwrap())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    out.stdout
}

struct Db {
    name: String,
    queue: String,
    text: String,
}

impl Db {
    fn new() -> Self {
        let id = Uuid::new_v4().simple().to_string();
        let name = format!("probe_{}", &id[..16]);
        let queue = format!("probe_queue_{}", &id[..12]);
        let text = format!("probe_text_{}", &id[..12]);
        let _one = MIGRATE.lock().unwrap_or_else(|e| e.into_inner());
        Client::connect(&admin_url(), NoTls)
            .unwrap()
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        let dsn = url_for(&name, "postgres");
        let root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server/postgres/migrations");
        let release = polis_migrate::load(&root).unwrap();
        let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        let mut admin = Client::connect(&dsn, NoTls).unwrap();
        admin
            .batch_execute(&format!(
                "CREATE ROLE {queue} LOGIN; GRANT polis_queue_executor TO {queue};
                 CREATE ROLE {text} LOGIN; GRANT polis_topic_report_reader TO {text};
                 INSERT INTO users(uid,hname) VALUES(1,'generated probe owner');
                 INSERT INTO conversations(zid,owner,topic) VALUES({ZID},1,'generated probe proof');
                 INSERT INTO delphi_embedding_models VALUES(3,'{MODEL}',{DIMS});"
            ))
            .unwrap();
        // The comments the server would have stored: their text is all the
        // reader reads of them.
        let mut tx = admin.transaction().unwrap();
        tx.batch_execute("SET LOCAL session_replication_role = replica")
            .unwrap();
        for (tid, txt) in content().texts {
            tx.execute(
                "INSERT INTO comments(tid,zid,pid,uid,txt) VALUES($1,$2,0,1,$3)",
                &[&tid, &ZID, &txt],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        Db { name, queue, text }
    }

    fn admin(&self) -> Client {
        Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
    }

    fn executor(&self) -> Client {
        Client::connect(&url_for(&self.name, &self.queue), NoTls).unwrap()
    }

    fn rpc(&self) -> Rpc {
        let connector = Connector::from_parts(
            &url_for(&self.name, &self.queue),
            &TransportKind::Loopback,
            None,
            "probe-reader-test",
        )
        .unwrap();
        Rpc::new(Arc::new(connector), ENV)
    }

    /// Row counts of the tables a run is stored in, to show the reader left
    /// them as they were.
    fn counts(&self) -> Vec<i64> {
        let mut admin = self.admin();
        [
            "polis_queue_logs",
            "polis_queue_attempts",
            "delphi_jobs",
            "delphi_artifacts",
            "delphi_result_batches",
            "delphi_result_families",
            "delphi_embedding_sets",
            "delphi_comment_embeddings",
            "comments",
        ]
        .iter()
        .map(|t| {
            admin
                .query_one(&format!("SELECT count(*) FROM public.{t}"), &[])
                .unwrap()
                .get(0)
        })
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
            let _ = admin.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.queue));
            let _ = admin.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.text));
        }
    }
}

/// What one run stores, and what the test keeps of it.
struct Spec {
    job: Uuid,
    run: Uuid,
    attempt: Uuid,
    families: Vec<(String, String)>,
    rows: Vec<Row>,
    models: Value,
    /// The attempt's standard output, in order (step lines included).
    stdout: Vec<String>,
    /// The step lines' tree count: a value, null, or no key at all.
    trees: Option<Value>,
    /// Step lines to store instead of the two made from the fields above.
    steps: Option<Vec<String>>,
}

impl Spec {
    fn new(c: &Content) -> Self {
        Spec {
            job: Uuid::new_v4(),
            run: Uuid::new_v4(),
            attempt: Uuid::new_v4(),
            families: c.families.clone(),
            rows: c.rows.clone(),
            models: json!({"embed": MODEL, "topic": "mots-cl\u{e9}s", "narrative": null,
                           "cluster": "umap+evoc", "cluster_seed": 42}),
            stdout: Vec::new(),
            trees: Some(json!(8)),
            steps: None,
        }
    }

    /// The two step lines Python prints for this attempt.
    fn step_lines(&self) -> Vec<String> {
        if let Some(steps) = &self.steps {
            return steps.clone();
        }
        let n = self.rows.len();
        let umap = json!({"attempt_id": self.attempt.to_string(), "job_id": self.job.to_string(),
                          "n_comments": n, "peak_rss_mb": 812.4, "peak_scope": "sampled",
                          "process_peak_rss_mb": 905.2, "seconds": 2.311, "status": "ok", "step": "umap"});
        let mut evoc = json!({"attempt_id": self.attempt.to_string(), "clusters": [13, 5],
                              "fallback": false, "job_id": self.job.to_string(), "layers": 2,
                              "n_comments": n, "seconds": 0.874, "status": "ok", "step": "evoc"});
        if let Some(trees) = &self.trees {
            evoc["n_trees"] = trees.clone();
        }
        vec![
            format!("delphi_step/1 {umap}"),
            format!("delphi_step/1 {evoc}"),
        ]
    }
}

/// What a stored run left: the capture.
struct Stored {
    job: Uuid,
    attempt: Uuid,
    run: Uuid,
    spool: Vec<u8>,
    /// The manifest as Python wrote it, and as the daemon sealed it.
    python: Vec<u8>,
    sealed: String,
}

/// Stores one run the way the job system stores a Postgres writer run.
fn store(db: &Db, spec: &Spec) -> Stored {
    let mut ex = db.executor();
    let key = format!("probe-{}", spec.job);
    let config = json!({"selection": RULE, "result_backend": "postgres", "result_scope": SCOPE});
    let reply: Value = ex
        .query_one(
            "SELECT pd_writer_admit($1,$2,$3,'generated-test',$4,$5,$6,$7,'delphi_full_pipeline',NULL,$8,repeat('b',40))",
            &[&ENV, &ZID, &SCOPE, &key, &sha(key.as_bytes()), &spec.job, &spec.run, &config],
        )
        .unwrap()
        .get(0);
    assert_eq!(reply["outcome"], "enqueued", "{reply}");
    let owner = Uuid::new_v4();
    let claimed: Value = ex
        .query_one(
            "SELECT pq_claim($1,1::smallint,$2,$3,60,'delphi')",
            &[&ENV, &owner, &spec.attempt],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        claimed["job_id"],
        spec.job.to_string().as_str(),
        "{claimed}"
    );
    let epoch: i64 = claimed["lease_epoch"]
        .as_i64()
        .unwrap_or_else(|| claimed["lease_epoch"].as_str().unwrap().parse().unwrap());
    let claim = Claim {
        env: ENV.into(),
        job_id: spec.job.to_string(),
        run_id: spec.run.to_string(),
        attempt_id: spec.attempt.to_string(),
        owner_id: owner.to_string(),
        lease_epoch: epoch.to_string(),
        stage: "delphi_full_pipeline".into(),
    };

    // The attempt directory as Python leaves it.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("attempt-{}", spec.attempt));
    std::fs::create_dir_all(&dir).unwrap();
    let mut family_spool = serde_json::Map::new();
    for (family, wire) in &spec.families {
        std::fs::write(dir.join(format!("{family}.jsonl")), wire).unwrap();
        family_spool.insert(
            family.clone(),
            json!({"file": format!("{family}.jsonl"), "sha256": sha(wire.as_bytes())}),
        );
    }
    let spool = embedding::write_spool(MODEL, DIMS, &spec.rows).unwrap();
    std::fs::write(dir.join("embeddings.spool"), &spool).unwrap();
    let original = json!({
        "schema": "polis-jobs.output-manifest/2",
        "job_id": spec.job.to_string(), "attempt_id": spec.attempt.to_string(),
        "stage": "delphi_full_pipeline", "phase": "run", "outcome": "succeeded",
        "inputs": {"math_env": null, "math_tick": null, "math_caching_tick": null,
                   "comment_set_sha256": null, "vote_hwm": null},
        "outputs": [], "models": spec.models,
        "cost": {"llm_tokens_in": null, "llm_tokens_out": null, "provider_batches": null},
        "recheck_after": null, "duration_ms": 5,
        "family_spool": family_spool,
        "embedding_spool": {"file": "embeddings.spool", "sha256": sha(&spool), "model": MODEL,
                            "dims": DIMS, "rows": spec.rows.len()},
    });
    let python = python_bytes(&original);
    std::fs::write(dir.join("output-manifest.json"), &python).unwrap();

    // The daemon's staging: families, embeddings, seal, sealed manifest.
    let mut rpc = db.rpc();
    let validated = manifest::validate(
        Some(&python),
        &claim.job_id,
        &claim.attempt_id,
        &claim.stage,
    )
    .unwrap();
    let sealed = graph::stage_writer_results(&mut rpc, &claim, &dir, validated, true).unwrap();
    assert_eq!(
        std::fs::read(dir.join("output-manifest.json")).unwrap(),
        sealed.text.as_bytes()
    );

    // The attempt's output, as the daemon stores it, then the manifest row.
    let mut buffer = LogBuffer::new(100_000, 64 << 20);
    buffer.push("stdout", "DELPHI_STAGE=delphi_full_pipeline");
    for line in spec.stdout.iter().cloned().chain(spec.step_lines()) {
        buffer.push("stdout", &line);
    }
    buffer.push("stderr", "generated log line");
    buffer.push(
        "stderr",
        &format!(
            "polis-jobs child: manifest written outcome=succeeded bytes={} sha256={}",
            python.len(),
            sha(&python)
        ),
    );
    let rows = buffer.take();
    let refs: Vec<(i64, &str, &str)> = rows
        .iter()
        .map(|r| (r.seq, r.stream, r.line.as_str()))
        .collect();
    rpc.insert_logs(spec.attempt, &refs).unwrap();
    let row = buffer.manifest_row(&sealed.text);
    rpc.insert_logs(spec.attempt, &[(row.seq, row.stream, row.line.as_str())])
        .unwrap();
    let exit: Value = ex
        .query_one(
            "SELECT pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL::text,true)",
            &[&ENV, &spec.job, &owner, &spec.attempt, &epoch],
        )
        .unwrap()
        .get(0);
    assert_eq!(exit["outcome"], "exit_confirmed", "{exit}");
    let done: Value = ex
        .query_one(
            "SELECT pq_finalize($1,$2,$3,$4,$5,'file:///generated/output-manifest.json',$6)",
            &[
                &ENV,
                &spec.job,
                &owner,
                &spec.attempt,
                &epoch,
                &sealed.sha256,
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(done["outcome"], "succeeded", "{done}");
    let _ = std::fs::remove_dir_all(&dir);
    Stored {
        job: spec.job,
        attempt: spec.attempt,
        run: spec.run,
        spool,
        python,
        sealed: sealed.text,
    }
}

struct Reader {
    code: Option<i32>,
    lines: Vec<Value>,
    stderr: String,
    out: PathBuf,
}

impl Reader {
    fn run_line(&self, job: &Uuid) -> &Value {
        self.lines
            .iter()
            .find(|l| l["job_id"] == job.to_string().as_str())
            .unwrap_or_else(|| panic!("no line for {job}: {:?} {}", self.lines, self.stderr))
    }
    fn file(&self, job: &Uuid, name: &str) -> Vec<u8> {
        std::fs::read(self.out.join(job.to_string()).join(name)).unwrap()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.out);
    }
}

/// The reader as an operator starts it, with the two logins.
fn reader(db: &Db, queue: &str, text: &str, extra: &[&str]) -> Reader {
    let out =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("probe-out-{}", Uuid::new_v4()));
    let mut args: Vec<String> = vec![
        "--env".into(),
        ENV.into(),
        "--conversation".into(),
        ZID.to_string(),
        "--embedding-model".into(),
        MODEL.into(),
        "--out".into(),
        out.display().to_string(),
    ];
    args.extend(extra.iter().map(|s| (*s).to_owned()));
    let run = Command::new(env!("CARGO_BIN_EXE_polis-topic-probe-reader"))
        .args(&args)
        .env_clear()
        .env("TOPIC_PROBE_QUEUE_DATABASE_URL", url_for(&db.name, queue))
        .env("TOPIC_PROBE_TEXT_DATABASE_URL", url_for(&db.name, text))
        .env("TOPIC_PROBE_TRANSPORT", "loopback")
        .output()
        .unwrap();
    let stdout = String::from_utf8(run.stdout).unwrap();
    Reader {
        code: run.status.code(),
        lines: stdout
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect(),
        stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
        out,
    }
}

fn read(db: &Db, max: &str) -> Reader {
    reader(db, &db.queue, &db.text, &["--max-comments", max])
}

/// The request the job daemon writes for a stored run, from the capture.
fn daemon_request(s: &Stored, spec: &Spec, comments_sha: &str) -> String {
    let families: serde_json::Map<String, Value> = spec
        .families
        .iter()
        .map(|(f, wire)| {
            (
                f.clone(),
                json!({"file": format!("{f}.jsonl"), "sha256": sha(wire.as_bytes())}),
            )
        })
        .collect();
    json!({
        "schema": "polis-jobs.topic-compare-request/2",
        "env": ENV, "job_id": s.job.to_string(), "run_id": s.run.to_string(),
        "attempt_id": s.attempt.to_string(),
        "embeddings": {"file": "embeddings.spool", "sha256": sha(&s.spool), "model": MODEL,
                       "dims": DIMS, "rows": spec.rows.len()},
        "families": families,
        "comments": {"file": "inputs/comments.json", "sha256": comments_sha},
        "manifest": {"file": "output-manifest.json", "sha256": sha(s.sealed.as_bytes())},
        "python_comments": spec.rows.len(), "python_comments_source": "umap_step",
        "python_comments_missing": null,
        "evoc_trees": 8, "evoc_trees_source": "evoc_step", "evoc_trees_missing": null,
        "time_limit_ms": 120000, "memory_limit_bytes": 1073741824u64,
    })
    .to_string()
}

#[test]
fn a_straight_run_is_rebuilt_byte_for_byte_and_nothing_is_written_to_the_database() {
    let db = Db::new();
    let c = content();
    let spec = Spec::new(&c);
    let stored = store(&db, &spec);
    let before = db.counts();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let line = r.run_line(&stored.job);
    assert_eq!(line["outcome"], "request", "{line}");
    assert_eq!(line["attempt_id"], stored.attempt.to_string().as_str());
    assert_eq!(line["texts_total"], 300);
    assert_eq!(line["texts_bound"], 300);
    assert_eq!(db.counts(), before, "the reader wrote to the database");

    // Every file is the capture's bytes.
    assert_eq!(r.file(&stored.job, "embeddings.spool"), stored.spool);
    for (family, wire) in &spec.families {
        assert_eq!(
            r.file(&stored.job, &format!("{family}.jsonl")),
            wire.as_bytes(),
            "{family}"
        );
    }
    assert_eq!(
        r.file(&stored.job, "output-manifest.json"),
        stored.sealed.as_bytes()
    );
    let comments = r.file(&stored.job, "inputs/comments.json");
    let parsed: Value = serde_json::from_slice(&comments).unwrap();
    let texts: Vec<(i32, String)> = parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(c["zid"], ZID);
            (
                c["tid"].as_i64().unwrap() as i32,
                c["txt"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(texts, c.texts);
    assert_eq!(
        String::from_utf8(r.file(&stored.job, "topic-compare-request.json")).unwrap(),
        daemon_request(&stored, &spec, &sha(&comments))
    );
    // The manifest Python wrote is the sealed one less its batch and plus its
    // two spools: the receipt it printed is what the reader proved.
    let sealed: Value = serde_json::from_str(&stored.sealed).unwrap();
    assert!(sealed.get("results").is_some() && sealed.get("family_spool").is_none());
    assert!(!stored.python.is_empty());

    // Above the bound, the same run is declined before its vectors are read.
    let small = read(&db, "299");
    assert_eq!(small.code, Some(0), "{}", small.stderr);
    assert_eq!(small.run_line(&stored.job)["reason"], "above_max_comments");
    assert!(!small.out.join(stored.job.to_string()).exists());
}

#[test]
fn the_contract_fixture_s_request_is_made_from_rows() {
    let db = Db::new();
    let c = content();
    let mut spec = Spec::new(&c);
    spec.job = Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap();
    spec.run = Uuid::parse_str("00000000-0000-4000-8000-000000000002").unwrap();
    spec.attempt = Uuid::parse_str("00000000-0000-4000-8000-000000000003").unwrap();
    spec.models = json!({"embed": MODEL, "topic": null, "narrative": null,
                         "cluster": "umap+evoc", "cluster_seed": 42});
    // The step lines Python printed: the fixture's, byte for byte.
    let fixture_steps = std::fs::read_to_string(fixtures().join("step-lines.txt")).unwrap();
    spec.steps = Some(fixture_steps.lines().map(str::to_owned).collect());
    let stored = store(&db, &spec);

    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&stored.job)["outcome"], "request");
    let made = String::from_utf8(r.file(&stored.job, "topic-compare-request.json")).unwrap();
    let fixture = std::fs::read_to_string(fixtures().join("request.json")).unwrap();
    let made_v: Value = serde_json::from_str(&made).unwrap();
    let fixture_v: Value = serde_json::from_str(&fixture).unwrap();
    // Two digests are the reader's own: the comments file it writes (the
    // text login reads a comment's text, not the rest of the bundle's row),
    // and the sealed manifest (a writer run is finalized only with a manifest
    // that carries its batch, which the fixture's stand-in manifest does not).
    let ours_comments = made_v["comments"]["sha256"].as_str().unwrap();
    let ours_manifest = made_v["manifest"]["sha256"].as_str().unwrap();
    let expected = fixture
        .replace(
            fixture_v["comments"]["sha256"].as_str().unwrap(),
            ours_comments,
        )
        .replace(
            fixture_v["manifest"]["sha256"].as_str().unwrap(),
            ours_manifest,
        );
    assert_eq!(made, expected, "every other byte is the fixture's");
    assert_eq!(made_v["embeddings"], fixture_v["embeddings"]);
    assert_eq!(made_v["families"], fixture_v["families"]);
    // The manifest the reader wrote names the fixture's job, attempt and seed.
    let manifest: Value =
        serde_json::from_slice(&r.file(&stored.job, "output-manifest.json")).unwrap();
    let stand_in: Value = serde_json::from_slice(
        &std::fs::read(fixtures().join("directory/output-manifest.json")).unwrap(),
    )
    .unwrap();
    for key in ["job_id", "attempt_id", "outcome", "schema", "stage"] {
        assert_eq!(manifest[key], stand_in[key], "{key}");
    }
    assert_eq!(
        manifest["models"]["cluster_seed"],
        stand_in["models"]["cluster_seed"]
    );
    assert_eq!(r.run_line(&stored.job)["texts_bound"], 300);
}

#[test]
fn a_changed_vector_under_a_valid_set_digest_is_not_compared() {
    let db = Db::new();
    let c = content();
    // An earlier run stored another vector for the same comment and text.
    let mut earlier = Spec::new(&c);
    earlier.rows[0].vector[0] = f32::from_bits(earlier.rows[0].vector[0].to_bits() ^ 1);
    let first = store(&db, &earlier);
    // This run's Python embedded the fixture's vector; the table kept the
    // earlier one (a stored row is never replaced), so the set's digest is
    // right for what it holds and its rows are not what Python laid out.
    let later = Spec::new(&c);
    let second = store(&db, &later);
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&first.job)["outcome"], "request");
    let line = r.run_line(&second.job);
    assert_eq!(line["outcome"], "not_compared", "{line}");
    assert_eq!(line["reason"], "receipt_mismatch", "{line}");
    assert!(!r.out.join(second.job.to_string()).exists());
}

#[test]
fn a_step_line_of_another_attempt_or_any_key_twice_is_not_compared() {
    let db = Db::new();
    let c = content();
    // The evoc line names another attempt.
    let mut foreign = Spec::new(&c);
    let other = Uuid::new_v4();
    foreign.stdout.push(format!(
        "delphi_step/1 {}",
        json!({"attempt_id": other.to_string(), "job_id": foreign.job.to_string(),
               "n_comments": 300, "n_trees": 8, "status": "ok", "step": "evoc"})
    ));
    let foreign = store(&db, &foreign);
    // A step line names a key twice.
    let mut twice = Spec::new(&c);
    twice.stdout.push(format!(
        r#"delphi_step/1 {{"attempt_id":"{a}","job_id":"{j}","n_comments":300,"n_comments":3,"status":"ok","step":"umap"}}"#,
        a = twice.attempt,
        j = twice.job
    ));
    let twice = store(&db, &twice);
    // A stored family's row names a key twice (Postgres's jsonb copy of the
    // row keeps one; the codec file the program reads keeps both).
    let mut family = Spec::new(&c);
    let at = family
        .families
        .iter()
        .position(|(f, _)| f == "Delphi_CommentClustersFeatures")
        .unwrap();
    let wire = family.families[at].1.clone();
    let mut lines: Vec<String> = wire.lines().map(str::to_owned).collect();
    lines[1] = lines[1].replacen('{', r#"{"conversation_id":{"S":"1001"},"#, 1);
    family.families[at].1 = lines.join("\n") + "\n";
    let family = store(&db, &family);

    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&foreign.job)["reason"], "step_identity");
    assert_eq!(r.run_line(&twice.job)["reason"], "duplicate_key");
    assert_eq!(r.run_line(&family.job)["reason"], "duplicate_key");
    assert_eq!(r.lines.last().unwrap()["requests"], 0);
}

#[test]
fn a_missing_or_null_tree_count_is_said_in_the_request() {
    let db = Db::new();
    let c = content();
    let mut unrecorded = Spec::new(&c);
    unrecorded.trees = None;
    let unrecorded = store(&db, &unrecorded);
    let mut null = Spec::new(&c);
    null.trees = Some(Value::Null);
    let null = store(&db, &null);
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for (stored, word) in [(&unrecorded, "unrecorded"), (&null, "null")] {
        assert_eq!(r.run_line(&stored.job)["outcome"], "request");
        let request: Value =
            serde_json::from_slice(&r.file(&stored.job, "topic-compare-request.json")).unwrap();
        assert_eq!(request["evoc_trees"], Value::Null);
        assert_eq!(request["evoc_trees_source"], Value::Null);
        assert_eq!(request["evoc_trees_missing"], word);
        assert_eq!(request["python_comments"], 300);
    }
}

#[test]
fn a_login_that_can_write_or_lacks_a_privilege_is_refused_before_anything_is_read() {
    let db = Db::new();
    let c = content();
    let stored = store(&db, &Spec::new(&c));
    let refused = |r: &Reader, what: &str| {
        assert_eq!(r.code, Some(3), "{}", r.stderr);
        assert!(r.stderr.contains(what), "{}", r.stderr);
        assert!(r.lines.is_empty());
        assert!(!r.out.exists(), "nothing is written");
    };
    // The superuser can write everything.
    refused(
        &reader(&db, "postgres", &db.text, &["--max-comments", "1000"]),
        "the queue login is a superuser",
    );
    // A text login that may change a comment.
    db.admin()
        .batch_execute(&format!("GRANT UPDATE(txt) ON comments TO {}", db.text))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login can write a column of public.comments",
    );
    db.admin()
        .batch_execute(&format!(
            "REVOKE UPDATE(txt) ON comments FROM {t}; GRANT INSERT ON comments TO {t}",
            t = db.text
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login can write public.comments",
    );
    // A login with no read of the texts, and the queue login in its place.
    refused(
        &reader(&db, &db.queue, &db.queue, &["--max-comments", "1000"]),
        "must name two logins",
    );
    db.admin()
        .batch_execute(&format!(
            "REVOKE INSERT ON comments FROM {t}; REVOKE polis_topic_report_reader FROM {t}",
            t = db.text
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login lacks SELECT on public.comments.zid",
    );
    // A queue login without the run record.
    db.admin()
        .batch_execute(&format!(
            "GRANT polis_topic_report_reader TO {t}; REVOKE polis_queue_executor FROM {q}; \
             GRANT SELECT ON delphi_result_jobs TO {q}",
            t = db.text,
            q = db.queue
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the queue login lacks EXECUTE on public.pd_run_record(text,uuid)",
    );
    // Put back, the same logins read the run.
    db.admin()
        .batch_execute(&format!(
            "REVOKE SELECT ON delphi_result_jobs FROM {q}; GRANT polis_queue_executor TO {q}",
            q = db.queue
        ))
        .unwrap();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&stored.job)["outcome"], "request");
}
