//! The three math steps (PCA, k-means, representativeness) run by the math
//! worker mode in process, against a throwaway PostgreSQL 17 holding the
//! repository's whole release chain (applied by the migration runner), on
//! the public vw export replayed as live votes of a made-up conversation
//! (zid 1). Every valid vote is stored as
//! `StorageConvention::CURRENT.encode(choice)`, decoded from the export by
//! the contracts' own decoder with the export's declared agree value; no
//! sign is spelled here.
//!
//! The certified path is the crate's `math-chain` binary: each step's stored
//! bytes must equal, bit for bit, what that binary computes for the same
//! update from the same votes and the same carried state (its `state`, read
//! back and written through the library's stored forms; the
//! representativeness the library computes from the binary's carried
//! state). Set `POLIS_MATH_CHAIN_BIN` to the built binary
//! (`cargo build -p polis-pca-kmeans --bin math-chain`).
//!
//! Run with `--features jobs-integration`, `POLIS_JOBS_TEST_DATABASE_URL` (a
//! superuser DSN on a loopback port) and `POLIS_MATH_CHAIN_BIN`.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_pca_kmeans::kmeans::{Point, vote_counts_before_moderation};
use polis_pca_kmeans::repness::{repness, unfold_groups};
use polis_pca_kmeans::state::{
    read_kmeans, read_pca, read_repness, write_kmeans, write_pca, write_repness,
};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, Vote, fold, project};
use polis_queue_adapter::{
    jobs::{
        config::{self, Load},
        math::{
            self, MathKind, Outcome, Pass, Read, Step, StepFailure, Steps,
            admission::RESEED,
            due::MathSettings,
            observe::{
                self,
                carried::{self, Carried},
            },
            steps::{MathStep, RunRecord, code_digest},
            store::{self, JobContext, Lease, Output},
        },
    },
    math::votes::{ReadLimits, first_appearance_order, read_votes_up_to},
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const ZID: i32 = 1;
const LOGIN: &str = "polis_math_steps_test";
const TEMPLATE: &str = "math_steps_release";
/// The public vw export (agree = +1 in the export).
const VW_VOTES: &str = include_str!("../polis-pca-kmeans/tests/fixtures/vw/votes.csv");
/// The Python engine's recordings of the same export, replayed in
/// production's order (`make_recorded_witness.py --order production`, see
/// the folder's PROVENANCE.txt), every float as its bits: five updates with
/// moderation, and ten updates across which the chosen k moves from 2 to 3.
const VW_MODERATION: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-moderation-production.json");
const VW_KSWITCH: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-kswitch-production.json");
/// The ten updates of the same export with the production service's
/// restart before update 6 (`--restart-at 6`): the engine restores its
/// stored document and rebuilds its rows from the whole history, and each
/// update records the document it wrote.
const VW_RESTART: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart-production.json");
/// The same export with the restart before update 2 of 5 (`--ticks 5
/// --restart-at 2`) and before update 3 of 10 (`--ticks 10 --restart-at 3`).
const VW_RESTART_2: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart2-production.json");
const VW_RESTART_3: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart3-production.json");
/// Votes get distinct `created` values from here, one millisecond apart in
/// the export's time order, so each update's T is exact.
const EPOCH_MS: i64 = 1_700_000_000_000;
static BUILT: Mutex<bool> = Mutex::new(false);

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

fn root() -> PathBuf {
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
    let release = polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
    let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    drop(runner);
    let mut t = Client::connect(&dsn, NoTls).unwrap();
    t.batch_execute(
        "INSERT INTO users DEFAULT VALUES;
         INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'fixture one' FROM users;",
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

/// The export's votes in time order (a stable sort), each given a distinct
/// `created` in that order.
fn export_votes() -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = VW_VOTES.lines();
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
                choice: export.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                created: 0,
            };
            (t, vote)
        })
        .collect();
    rows.sort_by_key(|(t, _)| *t);
    rows.into_iter()
        .enumerate()
        .map(|(i, (_, v))| Vote {
            created: EPOCH_MS + i as i64,
            ..v
        })
        .collect()
}

/// T of each of `n` updates: the export cut at floor(k * votes / n).
fn cuts(votes: &[Vote], n: usize) -> Vec<i64> {
    (1..=n)
        .map(|k| votes[(k * votes.len()) / n - 1].created)
        .collect()
}

struct Db {
    name: String,
    su: Client,
}

impl Db {
    fn new() -> Self {
        ensure_template();
        let name = format!("s_{}", Uuid::new_v4().simple());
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

    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    fn worker_with(&self, kinds: &str, steps: Steps) -> math::Worker {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            ("POLIS_JOBS_MATH_KINDS", kinds.to_owned()),
            ("POLIS_JOBS_LEASE_SECONDS", "30".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
            ("POLIS_JOBS_POLL_SECONDS", "1".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let cfg = match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        };
        math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// The math worker with the steps built into the binary.
    fn worker(&self) -> math::Worker {
        self.worker_with("math_pca,math_kmeans,math_repness", Steps::built())
    }

    /// Every vote, stored through the convention, one statement each (the
    /// votes trigger keeps one latest row per participant and comment).
    fn store_votes(&mut self, votes: &[Vote]) {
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

    /// Python's update `tick`: its document holds no PCA and no clusters (so
    /// the chain's seed is the engine's cold start) and the moderated-out
    /// set it held.
    fn python_update(&mut self, tick: i64, t: i64, held: &[i32]) {
        self.python_update_listing(tick, t, held, &[]);
    }

    /// The same, with the `in-conv` list Python wrote (its row order
    /// restricted to the participants its k-means saw).
    fn python_update_listing(&mut self, tick: i64, t: i64, held: &[i32], in_conv: &[i32]) {
        let data = json!({
            "zid": ZID, "math_tick": tick, "n": 0,
            "tids": [], "in-conv": in_conv, "mod-out": held, "meta-tids": [],
            "pca": {"center": [], "comps": []},
            "base-clusters": {}, "group-clusters": [],
        });
        self.python_document(tick, t, &data);
    }

    /// Python's update `tick` with the document `data` as written.
    fn python_document(&mut self, tick: i64, t: i64, data: &Value) {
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

    fn count(&mut self, sql: &str) -> i64 {
        self.su.query_one(sql, &[]).unwrap().get(0)
    }

    /// The stored result of one kind at one update.
    fn result(&mut self, kind: MathKind, tick: i64) -> store::ResultRow {
        let job: Uuid = self
            .su
            .query_one(
                "SELECT r.job_id FROM math_job_results r JOIN math_job_chains c
                 ON c.env=r.env AND c.root_job_id=r.root_job_id
                 WHERE r.env=$1 AND r.zid=$2 AND c.kind=$3 AND r.order_key=$4",
                &[&ENV, &ZID, &kind.name(), &tick],
            )
            .unwrap()
            .get(0);
        store::result(&mut self.su, ENV, job).unwrap().unwrap()
    }

    /// The claimed job's context, rebuilt from what admission stored: the
    /// claim's lease names the run's input and config digests.
    fn context(&mut self, job: Uuid) -> JobContext {
        let row = self
            .su
            .query_one(
                "SELECT r.run_id, r.input_sha256, r.config_sha256 FROM polis_queue_runs r
                 JOIN polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id
                 WHERE q.env=$1 AND q.job_id=$2",
                &[&ENV, &job],
            )
            .unwrap();
        let lease = Lease {
            env: ENV.into(),
            job_id: job,
            run_id: row.get(0),
            owner_id: Uuid::new_v4(),
            attempt_id: Uuid::new_v4(),
            lease_epoch: "1".into(),
            input_sha256: row.get(1),
            config_sha256: row.get(2),
        };
        store::job_context(&mut self.login(), &lease)
            .unwrap()
            .unwrap()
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

fn settings(zids: &[i32]) -> MathSettings {
    MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: zids.iter().copied().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    }
}

/// Admission passes and worker passes until nothing is admitted and nothing
/// is ready; every job must succeed. Returns how many jobs ran.
fn drive(w: &mut math::Worker, s: &MathSettings) -> usize {
    let mut ran = 0;
    loop {
        let report = w.admit(s).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let mut any = false;
        while let Pass::Ran { outcome, job_id } = w.pass().unwrap() {
            assert_eq!(outcome, Outcome::Succeeded, "job {job_id}");
            any = true;
            ran += 1;
        }
        if report.admitted().is_empty() && !any {
            return ran;
        }
    }
}

/// The votes up to T as the steps read them, through the one reader.
fn votes_up_to(db: &Db, t: i64) -> Vec<Vote> {
    read_votes_up_to(&mut db.login(), ZID, t, &ReadLimits::default())
        .unwrap()
        .votes
}

/// The certified path for one update: the `math-chain` binary given the
/// votes the reader read (stored values, declared under the storage
/// convention), the moderated-out set and the state the previous update
/// wrote (null for the engine's cold start). Returns its whole output.
fn math_chain(votes: &[Vote], moderated_out: &[i32], state: &Value) -> Value {
    let bin = std::env::var("POLIS_MATH_CHAIN_BIN").expect(
        "POLIS_MATH_CHAIN_BIN is required (make check-queue-rs builds math-chain and sets it): cargo build -p polis-pca-kmeans --bin math-chain",
    );
    let rows: Vec<Value> = votes
        .iter()
        .map(|v| {
            json!([
                v.created,
                v.pid.0,
                v.tid.0,
                StorageConvention::CURRENT.encode(v.choice)
            ])
        })
        .collect();
    let input = json!({
        "format": "polis-math-chain/1",
        "source_agree": format!("{:+}", StorageConvention::CURRENT.agree),
        "votes": rows,
        "moderated_out": moderated_out,
        "state": state,
    });
    let mut child = Command::new(bin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "math-chain: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The three stored forms of the certified path's update: the binary's PCA
/// and k-means state written through the library's stored forms, and the
/// representativeness the library computes from them (the votes folded in
/// the PCA's order, the groups unfolded from the k-means output).
fn certified(votes: &[Vote], moderated_out: &[i32], out: &Value) -> [Vec<u8>; 3] {
    let pca = read_pca(&serde_json::to_vec(&out["state"]["pca"]).unwrap()).unwrap();
    let km = read_kmeans(&serde_json::to_vec(&out["state"]["kmeans"]).unwrap()).unwrap();
    let held: BTreeSet<Tid> = moderated_out.iter().copied().map(Tid).collect();
    let matrix = fold(&pca.order, votes, &held);
    let groups = unfold_groups(&km.group_clusters, &km.state.base_clusters).unwrap();
    let rep = repness(&matrix, &groups, &held).unwrap();
    [
        write_pca(&pca).unwrap(),
        write_kmeans(&km).unwrap(),
        write_repness(&rep).unwrap(),
    ]
}

const KINDS: [MathKind; 3] = [MathKind::Pca, MathKind::Kmeans, MathKind::Repness];

#[test]
fn one_update_through_the_three_steps_equals_the_math_chain_binary_bit_for_bit() {
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let t = votes.last().unwrap().created;
    let held = [5, 19];
    db.python_update(1, t, &held);
    let mut w = db.worker();
    assert_eq!(drive(&mut w, &settings(&[ZID])), 3);

    let read = votes_up_to(&db, t);
    assert_eq!(read.len(), votes.len());
    let expected = certified(&read, &held, &math_chain(&read, &held, &Value::Null));
    for (kind, want) in KINDS.into_iter().zip(&expected) {
        let got = db.result(kind, 1);
        assert_eq!(
            &got.output,
            want,
            "{} differs from the certified path",
            kind.name()
        );
        assert_eq!(got.code_digest, code_digest());
        let typ: String = db
            .su
            .query_one(
                "SELECT pg_typeof(output)::text FROM math_job_results WHERE job_id=$1",
                &[&got.job_id],
            )
            .unwrap()
            .get(0);
        assert_eq!(typ, "bytea");
        let head = format!(
            "{{\"schema\":\"polis-math-state/1\",\"step\":\"{}\"",
            match kind {
                MathKind::Pca => "pca",
                MathKind::Kmeans => "kmeans",
                _ => "repness",
            }
        );
        assert!(got.output.starts_with(head.as_bytes()), "{}", kind.name());
    }
    let rep = read_repness(&expected[2]).unwrap();
    assert!(
        rep.group_repness.len() >= 2 && rep.group_repness.iter().any(|(_, e)| !e.is_empty()),
        "the update has groups with representative comments"
    );
}

#[test]
fn a_document_with_no_pca_yet_starts_the_chain_cold() {
    // Python's document has no `pca` yet: the capture keeps it as
    // {"center": null, "comps": null}, and the chain's first PCA job starts
    // from the engine's cold start instead of stopping.
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let t = votes.last().unwrap().created;
    let data = json!({
        "zid": ZID, "math_tick": 1, "n": 0,
        "tids": [], "in-conv": [], "mod-out": null, "meta-tids": [],
        "base-clusters": {}, "group-clusters": [],
    });
    db.python_document(1, t, &data);
    let mut w = db.worker();
    assert_eq!(drive(&mut w, &settings(&[ZID])), 3);
    let read = votes_up_to(&db, t);
    let expected = certified(&read, &[], &math_chain(&read, &[], &Value::Null));
    for (kind, want) in KINDS.into_iter().zip(&expected) {
        assert_eq!(
            &db.result(kind, 1).output,
            want,
            "{} differs from the certified path",
            kind.name()
        );
    }
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state <> 'active'"),
        0
    );
}

#[test]
fn a_rerun_of_each_job_gives_equal_stored_bytes() {
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let t = votes[votes.len() / 2].created;
    db.python_update(1, t, &[19]);
    let mut w = db.worker();
    drive(&mut w, &settings(&[ZID]));
    for kind in KINDS {
        let stored = db.result(kind, 1);
        let ctx = db.context(stored.job_id);
        let step = MathStep::new(kind, ReadLimits::default());
        let read = step.read(&mut db.login(), &ctx).unwrap();
        let again: Output = step.run(&ctx, read).unwrap();
        assert_eq!(again.output, stored.output, "{}", kind.name());
        // The stored facts are the step's, byte for byte, beside the chain's
        // history for the comparison with Python (a PCA or k-means result
        // only), which the first result of a chain carries from its own facts,
        // and, on the k-means result, the fact that its chain did not start
        // cold with Python at the conversation's first update (Python numbers
        // that update 0; this one is 1).
        let mut facts = stored.facts.clone();
        let carried = facts.as_object_mut().unwrap().remove(carried::KEY);
        let warm = facts
            .as_object_mut()
            .unwrap()
            .remove(observe::RESEEDED_WARM);
        assert_eq!(
            warm,
            (kind == MathKind::Kmeans).then_some(Value::Bool(true)),
            "{}",
            kind.name()
        );
        assert_eq!(again.facts, facts, "{}", kind.name());
        match kind {
            MathKind::Pca | MathKind::Kmeans => {
                let carried: Carried = serde_json::from_value(carried.unwrap()).unwrap();
                assert_eq!(
                    carried,
                    Carried::at_root(&ctx, &again.facts).unwrap(),
                    "{}",
                    kind.name()
                );
                assert_eq!(
                    (
                        carried.updates_since_seed,
                        carried.root_tick,
                        carried.recent.len()
                    ),
                    (0, Some(1), 1)
                );
                assert!(carried.recent[0].root && carried.incomplete.is_none());
            }
            _ => assert_eq!(carried, None, "{}", kind.name()),
        }
        assert_eq!(again.code_digest, stored.code_digest);
        let input = store::input(
            &mut db.su,
            ENV,
            ZID,
            stored.input_digest.as_deref().unwrap(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(again.input.as_deref(), Some(&input[..]), "{}", kind.name());
        let record = RunRecord::parse(&input).unwrap();
        assert_eq!(record.kind, kind.name());
        assert_eq!(record.votes.t, t);
    }
}

/// One update compared with the Python engine's recording, made in
/// production's replay order (`make_recorded_witness.py --order
/// production`: the time cuts, each update's votes in (comment, participant,
/// created) order, as the service's vote read gives them). Discrete values
/// exactly: the comment count, the column order, the row order, each
/// participant's vote count, the in-conversation set, the base clusters'
/// participants, the chosen k and the chosen groups' participants. Floats
/// (the projections) within the crate's tolerance
/// (`1e-6 + 1e-4 * max(|rust|, |python|)`). Returns the differences.
///
/// The votes reader reads every vote up to T in (comment, participant,
/// created) order and the fold appends new participants and comments in
/// that order. A participant new at an update cast every one of their votes
/// up to T within that update, so the fold over the whole history appends
/// them exactly as the Python engine appends that update's batch.
/// Python's `in-conv` list as its document writes it: its row order
/// restricted to the in-conversation set.
fn python_in_conv(tick: &Value) -> Vec<i32> {
    let listed: BTreeSet<i64> = tick["in_conv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_i64().unwrap())
        .collect();
    tick["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_i64().unwrap())
        .filter(|p| listed.contains(p))
        .map(|p| p as i32)
        .collect()
}

fn witness(tick: &Value, votes: &[Vote], pca: &[u8], km: &[u8], at: &str) -> Vec<String> {
    let mut differ = Vec::new();
    let bits = |v: &Value| f64::from_bits(v.as_u64().unwrap());
    let int = |v: &Value| v.as_i64().unwrap();
    let ints = |v: &Value| -> Vec<i32> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap() as i32)
            .collect()
    };
    let pca = read_pca(pca).unwrap();
    let km = read_kmeans(km).unwrap();
    let held: BTreeSet<Tid> = ints(&tick["mod_out_effective"])
        .into_iter()
        .map(Tid)
        .collect();
    let matrix = fold(&pca.order, votes, &held);
    if matrix.n_cols() as i64 != int(&tick["n_comments"]) {
        differ.push(format!("{at}: comment count {}", matrix.n_cols()));
    }
    let cols: Vec<i32> = pca.order.cols.iter().map(|t| t.0).collect();
    if cols != ints(&tick["cols"]) {
        differ.push(format!("{at}: the column order"));
    }
    let rows: Vec<i32> = pca.order.rows.iter().map(|p| p.0).collect();
    if rows != ints(&tick["rows"]) {
        differ.push(format!("{at}: the row order"));
    }
    let counts: BTreeMap<i32, u64> = vote_counts_before_moderation(matrix.rows(), votes)
        .as_slice()
        .iter()
        .map(|(p, n)| (p.0, *n))
        .collect();
    let py_counts: BTreeMap<i32, u64> = tick["vote_counts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pc| (int(&pc[0]) as i32, int(&pc[1]) as u64))
        .collect();
    if counts != py_counts {
        differ.push(format!("{at}: vote counts"));
    }
    let in_conv: BTreeSet<i32> = km.state.in_conv.iter().map(|p| p.0).collect();
    let py_in: BTreeSet<i32> = ints(&tick["in_conv"]).into_iter().collect();
    if in_conv != py_in {
        differ.push(format!("{at}: in-conversation set"));
    }
    let proj: BTreeMap<i32, Point> = matrix
        .rows()
        .iter()
        .map(|p| p.0)
        .zip(project(&matrix, &pca.pca))
        .collect();
    for (p, xy) in tick["proj_pids"]
        .as_array()
        .unwrap()
        .iter()
        .zip(tick["proj"].as_array().unwrap())
    {
        let rust = proj[&(int(p) as i32)];
        for i in 0..2 {
            let py = bits(&xy[i]);
            if (rust[i] - py).abs() > 1e-6 + 1e-4 * rust[i].abs().max(py.abs()) {
                differ.push(format!(
                    "{at}: projection of {p} [{i}]: rust {} python {py}",
                    rust[i]
                ));
            }
        }
    }
    let sm = &km.state.smoother;
    let py_sm = &tick["smoother"];
    if (
        sm.last_k.map(|k| k as i64),
        i64::from(sm.last_k_count),
        sm.smoothed_k.map(|k| k as i64),
    ) != (
        py_sm["last_k"].as_i64(),
        int(&py_sm["last_k_count"]),
        py_sm["smoothed_k"].as_i64(),
    ) {
        differ.push(format!("{at}: the smoother {sm:?}, python {py_sm}"));
    }
    if km.chosen_k.map(|k| k as i64) != tick["smoother"]["smoothed_k"].as_i64() {
        differ.push(format!(
            "{at}: chosen k {:?}, python {}",
            km.chosen_k, tick["smoother"]["smoothed_k"]
        ));
    }
    // The chosen groups and the base clusters, each as a set of sets of
    // participants.
    let partition = |groups: Vec<BTreeSet<i32>>| groups.into_iter().collect::<BTreeSet<_>>();
    let groups = unfold_groups(&km.group_clusters, &km.state.base_clusters).unwrap();
    let rust_groups = partition(
        groups
            .iter()
            .map(|g| g.members.iter().map(|p| p.0).collect())
            .collect(),
    );
    let py_base: BTreeMap<i64, BTreeSet<i32>> = tick["base_clusters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (int(&c["id"]), ints(&c["members"]).into_iter().collect()))
        .collect();
    let py_groups = partition(
        tick["group_clusters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                g["members"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|b| py_base[&int(b)].iter().copied())
                    .collect()
            })
            .collect(),
    );
    if rust_groups != py_groups {
        differ.push(format!("{at}: the chosen groups' participants"));
    }
    let rust_base = partition(
        km.state
            .base_clusters
            .iter()
            .map(|c| c.members.iter().map(|p| p.0).collect())
            .collect(),
    );
    if rust_base != partition(py_base.values().cloned().collect()) {
        differ.push(format!("{at}: the base clusters' participants"));
    }
    differ
}

/// A chain across every update of a production-order recording: each
/// update's three stored results equal the certified path bit for bit, each
/// job continues from its own chain's previous result, and the PCA and
/// k-means results equal the recording (see `witness`). Python's document
/// at each update carries the moderated-out set the engine held.
fn chain_against_recording(recording: &str, updates: usize) {
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let recording: Value = serde_json::from_str(recording).unwrap();
    assert_eq!(recording["order"], "production");
    let ticks = recording["ticks"].as_array().unwrap();
    assert_eq!(ticks.len(), updates);
    let mut w = db.worker();
    let s = settings(&[ZID]);
    let mut state = Value::Null;
    let mut differ = Vec::new();
    for (i, t) in cuts(&votes, updates).into_iter().enumerate() {
        let tick = i as i64 + 1;
        let held: Vec<i32> = ticks[i]["mod_out_effective"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_i64().unwrap() as i32)
            .collect();
        // Python's document lists its in-conv participants in its row order;
        // the first update's document is the cold start's (no PCA, nothing
        // listed), so the chain starts as the certified binary does.
        let listed = if tick == 1 {
            vec![]
        } else {
            python_in_conv(&ticks[i])
        };
        db.python_update_listing(tick, t, &held, &listed);
        assert_eq!(drive(&mut w, &s), 3, "update {tick}");
        assert_eq!(
            db.result(MathKind::Pca, tick).facts["row_order"],
            "agrees",
            "update {tick}"
        );
        let read = votes_up_to(&db, t);
        assert_eq!(
            read.len() as i64,
            ticks[i]["n_votes_so_far"].as_i64().unwrap()
        );
        let out = math_chain(&read, &held, &state);
        let expected = certified(&read, &held, &out);
        let got: Vec<Vec<u8>> = KINDS.iter().map(|k| db.result(*k, tick).output).collect();
        for (k, (g, e)) in KINDS.iter().zip(got.iter().zip(&expected)) {
            assert_eq!(
                g,
                e,
                "update {tick}: {} differs from the certified path",
                k.name()
            );
        }
        // Each job continued from its own chain's previous result.
        if tick > 1 {
            for k in KINDS {
                let r = db.result(k, tick);
                let record = RunRecord::parse(
                    &store::input(&mut db.su, ENV, ZID, r.input_digest.as_deref().unwrap())
                        .unwrap()
                        .unwrap(),
                )
                .unwrap();
                if k != MathKind::Repness {
                    assert_eq!(
                        record.previous.unwrap().job_id,
                        db.result(k, tick - 1).job_id.to_string(),
                        "update {tick}: {}",
                        k.name()
                    );
                }
            }
        }
        differ.extend(witness(
            &ticks[i],
            &read,
            &got[0],
            &got[1],
            &format!("update {tick}"),
        ));
        state = out["state"].clone();
    }
    for d in &differ {
        println!("WITNESS DIFFERENCE {d}");
    }
    assert!(
        differ.is_empty(),
        "{} witness values differ (printed above)",
        differ.len()
    );
    // An ordinary run is never seeded again: Python appended its rows.
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 3);
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_chains WHERE state <> 'active'"),
        0
    );
}

#[test]
fn a_chain_across_five_updates_with_moderation_equals_the_certified_path_and_the_production_order_witness()
 {
    chain_against_recording(VW_MODERATION, 5);
}

#[test]
fn a_chain_across_ten_updates_where_k_switches_equals_the_certified_path_and_the_production_order_witness()
 {
    chain_against_recording(VW_KSWITCH, 10);
}

/// A Python restart mid-run (a recording made with `--restart-at R`):
/// Python rebuilt its rows from the whole history, so its row order, and
/// with it its k-means start, is no longer the chain's (on vw with a
/// restart before update 6 of 10, the chain that kept going chooses k = 3
/// where Python chooses 2). The PCA admission of update R sees Python's
/// `in-conv` list part from the chain's rows, supersedes the chain with
/// its reason, class "rebuilt" (the list is exactly the order a rebuild
/// gives), and starts a new chain from update R's seed in Python's row
/// order (the first fold takes the read order whole, as Python's rebuild
/// does); the chains downstream follow it, the k-means seed counting the
/// stored choice as Python's cold smoother does. Every update, the
/// re-seeded one and each after it included, then equals Python's
/// recording exactly: the chosen k and the smoother's counter, the chosen
/// groups' and base clusters' participants, the in-conversation set, the
/// vote counts, the column and row orders, and the projections within
/// tolerance; and no other update seeds the chain again.
fn restart_against_recording(recording: &str, updates: usize, restart_at: i64) {
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let recording: Value = serde_json::from_str(recording).unwrap();
    assert_eq!(recording["order"], "production");
    assert_eq!(recording["restart_at"], restart_at);
    let ticks = recording["ticks"].as_array().unwrap();
    assert_eq!(ticks.len(), updates);
    let mut w = db.worker();
    let s = settings(&[ZID]);
    let mut differ = Vec::new();
    for (i, t) in cuts(&votes, updates).into_iter().enumerate() {
        let tick = i as i64 + 1;
        assert_eq!(ticks[i]["restarted"], tick == restart_at);
        if tick == 1 {
            // The chain starts with Python's process: the cold start.
            db.python_update(1, t, &[]);
        } else {
            let mut doc = ticks[i]["document"].clone();
            doc["zid"] = json!(ZID);
            doc["math_tick"] = json!(tick);
            db.python_document(tick, t, &doc);
        }
        assert_eq!(drive(&mut w, &s), 3, "update {tick}");
        let read = votes_up_to(&db, t);
        assert_eq!(
            read.len() as i64,
            ticks[i]["n_votes_so_far"].as_i64().unwrap()
        );
        let pca = db.result(MathKind::Pca, tick);
        assert_eq!(pca.facts["row_order"], "agrees", "update {tick}");
        let km = db.result(MathKind::Kmeans, tick);
        // The class is in the new chains' first facts, and nowhere else.
        let class = if tick == restart_at {
            json!("rebuilt")
        } else {
            Value::Null
        };
        assert_eq!(pca.facts["reseed"], class, "update {tick}");
        assert_eq!(km.facts["reseed"], class, "update {tick}");
        differ.extend(witness(
            &ticks[i],
            &read,
            &pca.output,
            &km.output,
            &format!("update {tick}"),
        ));
    }
    for d in &differ {
        println!("WITNESS DIFFERENCE {d}");
    }
    assert!(
        differ.is_empty(),
        "{} witness values differ (printed above)",
        differ.len()
    );
    // One re-seed, recorded on the superseded PCA chain, at update R.
    let reasons: Vec<(String, Option<String>)> = db
        .su
        .query(
            "SELECT state, state_reason FROM math_job_chains WHERE env=$1 AND kind='math_pca' ORDER BY created_at",
            &[&ENV],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(reasons.len(), 2, "{reasons:?}");
    assert_eq!(reasons[0].0, "superseded");
    let reason = reasons[0].1.clone().unwrap();
    assert!(
        reason.starts_with(&format!("{RESEED} (rebuilt) at tick {restart_at}: ")),
        "{reason}"
    );
    assert_eq!(reasons[1], ("active".to_owned(), None));
    // The new PCA chain's first job is update R, from its seed.
    let first: String = db
        .su
        .query_one(
            "SELECT a.source_id FROM math_job_admissions a JOIN math_job_chains c
             ON c.env=a.env AND c.root_job_id=a.root_job_id
             WHERE c.env=$1 AND c.kind='math_pca' AND c.state='active' AND a.job_id=a.root_job_id",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    assert!(first.starts_with(&format!("tick:{restart_at};")), "{first}");
    // The downstream chains followed it: one superseded and one active each.
    for kind in ["math_kmeans", "math_repness"] {
        let states: Vec<String> = db
            .su
            .query(
                "SELECT state FROM math_job_chains WHERE env=$1 AND kind=$2 ORDER BY created_at",
                &[&ENV, &kind],
            )
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(states, ["superseded", "active"], "{kind}");
    }
}

#[test]
fn a_python_restart_mid_run_reseeds_the_chain_which_then_equals_python_at_every_later_update() {
    restart_against_recording(VW_RESTART, 10, 6);
}

#[test]
fn a_python_restart_at_update_2_of_5_reseeds_the_chain_which_then_equals_python() {
    restart_against_recording(VW_RESTART_2, 5, 2);
}

#[test]
fn a_python_restart_at_update_3_of_10_reseeds_the_chain_which_then_equals_python() {
    restart_against_recording(VW_RESTART_3, 10, 3);
}

/// The PCA chains' state reasons, oldest first.
fn pca_chains(db: &mut Db) -> Vec<(String, Option<String>)> {
    db.su
        .query(
            "SELECT state, state_reason FROM math_job_chains WHERE env=$1 AND kind='math_pca' ORDER BY created_at",
            &[&ENV],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// A restart the order check cannot see (constructed, not recorded): at
/// update 3 Python's `in-conv` list no longer names a participant its list
/// of update 2 named, while every other participant keeps the chain's
/// order. While Python runs its in-conversation set only grows, so the
/// admission takes the loss for a rebuild: it supersedes the chain with
/// the class "rebuilt" and the participant lost, and starts a new chain
/// from update 3's seed; the k-means chain started at the same update
/// binds the same class.
#[test]
fn an_in_conv_list_that_lost_a_participant_while_the_order_agrees_seeds_the_chain_again_as_rebuilt()
{
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let recording: Value = serde_json::from_str(VW_KSWITCH).unwrap();
    let ticks = recording["ticks"].as_array().unwrap();
    let mut w = db.worker();
    let s = settings(&[ZID]);
    let cut = cuts(&votes, 10);
    let lost = python_in_conv(&ticks[1])[0];
    for (i, t) in cut.iter().copied().enumerate().take(3) {
        let tick = i as i64 + 1;
        let mut listed = if tick == 1 {
            vec![]
        } else {
            python_in_conv(&ticks[i])
        };
        if tick == 3 {
            listed.retain(|p| *p != lost);
        }
        db.python_update_listing(tick, t, &[], &listed);
        assert_eq!(drive(&mut w, &s), 3, "update {tick}");
        assert_eq!(db.result(MathKind::Pca, tick).facts["row_order"], "agrees");
        if tick < 3 {
            assert!(pca_chains(&mut db).iter().all(|(s, _)| s == "active"));
        }
    }
    let chains = pca_chains(&mut db);
    assert_eq!(chains.len(), 2, "{chains:?}");
    assert_eq!(chains[0].0, "superseded");
    assert_eq!(
        chains[0].1.as_deref(),
        Some(
            format!("{RESEED} (rebuilt) at tick 3: python's in-conv lost participant {lost}")
                .as_str()
        )
    );
    assert_eq!(db.result(MathKind::Pca, 3).facts["reseed"], "rebuilt");
    assert_eq!(db.result(MathKind::Kmeans, 3).facts["reseed"], "rebuilt");
    assert_eq!(db.result(MathKind::Pca, 2).facts["reseed"], Value::Null);
}

/// Python folded its new participants in another order than the chain did
/// (as when two polls are folded together): at update 5 its list names two
/// participants new at that update the other way round. The update's
/// `row_order` fact says "differs" and the chain goes on; at update 6
/// Python's list, still in its own order, no longer follows the chain's
/// carried rows, and since it is not the order a rebuild gives either, the
/// admission supersedes the chain with the class "parted" and starts a new
/// chain from update 6's seed, whose rows then agree.
#[test]
fn a_list_python_folded_in_another_order_is_marked_differs_then_seeds_the_chain_again_as_parted() {
    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes);
    let recording: Value = serde_json::from_str(VW_KSWITCH).unwrap();
    let ticks = recording["ticks"].as_array().unwrap();
    let mut w = db.worker();
    let s = settings(&[ZID]);
    let cut = cuts(&votes, 10);
    let before: BTreeSet<i32> = python_in_conv(&ticks[3]).into_iter().collect();
    let new: Vec<i32> = python_in_conv(&ticks[4])
        .into_iter()
        .filter(|p| !before.contains(p))
        .collect();
    assert!(new.len() >= 2);
    let (a, b) = (new[0], new[1]);
    let swap = |list: Vec<i32>| -> Vec<i32> {
        list.into_iter()
            .map(|p| match p {
                p if p == a => b,
                p if p == b => a,
                p => p,
            })
            .collect()
    };
    for (i, t) in cut.iter().copied().enumerate().take(6) {
        let tick = i as i64 + 1;
        let listed = match tick {
            1 => vec![],
            2..=4 => python_in_conv(&ticks[i]),
            _ => swap(python_in_conv(&ticks[i])),
        };
        db.python_update_listing(tick, t, &[], &listed);
        assert_eq!(drive(&mut w, &s), 3, "update {tick}");
        let facts = db.result(MathKind::Pca, tick).facts;
        let expected = if tick == 5 { "differs" } else { "agrees" };
        assert_eq!(facts["row_order"], expected, "update {tick}");
        let chains = pca_chains(&mut db);
        if tick < 6 {
            assert!(chains.iter().all(|(s, _)| s == "active"), "{chains:?}");
        }
    }
    let chains = pca_chains(&mut db);
    assert_eq!(chains.len(), 2, "{chains:?}");
    let reason = chains[0].1.clone().unwrap();
    assert!(
        reason.starts_with(&format!("{RESEED} (parted) at tick 6: ")),
        "{reason}"
    );
    assert_eq!(db.result(MathKind::Pca, 6).facts["reseed"], "parted");
    assert_eq!(db.result(MathKind::Kmeans, 6).facts["reseed"], "parted");
    // The admission's first-appearance read is the reader's order.
    let t = cut[5];
    let mut seen = BTreeSet::new();
    let read: Vec<Pid> = votes_up_to(&db, t)
        .iter()
        .filter(|v| seen.insert(v.pid))
        .map(|v| v.pid)
        .collect();
    assert_eq!(
        first_appearance_order(&mut db.login(), ZID, t).unwrap(),
        read
    );
}

#[test]
fn a_votes_identity_that_differs_from_the_upstream_jobs_is_refused_and_stops_the_chain() {
    let mut db = Db::new();
    let votes = export_votes();
    let t = votes[votes.len() / 2].created;
    db.store_votes(&votes[..votes.len() / 2 + 1]);
    db.python_update(1, t, &[]);
    let s = settings(&[ZID]);
    let mut w = db.worker();
    // The PCA job of the update runs; then k-means is admitted.
    let report = w.admit(&s).unwrap();
    assert_eq!(report.admitted().len(), 1);
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let report = w.admit(&s).unwrap();
    assert_eq!(report.admitted()[0].kind, MathKind::Kmeans);
    // A late vote commits with `created` at or below T.
    let late = Vote {
        pid: Pid(9_001),
        tid: votes[0].tid,
        choice: votes[0].choice,
        created: votes[0].created,
    };
    db.store_votes(&[late]);
    match w.pass().unwrap() {
        Pass::Ran {
            outcome: Outcome::Failed { code, state },
            ..
        } => {
            assert_eq!(code, "math_votes_identity_differs");
            assert_eq!(state, "dead");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        db.count("SELECT count(*) FROM math_job_results r JOIN math_job_chains c ON c.root_job_id=r.root_job_id WHERE c.kind='math_kmeans'"),
        0
    );
    let (state, reason): (String, String) = {
        let r = db
            .su
            .query_one(
                "SELECT state, state_reason FROM math_job_chains WHERE kind='math_kmeans'",
                &[],
            )
            .unwrap();
        (r.get(0), r.get(1))
    };
    assert_eq!(state, "stopped");
    assert!(reason.contains("math_votes_identity_differs"), "{reason}");
}

/// The PCA step, with the job's lease run out and the job reaped while it
/// computes.
struct LosesItsLease {
    inner: MathStep,
    su_url: String,
}

impl Step for LosesItsLease {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        let mut su = Client::connect(&self.su_url, NoTls).unwrap();
        su.execute(
            "UPDATE polis_queue_jobs SET locked_until=clock_timestamp()-interval '1 second' WHERE env=$1 AND job_id=$2",
            &[&ENV, &job.job_id()],
        )
        .unwrap();
        su.query_one("SELECT public.pq_reap('test',NULL,100,'math_compute')", &[])
            .unwrap();
        self.inner.run(job, read)
    }
}

#[test]
fn a_step_that_lost_its_lease_writes_nothing() {
    let mut db = Db::new();
    let votes = export_votes();
    let t = votes[votes.len() / 4].created;
    db.store_votes(&votes[..votes.len() / 4 + 1]);
    db.python_update(1, t, &[]);
    let step = LosesItsLease {
        inner: MathStep::new(MathKind::Pca, ReadLimits::default()),
        su_url: url_for(&db.name, "postgres"),
    };
    let mut w = db.worker_with("math_pca", Steps::new().with(Box::new(step)));
    assert_eq!(w.admit(&settings(&[ZID])).unwrap().admitted().len(), 1);
    assert!(matches!(
        w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Fenced,
            ..
        }
    ));
    assert_eq!(db.count("SELECT count(*) FROM math_job_results"), 0);
    assert_eq!(
        db.count("SELECT count(*) FROM polis_queue_logs WHERE stream='manifest'"),
        0
    );
    // Only what admission stored: the capture, the seed, the manifest and
    // the frame; the run record was rolled back with the result.
    assert_eq!(db.count("SELECT count(*) FROM math_job_inputs"), 4);
}

#[test]
fn the_mode_starts_only_when_switched_on_and_an_empty_list_admits_nothing() {
    let get = |on: bool| {
        move |k: &str| -> Option<String> {
            match k {
                "POLIS_JOBS_ENABLED" => Some("1".into()),
                "QUEUE_DATABASE_URL" => Some("postgresql://x@127.0.0.1:1/x".into()),
                "QUEUE_ENV" => Some(ENV.into()),
                "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
                "POLIS_JOBS_WORKER_CLASS" => Some("math_compute".into()),
                "POLIS_JOBS_MATH_KINDS" => Some("math_pca,math_kmeans,math_repness".into()),
                "POLIS_JOBS_MATH_WORKER" if on => Some("1".into()),
                _ => None,
            }
        }
    };
    assert!(matches!(config::load(get(false)).unwrap(), Load::Disabled));
    assert!(matches!(config::load(get(true)).unwrap(), Load::Ready(_)));
    let unset = MathSettings::from_env(ENV, |_| None).unwrap();
    assert!(unset.conversations.is_empty());

    let mut db = Db::new();
    let votes = export_votes();
    db.store_votes(&votes[..200]);
    db.python_update(1, votes[199].created, &[]);
    let mut w = db.worker();
    let report = w.admit(&unset).unwrap();
    assert!(
        report.acted.is_empty() && report.failed.is_empty(),
        "{report:?}"
    );
    assert_eq!(w.pass().unwrap(), Pass::Idle);
    assert_eq!(db.count("SELECT count(*) FROM math_job_chains"), 0);
    assert_eq!(db.count("SELECT count(*) FROM math_job_inputs"), 0);
}
