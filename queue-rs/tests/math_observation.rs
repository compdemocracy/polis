//! The math worker's comparison with the Python engine's document, one line
//! per update (`jobs::math::observe`, `math::compare`), against a throwaway
//! PostgreSQL 17 holding the repository's whole release chain (applied by the
//! migration runner), on the public vw export replayed as live votes of a
//! made-up conversation (zid 1). Every valid vote is stored as
//! `StorageConvention::CURRENT.encode(choice)`, decoded from the export by the
//! contracts' own decoder with the export's declared agree value; no sign is
//! spelled here.
//!
//! Python's documents are the engine's own, recorded update by update in
//! production's order (`make_recorded_witness.py --order production
//! --documents`, see the folder's PROVENANCE.txt): every field the capture
//! reads, the representativeness and the consensus included, written to
//! `math_main` (jsonb) and captured as in production, from the first update on.
//! The lines are the ones the worker itself emits after each representativeness
//! job. `math_steps.rs` holds the steps' results to the recordings value by
//! value; here the question is what the line says.
//!
//! Run with `--features jobs-integration` and `POLIS_JOBS_TEST_DATABASE_URL`
//! (a superuser DSN on a loopback port).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, KmeansState, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::state::{cold_kmeans, read_kmeans, read_pca};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Seed, Tid, Vote, fold, project, seed_from_document};
use polis_queue_adapter::{
    jobs::{
        config::{self, KeepResults, Load},
        math::{
            self, MathKind, Outcome, Pass, Read, Step, StepFailure, Steps,
            admission::{Manifest, Reseed},
            due::{self, MathSettings},
            kmeans_start::FirstUpdate,
            observe::PastUpdate,
            observe::{
                self, MAX_LINE_BYTES, WINDOW,
                carried::{Carried, Incomplete, Stored},
            },
            pace::Pace,
            retention::exec::{PassPolicy, RetentionState, run_pass_paced},
            steps::MathStep,
            steps::RunRecord,
            store::{self, JobContext, Output},
        },
    },
    math::votes::{ReadLimits, read_votes_up_to},
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    io::{Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    num::NonZeroUsize,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

const ENV: &str = "test";
const LABEL: &str = "prod";
const ZID: i32 = 1;
const LOGIN: &str = "polis_math_observation_test";
const TEMPLATE: &str = "math_observation_release";
/// The public vw export (agree = +1 in the export).
const VW_VOTES: &str = include_str!("../polis-pca-kmeans/tests/fixtures/vw/votes.csv");
/// Python's documents: ten updates across which the chosen k moves from 2 to
/// 3, five updates with moderation, and the same export with the service's
/// restart before update 6 of 10, 2 of 5 and 3 of 10.
const KSWITCH: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-kswitch-documents.json");
const MODERATION: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-moderation-documents.json");
/// Python's own recording of the same ten updates as `KSWITCH`, with its
/// smoother's state at each.
const KSWITCH_PRODUCTION: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-kswitch-production.json");
const RESTART: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart-documents.json");
const RESTART_2: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart2-documents.json");
const RESTART_3: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart3-documents.json");
/// The public biodiversity export (agree = +1 in the export).
const BIODIVERSITY_VOTES: &str = include_str!(
    "../../delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"
);
/// Python's documents of 105 updates of the biodiversity export, cut where
/// the recording itself says (`n_votes_so_far`): steps of 500 votes, and
/// between them updates that bring one vote and a longer moderated-out list
/// (the folder's PROVENANCE.txt). Update 26 of 0 to 104 is one of those: the
/// same 138 participants in conversation as at update 25, in 100 base
/// clusters where update 25 had 99.
const STEPPED: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/biodiversity-stepped-documents.json");
/// Votes get distinct `created` values from here, one millisecond apart in
/// the export's time order, so each update's T is exact.
const EPOCH_MS: i64 = 1_700_000_000_000;
/// What the vw replays' daemons are told (`Db::from_empty`): their first
/// update, numbered 1, is computed from empty state.
const VW_FROM_EMPTY: FirstUpdate = FirstUpdate::FromEmptyAt(1);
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
fn export_votes(csv: &str) -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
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
    /// Where the worker connects instead of the server itself.
    through: Option<String>,
    /// The `math_tick` these updates give Python's first update: the vw
    /// recordings are numbered from 1 (`Replay::python_writes`), the stepped
    /// recording from 0, the engine's own counter (`Replay::stepped`).
    first_tick: i64,
    /// Each math job daemon made here is told that these updates' source
    /// computes the conversation's first update directly from empty state,
    /// at `first_tick` (`math::Worker::declare_first_update_from_empty`):
    /// these replays are controlled, and every recording's first document is
    /// Python's first computation. False: nothing is declared, as in
    /// production.
    from_empty: bool,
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
        Db {
            name,
            su,
            through: None,
            first_tick: 1,
            from_empty: true,
        }
    }

    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    fn worker_with(&self, kinds: &str, steps: Steps) -> math::Worker {
        let url = match &self.through {
            Some(at) => format!("postgresql://{LOGIN}@{at}/{}", self.name),
            None => url_for(&self.name, LOGIN),
        };
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url),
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
        let mut w = math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"));
        if self.from_empty {
            w.declare_first_update_from_empty(self.first_tick);
        }
        w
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

    /// The admission manifest and the run record of the stored result of one
    /// kind at one update.
    fn bound(&mut self, kind: MathKind, tick: i64) -> (Manifest, RunRecord) {
        let r = self.result(kind, tick);
        let mut read = |digest: &str| {
            store::input(&mut self.su, ENV, ZID, digest)
                .unwrap()
                .unwrap()
        };
        let record = RunRecord::parse(&read(r.input_digest.as_deref().unwrap())).unwrap();
        let manifest = Manifest::parse(&read(&record.manifest_sha256)).unwrap();
        (manifest, record)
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
/// is ready; every job must succeed, and exactly `due` jobs must run. A pass
/// that met the database's own failure (a statement out of its time, a lost
/// connection) admits less than is due and then looks like a chain with
/// nothing to do: it fails here, naming the failure, and so does any other
/// count, naming what the passes skipped.
fn drive(w: &mut math::Worker, s: &MathSettings, due: usize) {
    let mut ran = 0;
    let mut skipped = vec![];
    loop {
        let report = w.admit(s).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert!(
            report.database.is_none(),
            "an admission pass met the database's failure {:?} with {ran} of {due} jobs run; \
             skipped: {skipped:?}",
            report.database
        );
        for a in &report.acted {
            if let math::admission::Outcome::Skipped(why) = &a.outcome {
                skipped.push(format!("{} of {}: {why}", a.kind.name(), a.zid));
            }
        }
        let mut any = false;
        while let Pass::Ran { outcome, job_id } = w.pass().unwrap() {
            assert_eq!(outcome, Outcome::Succeeded, "job {job_id}");
            any = true;
            ran += 1;
        }
        if report.admitted().is_empty() && !any {
            assert_eq!(ran, due, "jobs run; skipped: {skipped:?}");
            return;
        }
    }
}

/// A conversation replayed update by update through the worker, its
/// observation lines kept.
struct Replay {
    db: Db,
    w: math::Worker,
    lines: Arc<Mutex<Vec<String>>>,
    documents: Vec<Value>,
    cuts: Vec<i64>,
    /// A test has cut a chain's history: incomplete carried histories are
    /// expected.
    cut: bool,
    /// The update from which every result is held to the counted history
    /// after each update (a test changed the results before it).
    whole_from: i64,
}

impl Replay {
    fn new(recording: &str) -> Self {
        Self::with(recording, |_| Steps::built())
    }

    fn with(recording: &str, steps: impl FnOnce(&mut Db) -> Steps) -> Self {
        Self::over(VW_VOTES, recording, false, steps)
    }

    /// The biodiversity export under the stepped recording. Its updates are
    /// the engine's own numbers, from 0 ([`Self::follow`]).
    fn stepped() -> Self {
        Self::over(BIODIVERSITY_VOTES, STEPPED, true, |_| Steps::built())
    }

    /// `own_cuts`: each update's T is where the recording says its votes end
    /// (`n_votes_so_far`); else the export cut in equal shares.
    fn over(
        votes_csv: &str,
        recording: &str,
        own_cuts: bool,
        steps: impl FnOnce(&mut Db) -> Steps,
    ) -> Self {
        let recording: Value = serde_json::from_str(recording).unwrap();
        assert_eq!(
            (&recording["order"], &recording["documents"]),
            (&json!("production"), &json!(true))
        );
        let documents: Vec<Value> = recording["ticks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["document"].clone())
            .collect();
        let mut db = Db::new();
        db.first_tick = if own_cuts { 0 } else { 1 };
        let votes = export_votes(votes_csv);
        db.store_votes(&votes);
        let cuts = if own_cuts {
            recording["ticks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| votes[t["n_votes_so_far"].as_u64().unwrap() as usize - 1].created)
                .collect()
        } else {
            cuts(&votes, documents.len())
        };
        let steps = steps(&mut db);
        let mut w = db.worker_with("math_pca,math_kmeans,math_repness", steps);
        let lines = Arc::new(Mutex::new(Vec::new()));
        let to = lines.clone();
        w.observations_to(Box::new(move |l| to.lock().unwrap().push(l.to_owned())));
        Self {
            db,
            w,
            lines,
            documents,
            cuts,
            cut: false,
            whole_from: i64::MIN,
        }
    }

    /// Every PCA and k-means result's carried history, as the comparison
    /// reads it at the result's own tick, against the history counted from
    /// the chain's rows, as the comparison read it before the history was
    /// carried (`observe::counted`): identical wherever the history is whole.
    /// A row without a carried history (stored as before) is read by counting
    /// anyway. Returns how many rows were whole, incomplete and without.
    fn carried_equals_counted(&mut self) -> (usize, usize, usize) {
        self.carried_equals_counted_from(i64::MIN)
    }

    /// The same, for the results at or after update `from`.
    fn carried_equals_counted_from(&mut self, from: i64) -> (usize, usize, usize) {
        let rows = self
            .db
            .su
            .query(
                "SELECT r.job_id FROM math_job_results r JOIN math_job_chains c
                 ON c.env=r.env AND c.root_job_id=r.root_job_id
                 WHERE r.env=$1 AND c.kind IN ('math_pca','math_kmeans') AND r.order_key>=$2
                 ORDER BY r.order_key, c.kind",
                &[&ENV, &from],
            )
            .unwrap();
        let mut login = self.db.login();
        let (mut whole, mut incomplete, mut without) = (0, 0, 0);
        for row in rows {
            let r = store::result(&mut self.db.su, ENV, row.get(0))
                .unwrap()
                .unwrap();
            let carried = match Stored::of(&r.facts) {
                Stored::Present(c) => c,
                Stored::Absent => {
                    without += 1;
                    continue;
                }
                Stored::Unreadable => panic!("unreadable: {}", r.facts),
            };
            if carried.incomplete.is_some() {
                assert!(self.cut, "incomplete with nothing cut: {}", r.facts);
                incomplete += 1;
                continue;
            }
            let counted = observe::counted(
                &mut login,
                ENV,
                ZID,
                &r.chain_key,
                r.root_job_id,
                r.order_key,
            )
            .unwrap();
            assert_eq!(carried.past(r.order_key).recent, counted.past.recent);
            assert_eq!(
                observe::chain_past(&r, r.order_key),
                counted.past,
                "tick {}: {}",
                r.order_key,
                r.facts
            );
            whole += 1;
        }
        (whole, incomplete, without)
    }

    /// Python writes its document of update `tick`, changed by `change`.
    fn python_writes(&mut self, tick: usize, change: impl FnOnce(&mut Value)) {
        let mut doc = self.documents[tick - 1].clone();
        change(&mut doc);
        self.db
            .python_document(tick as i64, self.cuts[tick - 1], &doc);
    }

    /// One update from Python's document to the worker having nothing left to
    /// do (every job must succeed); its line.
    fn update(&mut self, tick: usize, change: impl FnOnce(&mut Value)) -> Value {
        self.python_writes(tick, change);
        let before = self.lines.lock().unwrap().len();
        drive(&mut self.w, &settings(&[ZID]), 3);
        let lines = self.lines.lock().unwrap();
        assert_eq!(lines.len(), before + 1, "one line per update: {tick}");
        let text = lines.last().unwrap();
        println!("{text}");
        assert!(
            text.len() <= MAX_LINE_BYTES && !text.contains('\n'),
            "{text}"
        );
        let line: Value = serde_json::from_str(text).unwrap();
        assert_eq!(line["event"], "math_shadow_observation");
        assert_eq!(line["math_tick"], tick as i64, "{line}");
        drop(lines);
        if !self.cut {
            self.carried_equals_counted_from(self.whole_from);
            self.selection_holds(&line);
        }
        line
    }

    /// Test 0, on what the worker's line was made from: for the
    /// representativeness job of `line`, the two histories the comparison
    /// selected (`observe::read`, the read the worker's line comes from) are
    /// the parent reader's (`observe::counted`) for the PCA and k-means
    /// results that job is bound to, found here from its admission manifest
    /// and its k-means result's run record, each compared on its own; both
    /// results carry a history; and the same job observed again with those two
    /// results' histories taken out (as a release before them stored them)
    /// selects the same two, reads each history as not known (never counted
    /// from older rows), and gives the same raw comparison, ids included, with
    /// `history_incomplete` in the window, the counts since the seed null and
    /// the update not judged.
    fn selection_holds(&mut self, line: &Value) {
        let tick = line["math_tick"].as_i64().unwrap();
        let ctx = repness_ctx(
            &mut self.db,
            line["job_id"].as_str().unwrap().parse().unwrap(),
        );
        assert_eq!(ctx.order_key(), tick);
        if let Err(e) = observe::read(&mut self.db.login(), &ctx, &mut None) {
            // Nothing was selected: the read stops where the line says.
            assert_eq!(line["reason"], e.name(), "{line}");
            return;
        }
        let bound = bound_results(&mut self.db, &ctx);
        let mut login = self.db.login();
        let parent: Vec<observe::ChainPast> = bound
            .iter()
            .map(|r| {
                observe::counted(&mut login, ENV, ZID, &r.chain_key, r.root_job_id, tick)
                    .unwrap()
                    .past
            })
            .collect();
        let selected = |login: &mut Client| {
            let material = observe::read(login, &ctx, &mut None)
                .unwrap_or_else(|e| panic!("tick {tick}: {e:?}"));
            for ((row, past), (want_row, want)) in
                material.chains().into_iter().zip(bound.iter().zip(&parent))
            {
                assert_eq!(row.job_id, want_row.job_id, "tick {tick}: the bound result");
                assert_eq!(past, want, "tick {tick}: {}", row.facts);
            }
        };
        selected(&mut login);
        for r in &bound {
            assert!(
                matches!(Stored::of(&r.facts), Stored::Present(_)),
                "tick {tick}: {}",
                r.facts
            );
        }
        let ids: Vec<Uuid> = bound.iter().map(|r| r.job_id).collect();
        self.db
            .su
            .batch_execute("SET session_replication_role=replica")
            .unwrap();
        let stripped = self
            .db
            .su
            .execute(
                "UPDATE math_job_results SET facts = facts - 'chain_past'
                 WHERE env=$1 AND job_id = ANY($2)",
                &[&ENV, &ids],
            )
            .unwrap();
        assert_eq!(stripped, 2);
        let material = observe::read(&mut login, &ctx, &mut None)
            .unwrap_or_else(|e| panic!("tick {tick}: {e:?}"));
        for ((row, past), want_row) in material.chains().into_iter().zip(&bound) {
            assert_eq!(row.job_id, want_row.job_id, "tick {tick}: the bound result");
            assert!(past.history_incomplete, "tick {tick}: {past:?}");
            assert_eq!(
                (past.comments_at_root, past.in_conv_at_root),
                (None, None),
                "tick {tick}"
            );
        }
        let again: Value =
            serde_json::from_str(&observe::observation(Some(&mut login), &ctx)).unwrap();
        for r in &bound {
            self.db
                .su
                .execute(
                    "UPDATE math_job_results SET facts=$3 WHERE env=$1 AND job_id=$2",
                    &[&ENV, &r.job_id, &r.facts],
                )
                .unwrap();
        }
        self.db
            .su
            .batch_execute("SET session_replication_role=origin")
            .unwrap();
        for r in &bound {
            assert_eq!(
                store::result(&mut self.db.su, ENV, r.job_id)
                    .unwrap()
                    .unwrap()
                    .facts,
                r.facts
            );
        }
        let without_times = |line: &Value| {
            let mut line = line.clone();
            line.as_object_mut()
                .unwrap()
                .retain(|k, _| !k.ends_with("_ms"));
            line
        };
        if line["verdict"] == "not_compared" {
            // Not compared: the same line, for the same reason.
            assert_eq!(without_times(&again), without_times(line), "tick {tick}");
            return;
        }
        let reasons = names(&again, "window_reasons");
        assert!(
            reasons.contains(&"history_incomplete".to_owned()),
            "tick {tick}: {again}"
        );
        assert!(
            again["updates_since_seed"].is_null(),
            "tick {tick}: {again}"
        );
        assert!(
            again["skipped_since_seed"].is_null(),
            "tick {tick}: {again}"
        );
        assert_eq!(again["judged"], 0, "tick {tick}: {again}");
        // What the comparison found is the same; only what the history could
        // explain of it, and so the verdict, may differ.
        let raw = |line: &Value| {
            let mut line = line.clone();
            line.as_object_mut().unwrap().retain(|k, _| {
                !k.ends_with("_ms")
                    && ![
                        "verdict",
                        "judged",
                        "window_reasons",
                        "unexplained",
                        "updates_since_seed",
                        "skipped_since_seed",
                    ]
                    .contains(&k.as_str())
            });
            line
        };
        assert_eq!(raw(&again), raw(line), "tick {tick}");
        assert_ne!(again["verdict"], "not_compared", "tick {tick}: {again}");
    }

    /// Updates `from` to `to` with Python's documents as recorded.
    fn run(&mut self, from: usize, to: usize) -> Vec<Value> {
        (from..=to).map(|t| self.update(t, |_| {})).collect()
    }

    /// Python writes update `u` of a stepped recording (the engine's
    /// `math_tick`, from 0) and the worker is not driven: an update the
    /// chains pass over once a later one is followed.
    fn engine_writes(&mut self, u: usize) {
        self.db
            .python_document(u as i64, self.cuts[u], &self.documents[u]);
    }

    /// Update `u` of a stepped recording, from Python's document to the
    /// worker having nothing left to do: its line. The histories are not held
    /// to the rows after each update as `update` holds them (a hundred
    /// updates would count the rows ten thousand times); a caller holds them
    /// once, at the end.
    fn follow(&mut self, u: usize) -> Value {
        self.engine_writes(u);
        let before = self.lines.lock().unwrap().len();
        drive(&mut self.w, &settings(&[ZID]), 3);
        let lines = self.lines.lock().unwrap();
        assert_eq!(lines.len(), before + 1, "one line per update: {u}");
        let line: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(line["event"], "math_shadow_observation");
        assert_eq!(line["math_tick"], u as i64, "{line}");
        line
    }
}

fn names(line: &Value, key: &str) -> Vec<String> {
    match line[key].as_str().unwrap() {
        "none" => vec![],
        s => s.split(',').map(str::to_owned).collect(),
    }
}

fn unequal_is_expected(line: &Value) {
    assert_ne!(line["verdict"], "differs", "{line}");
    assert_ne!(line["verdict"], "not_compared", "{line}");
}

/// A chain seeded from Python's first document and followed update by update:
/// past the window every line agrees, and no line differs.
fn production_order(recording: &str) {
    let mut r = Replay::new(recording);
    let updates = r.documents.len();
    let chain: String = {
        let first = r.update(1, |_| {});
        unequal_is_expected(&first);
        assert_ne!(first["verdict"], "agrees", "a seed's own update");
        assert_eq!(first["first_chain"], first["chain"]);
        assert_eq!(names(&first, "window_reasons"), ["seeded"]);
        first["chain"].as_str().unwrap().to_owned()
    };
    for tick in 2..=updates {
        let line = r.update(tick, |_| {});
        unequal_is_expected(&line);
        let since = tick as i64 - 1;
        assert_eq!(line["updates_since_seed"], since);
        assert_eq!(line["skipped_since_seed"], 0);
        assert_eq!(line["chain"], *chain, "one chain throughout");
        if since > WINDOW as i64 {
            assert_eq!(line["verdict"], "agrees", "update {tick}: {line}");
            assert_eq!(names(&line, "window_reasons"), Vec::<String>::new());
            assert_eq!(line["judged"], 1, "update {tick}: {line}");
        } else {
            assert_eq!(names(&line, "window_reasons"), ["seeded"], "update {tick}");
            assert_eq!(line["judged"], 0, "update {tick}: {line}");
        }
        // What no path decides is equal at every update, the window included.
        for key in [
            "comments",
            "column_order",
            "row_order",
            "in_conv",
            "pca_center",
            "consensus",
            "consensus_stats",
        ] {
            assert_eq!(
                line[format!("{key}_equal")],
                true,
                "update {tick}: {key}: {line}"
            );
        }
    }
    let root: i64 =
        r.db.count("SELECT count(*) FROM math_job_chains WHERE kind='math_pca' AND state='active'");
    assert_eq!(root, 1);
}

#[test]
fn ten_updates_in_productions_order_where_k_switches_agree_past_the_window_and_none_differs() {
    production_order(KSWITCH);
}

#[test]
fn five_updates_in_productions_order_with_moderation_and_none_differs() {
    production_order(MODERATION);
}

/// Python's restart before update `at`: that update's line carries the
/// re-seed as rebuilt, every later one within the window too, and no line
/// differs. The chain seeded again as rebuilt starts from Python's document
/// of the update its restart computed, not cold with Python at the
/// conversation's first update, so every line of it names
/// `alternatives_unseeded` and past the window agrees only in part.
fn restart(recording: &str, at: usize) {
    let mut r = Replay::new(recording);
    let updates = r.documents.len();
    let lines = r.run(1, updates);
    for (i, line) in lines.iter().enumerate() {
        let tick = i + 1;
        unequal_is_expected(line);
        let reasons = names(line, "window_reasons");
        let rebuilt = reasons.contains(&"reseeded_rebuilt".to_owned());
        assert_eq!(
            rebuilt,
            tick >= at && tick <= at + WINDOW,
            "update {tick}: {reasons:?}"
        );
        let since = if tick < at { tick - 1 } else { tick - at };
        assert_eq!(line["updates_since_seed"], since as i64, "update {tick}");
        // More than 15 participants are over the threshold here, so the
        // restart explains no difference in the in-conversation set.
        assert!(!reasons.contains(&"restart_small_conversation".to_owned()));
        assert_eq!(line["in_conv_equal"], true);
        assert_eq!(
            reasons.contains(&"alternatives_unseeded".to_owned()),
            tick >= at,
            "update {tick}: {reasons:?}"
        );
        if since > WINDOW {
            let agrees = if tick >= at {
                "agrees_in_part"
            } else {
                "agrees"
            };
            assert_eq!(line["verdict"], agrees, "update {tick}: {line}");
            assert_eq!(line["judged"], 1, "update {tick}: {line}");
        }
    }
    assert_ne!(lines[at - 2]["chain"], lines[at - 1]["chain"]);
    // The conversation is the same one in the lines before and after it.
    for line in &lines {
        assert_eq!(line["first_chain"], lines[0]["chain"], "{line}");
    }
}

#[test]
fn a_restart_before_update_6_of_10_is_a_line_labelled_rebuilt_and_none_differs() {
    restart(RESTART, 6);
}

#[test]
fn a_restart_before_update_2_of_5_is_a_line_labelled_rebuilt_and_none_differs() {
    restart(RESTART_2, 2);
}

#[test]
fn a_restart_before_update_3_of_10_is_a_line_labelled_rebuilt_and_none_differs() {
    restart(RESTART_3, 3);
}

#[test]
fn an_update_whose_chains_were_replaced_before_it_finished_has_no_line_and_no_failure() {
    // Update 5's PCA has run and its k-means was not admitted when Python
    // restarted and wrote update 6: the chain is seeded again at 6, and
    // update 5 never gets its representativeness.
    let mut r = Replay::new(RESTART);
    r.run(1, 4);
    r.python_writes(5, |_| {});
    let s = settings(&[ZID]);
    assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    assert!(matches!(
        r.w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let line = r.update(6, |_| {});
    unequal_is_expected(&line);
    assert!(names(&line, "window_reasons").contains(&"reseeded_rebuilt".to_owned()));
    // Nothing anywhere speaks of update 5.
    let ticks: Vec<i64> = r
        .lines
        .lock()
        .unwrap()
        .iter()
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["math_tick"]
                .as_i64()
                .unwrap()
        })
        .collect();
    assert_eq!(ticks, [1, 2, 3, 4, 6]);
    assert_eq!(
        r.db.count("SELECT count(*) FROM polis_queue_jobs WHERE state IN ('dead','retry_wait')"),
        0
    );
}

/// Moves one base cluster from the document's first group to its second.
fn move_a_base_cluster(doc: &mut Value) {
    let groups = doc["group-clusters"].as_array_mut().unwrap();
    let moved = groups[0]["members"].as_array_mut().unwrap().pop().unwrap();
    groups[1]["members"].as_array_mut().unwrap().push(moved);
}

/// The first representativeness entry of the first group turned round.
fn turn_an_entry_round(doc: &mut Value) {
    let entry = &mut doc["repness"]["0"][0];
    let other = if entry["repful-for"] == "agree" {
        "disagree"
    } else {
        "agree"
    };
    entry["repful-for"] = json!(other);
}

fn shift_a_component(doc: &mut Value) {
    let x = &mut doc["pca"]["comps"][1][0];
    *x = json!(x.as_f64().unwrap() + 0.05);
}

/// Two comments in each other's place, with everything aligned to them.
fn swap_two_columns(doc: &mut Value) {
    doc["tids"].as_array_mut().unwrap().swap(0, 1);
    doc["pca"]["center"].as_array_mut().unwrap().swap(0, 1);
    for c in doc["pca"]["comps"].as_array_mut().unwrap() {
        c.as_array_mut().unwrap().swap(0, 1);
    }
}

/// Outside the window (updates 7 to 10, six and more after the seed) a
/// constructed change of Python's document is a difference with no reason, and
/// the line names the field.
#[test]
fn a_changed_document_past_the_window_differs_and_names_the_field() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 6);
    type Change = fn(&mut Value);
    let cases: [(Change, &[&str]); 4] = [
        (move_a_base_cluster, &["groups", "repness"]),
        (turn_an_entry_round, &["repness"]),
        (shift_a_component, &["pca_comps"]),
        (swap_two_columns, &["column_order"]),
    ];
    for (i, (change, fields)) in cases.into_iter().enumerate() {
        let line = r.update(7 + i, change);
        assert_eq!(line["verdict"], "differs", "{line}");
        assert_eq!(names(&line, "unexplained"), fields, "{line}");
        assert_eq!(names(&line, "differing"), fields, "{line}");
        assert_eq!(names(&line, "window_reasons"), Vec::<String>::new());
    }
}

/// The same changes inside the window. A seed explains the groups and the
/// components; it gives the column order, so only an update passed over
/// explains that (the next test); and the representativeness is explained
/// only with the groups it is computed from.
#[test]
fn a_changed_document_in_the_window_differs_in_window_when_the_reason_explains_the_field() {
    let mut r = Replay::new(KSWITCH);
    let seeded = |line: &Value, verdict: &str, unexplained: &[&str]| {
        assert_eq!(names(line, "window_reasons"), ["seeded"], "{line}");
        assert_eq!(line["verdict"], verdict, "{line}");
        assert_eq!(names(line, "unexplained"), unexplained, "{line}");
    };
    r.run(1, 1);
    let line = r.update(2, |d| {
        move_a_base_cluster(d);
        turn_an_entry_round(d);
    });
    seeded(&line, "differs_in_window", &[]);
    assert_eq!(names(&line, "differing"), ["groups", "repness"]);
    assert_eq!(line["participants_in_another_base_cluster"], 0);
    assert!(line["participants_in_another_group"].as_i64().unwrap() >= 1);
    seeded(&r.update(3, shift_a_component), "differs_in_window", &[]);
    seeded(&r.update(4, turn_an_entry_round), "differs", &["repness"]);
    seeded(&r.update(5, swap_two_columns), "differs", &["column_order"]);
}

/// The fields the reason `alternatives_unseeded` explains, by itself or
/// through the groups.
const BY_THE_GROUPS: [&str; 4] = ["k", "groups", "group_centers", "repness"];

/// A line of a chain seeded after updates passed over, after its seed: only
/// `alternatives_unseeded` holds. A difference it explains (k, the groups,
/// their centres, the representativeness through them) is `differs_in_window`
/// and not judged; any other difference (the PCA, the base clusters, the
/// in-conversation set) is `differs` and judged; where nothing differs the
/// line says `agrees_in_part` (never `agrees`: k and the groups were not
/// judged), judged for the rest.
fn after_a_completed_seed(line: &Value) {
    after_a_completed_seed_naming(line, &["alternatives_unseeded"]);
}

/// The same, with `reasons` the line's window reasons.
fn after_a_completed_seed_naming(line: &Value, reasons: &[&str]) {
    assert_eq!(names(line, "window_reasons"), reasons, "{line}");
    assert_ne!(line["updates_since_seed"], 0, "{line}");
    let unexplained = names(line, "unexplained");
    if names(line, "differing").is_empty() {
        assert_eq!(line["verdict"], "agrees_in_part", "{line}");
        assert_eq!(line["judged"], 1, "{line}");
    } else if unexplained.is_empty() {
        assert_eq!(line["verdict"], "differs_in_window", "{line}");
        assert_eq!(line["judged"], 0, "{line}");
    } else {
        assert_eq!(line["verdict"], "differs", "{line}");
        assert_eq!(line["judged"], 1, "{line}");
        assert!(
            unexplained
                .iter()
                .all(|f| !BY_THE_GROUPS[..3].contains(&f.as_str())),
            "{line}"
        );
    }
}

/// Python's update 3 is written and passed over (a surge: update 4 is there
/// when the worker looks). Python's k-means stepped there and the chain's did
/// not, so the chain does not go on: it is superseded as parted, and update 4
/// is a new chain's first: Python's document of update 4, stored intact as the
/// PCA and k-means results (nothing is computed for it, and no older
/// component is bound). Its line says `seed`, never agreement. The chain
/// computes from update 5 on, from exactly Python's state of update 4 for the
/// PCA and the base clusters, so no window follows the seed; what the
/// document does not hold (the groupings of the k not chosen, the smoother's
/// count) is named on every line of the k-means chain.
#[test]
fn an_update_passed_over_seeds_the_chains_again_from_pythons_finished_result() {
    let mut r = Replay::new(KSWITCH);
    let before = r.run(1, 2);
    r.python_writes(3, |_| {});
    let line = r.update(4, |_| {});
    assert_eq!(line["skipped_updates"], 1, "{line}");
    assert_eq!(line["skipped_since_seed"], 0);
    assert_eq!(line["updates_since_seed"], 0);
    assert_eq!(
        names(&line, "window_reasons"),
        [
            "reseeded_parted",
            "skipped_updates",
            "alternatives_unseeded"
        ]
    );
    assert_eq!(line["verdict"], "seed", "{line}");
    assert_eq!(line["judged"], 0, "{line}");
    assert_ne!(line["chain"], before[0]["chain"], "a new chain: {line}");
    assert_eq!(line["first_chain"], before[0]["chain"], "{line}");
    let old: Uuid = before[0]["chain"].as_str().unwrap().parse().unwrap();
    assert_eq!(
        chain_state(&mut r.db, old),
        (
            "superseded".to_owned(),
            Some(
                "reseed (parted) at tick 4: 1 of python's updates since tick 2 passed over"
                    .to_owned()
            )
        )
    );
    // What is stored at the seed: Python's document of update 4, intact, in
    // the stored forms every result has, with the facts every result has.
    let seed = seed_from_document(&r.documents[3]).unwrap();
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let (m, record) = r.db.bound(kind, 4);
        assert!(m.completes_a_seed(), "{kind:?}");
        assert_eq!((m.skipped_updates, m.reseed), (1, Some(Reseed::Parted)));
        assert_eq!(m.pca_start, None, "{kind:?}");
        assert!(record.seed_sha256.is_some() && record.previous.is_none());
    }
    let (m, _) = r.db.bound(MathKind::Repness, 4);
    assert!(!m.completes_a_seed());
    let pca = r.db.result(MathKind::Pca, 4);
    assert_eq!(read_pca(&pca.output).unwrap().pca, seed.pca.pca);
    assert_eq!(pca.facts["skipped_updates"], 1);
    assert_eq!(pca.facts["reseed"], "parted");
    assert_eq!(pca.facts.get(observe::ALTERNATIVES_UNSEEDED), None);
    let kmeans = r.db.result(MathKind::Kmeans, 4);
    assert_eq!(read_kmeans(&kmeans.output).unwrap(), seed.kmeans);
    assert_eq!(kmeans.facts[observe::ALTERNATIVES_UNSEEDED], true);
    // The chain computes from update 5 on: no window, the reason on every line.
    let after = r.run(5, 10);
    for line in &after {
        assert_eq!(line["chain"], after[0]["chain"], "{line}");
        assert_eq!(line["skipped_since_seed"], 0, "{line}");
        after_a_completed_seed(line);
        let kmeans =
            r.db.result(MathKind::Kmeans, line["math_tick"].as_i64().unwrap());
        assert_eq!(kmeans.facts[observe::ALTERNATIVES_UNSEEDED], true);
    }
    for line in &after[..4] {
        assert_eq!(line["column_order_equal"], true, "{line}");
        assert_eq!(line["base_clusters_equal"], true, "{line}");
        assert_eq!(line["pca_comps_equal"], true, "{line}");
    }
}

/// A vote on a comment new to the conversation, with `created` at or below
/// update 4's T, commits after Python read update 4 and before the PCA job
/// of the seed at update 4 (update 3 passed over) reads the votes. The
/// fold then holds a comment Python's document does not. The seed is still
/// Python's finished result: the document's values for its comments, bit
/// for bit, and the new comment aligned by its id (`steps::completed_pca`);
/// every job of the update succeeds, and the chain goes on at update 5.
#[test]
fn a_late_vote_on_a_comment_the_seed_does_not_hold_is_aligned_and_the_chain_goes_on() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.python_writes(3, |_| {});
    r.python_writes(4, |_| {});
    let s = settings(&[ZID]);
    assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    let mut late = export_votes(VW_VOTES)[0];
    late.tid = Tid(999_999);
    late.created = r.cuts[3];
    r.db.store_votes(&[late]);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &s, 3);
    let (m, _) = r.db.bound(MathKind::Pca, 4);
    assert!(m.completes_a_seed());
    let pca = read_pca(&r.db.result(MathKind::Pca, 4).output).unwrap();
    let seed = seed_from_document(&r.documents[3]).unwrap().pca;
    let n = seed.order.cols.len();
    assert_eq!(pca.order.cols[..n], seed.order.cols[..]);
    assert_eq!(pca.order.cols[n..], [Tid(999_999)]);
    assert_eq!(pca.pca.center[..n], seed.pca.center[..]);
    for (got, doc) in pca.pca.comps.iter().zip(&seed.pca.comps) {
        assert_eq!(got[..n], doc[..]);
        assert_eq!(got[n..], [1.0]);
    }
    let kmeans = read_kmeans(&r.db.result(MathKind::Kmeans, 4).output).unwrap();
    assert_eq!(kmeans, seed_from_document(&r.documents[3]).unwrap().kmeans);
    let lines: Vec<Value> = r.lines.lock().unwrap()[before..]
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["math_tick"], 4, "{}", lines[0]);
    assert_ne!(lines[0]["verdict"], "not_compared", "{}", lines[0]);
    let line = r.update(5, |_| {});
    assert_eq!(
        line["chain"], lines[0]["chain"],
        "the chain goes on: {line}"
    );
    assert_eq!(line["updates_since_seed"], 1, "{line}");
}

/// Updates 1 and 2 followed, 3 passed over, the seed at 4 and update 5
/// followed: nothing differs at 5. The build before this said `agrees`
/// there, judged 0, for a line whose k and groups no comparison can judge.
/// It says `agrees_in_part`, judged: the fields no reason covers (all but
/// k, the groups and their centres, by `alternatives_unseeded`) were
/// compared and equal; every `<field>_equal` stays as compared.
#[test]
fn a_line_after_a_seed_after_a_gap_where_nothing_differs_agrees_in_part() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.python_writes(3, |_| {});
    assert_eq!(r.update(4, |_| {})["verdict"], "seed");
    let line = r.update(5, |_| {});
    assert_eq!(names(&line, "differing"), Vec::<String>::new(), "{line}");
    assert_eq!(
        names(&line, "window_reasons"),
        ["alternatives_unseeded"],
        "{line}"
    );
    assert_eq!(line["verdict"], "agrees_in_part", "{line}");
    assert_eq!(line["judged"], 1, "{line}");
    for field in [
        "k",
        "groups",
        "group_centers",
        "pca_center",
        "base_clusters",
    ] {
        assert_eq!(line[format!("{field}_equal")], true, "{field}: {line}");
    }
}

/// Back to the build before this and forward again: this build seeds the chains at
/// update 4 after update 3 passed over and follows update 5; another
/// build's job then stores update 6 without the fact
/// `alternatives_unseeded` (here: the k-means result of update 6 with the
/// fact taken out and another code digest, which is what the build before
/// it stores), and keep-one retention removes every older result, the
/// seed's included. This build then follows updates 7 to 10. The fact is
/// read again from the chain's first job's own manifest, which every build
/// leaves as it is: every line names `alternatives_unseeded`, and
/// `other_code` (the chain holds a result of other code since this build
/// seeded it), and k (2 against Python's 3) is not judged (the build before
/// the one that read the fact again judged it on all four).
#[test]
fn after_another_builds_job_the_chain_seeded_after_a_gap_is_still_known_as_such() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.cut = true;
    r.python_writes(3, |_| {});
    assert_eq!(r.update(4, |_| {})["verdict"], "seed");
    r.update(5, |_| {});
    r.update(6, |_| {});
    let six = r.db.result(MathKind::Kmeans, 6);
    assert_eq!(six.facts[observe::ALTERNATIVES_UNSEEDED], true);
    let mut facts = six.facts.clone();
    facts
        .as_object_mut()
        .unwrap()
        .remove(observe::ALTERNATIVES_UNSEEDED);
    r.db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    r.db.su
        .execute(
            "UPDATE math_job_results SET facts=$3, code_digest=$4 WHERE env=$1 AND job_id=$2",
            &[&ENV, &six.job_id, &facts, &"0".repeat(64)],
        )
        .unwrap();
    r.db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
    let mut login = r.db.login();
    let kept = keep_one(&mut login, &mut r.db.su, &mut RetentionState::default());
    assert_eq!(
        kept,
        held(&[("math_kmeans", 6), ("math_pca", 6), ("math_repness", 6)])
    );
    for tick in 7..=10 {
        let line = r.update(tick, |_| {});
        after_a_completed_seed_naming(&line, &["alternatives_unseeded", "other_code"]);
        let kmeans = r.db.result(MathKind::Kmeans, tick as i64);
        assert_eq!(
            kmeans.facts[observe::ALTERNATIVES_UNSEEDED],
            true,
            "update {tick}"
        );
        assert_eq!(kmeans.facts[observe::OTHER_CODE], true, "update {tick}");
        assert_eq!(line["judged"], 0, "k apart is not judged: {line}");
    }
}

/// What another build leaves of a result this one stored: another code
/// digest, and its facts without the keys only this build writes. (Its
/// output is this build's: what the comparison cannot know is what the other
/// code carried, never what it computed.)
fn as_another_builds(r: &mut Replay, kind: MathKind, tick: i64) {
    let row = r.db.result(kind, tick);
    let mut facts = row.facts.clone();
    for key in [
        observe::ALTERNATIVES_UNSEEDED,
        observe::GAP_NOT_FOUND,
        observe::OTHER_CODE,
    ] {
        facts.as_object_mut().unwrap().remove(key);
    }
    r.db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    r.db.su
        .execute(
            "UPDATE math_job_results SET facts=$3, code_digest=$4 WHERE env=$1 AND job_id=$2",
            &[&ENV, &row.job_id, &facts, &"0".repeat(64)],
        )
        .unwrap();
    r.db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
}

/// Update `tick`'s k-means job admitted as another build admits it under a
/// PCA chain's first job that completed a seed after a gap: with no update
/// counted, so its first job does not complete the seed (the PCA result's
/// `reseed` and `skipped_updates` facts are out of its sight while it is
/// admitted, and back after). Then it runs here.
fn kmeans_admitted_as_another_build(r: &mut Replay, tick: i64) {
    let pca = r.db.result(MathKind::Pca, tick);
    let mut unseen = pca.facts.clone();
    for key in ["reseed", "skipped_updates"] {
        unseen.as_object_mut().unwrap().remove(key);
    }
    let set = |r: &mut Replay, facts: &Value| {
        r.db.su
            .execute(
                "UPDATE math_job_results SET facts=$3 WHERE env=$1 AND job_id=$2",
                &[&ENV, &pca.job_id, facts],
            )
            .unwrap();
    };
    set(r, &unseen);
    assert_eq!(r.w.admit(&settings(&[ZID])).unwrap().admitted().len(), 1);
    set(r, &pca.facts);
    assert!(matches!(
        r.w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let (m, _) = r.db.bound(MathKind::Kmeans, tick);
    assert!(!m.completes_a_seed() && m.skipped_updates == 0, "{m:?}");
}

/// The representativeness job of the update whose PCA and k-means results
/// are stored: its line.
fn representativeness_line(r: &mut Replay) -> Value {
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 1);
    serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap()
}

/// A line on a chain that other code wrote to since this build last seeded
/// it: `other_code` named, never `agrees`, nothing explained by the groups
/// left unexplained, and k apart never judged. How many lines had k apart.
fn after_other_code(line: &Value) -> usize {
    assert!(
        names(line, "window_reasons").contains(&"other_code".to_owned()),
        "{line}"
    );
    assert_ne!(line["verdict"], "agrees", "{line}");
    assert!(
        names(line, "unexplained")
            .iter()
            .all(|f| !BY_THE_GROUPS[..3].contains(&f.as_str())),
        "{line}"
    );
    if line["k_rust"] == line["k_python"] {
        return 0;
    }
    if names(line, "unexplained").is_empty() {
        assert_eq!(line["judged"], 0, "k apart is not judged: {line}");
    }
    1
}

/// Updates `from` to 10 after other code wrote to the k-means chain: every
/// line `after_other_code`, every k-means result carrying the fact, and k
/// apart on some.
fn followed_after_other_code(r: &mut Replay, from: usize) {
    let mut k_apart = 0;
    for tick in from..=10 {
        let line = r.update(tick, |_| {});
        k_apart += after_other_code(&line);
        let facts = r.db.result(MathKind::Kmeans, tick as i64).facts;
        assert_eq!(facts[observe::OTHER_CODE], true, "update {tick}");
    }
    assert!(k_apart > 0, "k apart at some update");
}

/// Seeded after a gap at update 4 (3 passed over) by this build, which
/// follows update 5. At update 6 the PCA and k-means jobs run, and another
/// build stores the k-means result (as it would, without the facts only this
/// build writes); this build runs the representativeness. This build cannot
/// prove there is no gap behind the chain: the line at 6 and every line
/// after names `other_code` and leaves k (2 against Python's 3), the groups
/// and their centres unjudged (the build before this judged k at 6).
#[test]
fn this_builds_pca_with_another_builds_kmeans_leaves_k_unjudged() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.cut = true;
    r.python_writes(3, |_| {});
    assert_eq!(r.update(4, |_| {})["verdict"], "seed");
    r.update(5, |_| {});
    pca_alone(&mut r, 6);
    assert_eq!(r.w.admit(&settings(&[ZID])).unwrap().admitted().len(), 1);
    assert!(matches!(
        r.w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    as_another_builds(&mut r, MathKind::Kmeans, 6);
    let line = representativeness_line(&mut r);
    assert_eq!(line["math_tick"], 6, "{line}");
    assert_eq!(after_other_code(&line), 1, "k apart at 6: {line}");
    followed_after_other_code(&mut r, 7);
}

/// This build completes the seed after a gap at update 4's PCA alone; the
/// k-means job of 4 is admitted as another build admits it (no gap counted)
/// and run by this build, or by the other build. The admission this chain
/// descends from is not this build's: every line from 5 names `other_code`
/// and leaves k unjudged (the build before this said `agrees` at 5 and
/// judged k 2 against 3 at 9 and 10).
#[test]
fn another_builds_kmeans_admission_under_this_builds_pca_leaves_k_unjudged() {
    for other_ran in [false, true] {
        let mut r = Replay::new(KSWITCH);
        r.run(1, 2);
        r.cut = true;
        r.python_writes(3, |_| {});
        pca_alone(&mut r, 4);
        kmeans_admitted_as_another_build(&mut r, 4);
        let root = r.db.result(MathKind::Kmeans, 4);
        assert_eq!(root.facts[observe::OTHER_CODE], true, "{}", root.facts);
        if other_ran {
            as_another_builds(&mut r, MathKind::Kmeans, 4);
        }
        let line = representativeness_line(&mut r);
        assert_eq!(line["math_tick"], 4, "{line}");
        assert_eq!(line["judged"], 0, "{line}");
        followed_after_other_code(&mut r, 5);
    }
}

/// This build admits update 4's PCA job, seeded after a gap (3 passed
/// over); another build runs it (as it reruns a queued seed) and admits the
/// k-means job of 4 with no gap counted; this build runs that and the rest.
/// Every line from 4 names `other_code` and leaves k unjudged; the PCA and
/// base clusters are judged as ever (the build before this judged k after
/// such a rerun).
#[test]
fn another_build_rerunning_a_queued_seed_leaves_k_unjudged() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.cut = true;
    r.python_writes(3, |_| {});
    pca_alone(&mut r, 4);
    assert!(r.db.bound(MathKind::Pca, 4).0.completes_a_seed());
    as_another_builds(&mut r, MathKind::Pca, 4);
    kmeans_admitted_as_another_build(&mut r, 4);
    let line = representativeness_line(&mut r);
    assert_eq!(line["math_tick"], 4, "{line}");
    assert!(
        names(&line, "window_reasons").contains(&"other_code".to_owned()),
        "{line}"
    );
    followed_after_other_code(&mut r, 5);
    assert_eq!(
        r.db.result(MathKind::Pca, 5).facts[observe::OTHER_CODE],
        true
    );
}

/// The due job of `kind` admitted as another build admits it when the chain's
/// newest job is not at the update before: the chain goes on from that job,
/// with no new seed for the update between (this build seeds the chain again
/// there). The admission is this build's own, told the chain's newest job is
/// at the update before (the manifest's tick for it is the simulation's; the
/// rows hold the job's own, which is what the step reads).
fn admitted_across_a_missing_update(r: &mut Replay, kind: MathKind) {
    let s = settings(&[ZID]);
    let mut login = r.db.login();
    let mut d = due::due(&mut login, &s)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == kind)
        .unwrap();
    let tick = d.view.source_tick().unwrap();
    let Some(due::Start::After(p)) = &mut d.start else {
        panic!("{kind:?} continues its chain: {d:?}");
    };
    assert!(p.tick < tick - 1, "a missing update lies between: {d:?}");
    p.tick = tick - 1;
    if let Some(tail) = d.view.chain.as_mut().and_then(|c| c.tail.as_mut()) {
        tail.tick = tick - 1;
    }
    if let Some(up) = d.view.upstream.as_mut() {
        up.between = 0;
    }
    let acted = math::admission::act(&mut login, &s, &d).unwrap();
    assert!(
        !matches!(acted.outcome, math::admission::Outcome::Skipped(_)),
        "{acted:?}"
    );
}

/// The stored result of `kind` at `tick` was bound to continue from the
/// result of `kind` at `from` (its previous result, or for a PCA chain
/// seeded again its PCA start), completes no seed, and was stored by this
/// build with the fact `other_code`.
fn bound_across(r: &mut Replay, kind: MathKind, tick: i64, from: i64) -> Manifest {
    let (m, _) = r.db.bound(kind, tick);
    assert!(!m.completes_a_seed(), "{m:?}");
    let link = m.previous.clone().or(m.pca_start.clone()).unwrap();
    assert_eq!(link.job_id, r.db.result(kind, from).job_id.to_string());
    let row = r.db.result(kind, tick);
    assert_eq!(row.code_digest, math::steps::code_digest());
    assert_eq!(row.facts[observe::OTHER_CODE], true, "{}", row.facts);
    m
}

/// A line on a chain that continued across a missing update: `other_code`
/// named, never `agrees` (where nothing differs, `agrees_in_part` or
/// `equal_unjudged`; at the seed of a chain itself, `agrees_at_seed`, which
/// is never judged), k, the groups and their centres never unexplained, and
/// any difference in the PCA or the base clusters judged as ever. Whether k
/// was apart.
fn across_a_missing_update(line: &Value) -> usize {
    let k_apart = after_other_code(line);
    let unexplained = names(line, "unexplained");
    if names(line, "differing").is_empty() && line["updates_since_seed"] == 0 {
        assert_eq!(line["verdict"], "agrees_at_seed", "{line}");
        assert_eq!(line["judged"], 0, "{line}");
    } else if names(line, "differing").is_empty() {
        assert!(
            ["agrees_in_part", "equal_unjudged"].contains(&line["verdict"].as_str().unwrap()),
            "{line}"
        );
    } else if !unexplained.is_empty() {
        assert_eq!(line["verdict"], "differs", "{line}");
        assert_eq!(line["judged"], 1, "{line}");
    }
    k_apart
}

/// Python's k switches through update `last`; the PCA jobs of the next two
/// run alone; another build admits the k-means job of the second from the
/// k-means result of `last` (one update between, which this build would
/// seed the chain again for) and this build runs it and the rest. Every line
/// from there names `other_code` and leaves k unjudged. The build before this
/// said `differs` and judged k 2 against Python's 3 at 10 after 3 to 5, and
/// `agrees` at 9 and 10 after 2 to 4.
#[test]
fn a_kmeans_job_admitted_across_a_missing_update_leaves_k_unjudged() {
    for (last, k_apart_by_10) in [(3, true), (2, false)] {
        let mut r = Replay::new(KSWITCH);
        r.run(1, last);
        r.cut = true;
        pca_alone(&mut r, last + 1);
        pca_alone(&mut r, last + 2);
        admitted_across_a_missing_update(&mut r, MathKind::Kmeans);
        assert!(matches!(
            r.w.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        ));
        let at = last as i64 + 2;
        bound_across(&mut r, MathKind::Kmeans, at, last as i64);
        let line = representativeness_line(&mut r);
        assert_eq!(line["math_tick"], at, "{line}");
        let mut k_apart = across_a_missing_update(&line);
        for tick in last + 3..=10 {
            let line = r.update(tick, |_| {});
            k_apart += across_a_missing_update(&line);
            let facts = r.db.result(MathKind::Kmeans, tick as i64).facts;
            assert_eq!(facts[observe::OTHER_CODE], true, "update {tick}");
        }
        if k_apart_by_10 {
            assert!(k_apart > 0, "k apart at some update after {last}");
        }
    }
}

/// Python restarts before update `at`; this build follows update `at` - 2
/// and Python writes `at` - 1 and `at`; another build admits the PCA job of
/// `at`, a new chain whose iteration starts from the result of `at` - 2
/// (`pca_start`, one update between, with no update counted: this build
/// would complete Python's seed instead), and this build runs it and the
/// rest. Every line from `at` names `other_code`, never `agrees`, and every
/// PCA result from `at` carries the fact. The build before this said
/// `agrees`, judged, at 8 to 10 after a restart at 3, and `agrees` at 7 to
/// 10 after one at 6.
#[test]
fn a_pca_chain_started_across_a_missing_update_leaves_k_unjudged() {
    for (recording, at) in [(RESTART_3, 3), (RESTART, 6)] {
        let mut r = Replay::new(recording);
        r.run(1, at - 2);
        r.cut = true;
        r.python_writes(at - 1, |_| {});
        r.python_writes(at, |_| {});
        admitted_across_a_missing_update(&mut r, MathKind::Pca);
        let before = r.lines.lock().unwrap().len();
        drive(&mut r.w, &settings(&[ZID]), 3);
        let m = bound_across(&mut r, MathKind::Pca, at as i64, at as i64 - 2);
        assert!(m.pca_start.is_some() && m.reseed.is_some(), "{m:?}");
        assert_eq!(m.skipped_updates, 0, "{m:?}");
        let line: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
        assert_eq!(line["math_tick"], at as i64, "{line}");
        across_a_missing_update(&line);
        for tick in at..=10 {
            if tick > at {
                across_a_missing_update(&r.update(tick, |_| {}));
            }
            let pca = r.db.result(MathKind::Pca, tick as i64);
            assert_eq!(pca.code_digest, math::steps::code_digest());
            assert_eq!(pca.facts[observe::OTHER_CODE], true, "update {tick}");
        }
    }
}

/// A conversation that Python updates faster than its chains follow: every
/// second update is written and passed over. The next admission seeds again
/// (an update was passed over; at 5, 7 and 9 the row order had parted too),
/// so no chain gets past its first update: each line is Python's own
/// document of its update, stored intact, says `seed` and is never judged,
/// and the conversation is many chains under one `first_chain`.
#[test]
fn a_conversation_updated_in_bursts_is_never_judged_and_is_one_conversation_in_the_lines() {
    let mut r = Replay::new(KSWITCH);
    let first = r.update(1, |_| {});
    let conversation = first["first_chain"].clone();
    assert_eq!(conversation, first["chain"]);
    let mut chains = vec![first["chain"].clone()];
    for tick in [3, 5, 7, 9] {
        r.python_writes(tick - 1, |_| {});
        let line = r.update(tick, |_| {});
        assert_eq!(line["updates_since_seed"], 0, "{line}");
        assert_eq!(line["skipped_updates"], 1, "{line}");
        assert_eq!(
            names(&line, "window_reasons"),
            [
                "reseeded_parted",
                "skipped_updates",
                "alternatives_unseeded"
            ],
            "{line}"
        );
        // Everything is equal, and everything it is equal to is a copy.
        assert_eq!(line["verdict"], "seed", "{line}");
        assert_eq!(line["judged"], 0, "{line}");
        assert_eq!(line["first_chain"], conversation, "{line}");
        assert!(!chains.contains(&line["chain"]), "a new chain: {line}");
        chains.push(line["chain"].clone());
    }
    assert_eq!(chains.len(), 5);
}

/// A participant who came into the conversation since the document before is
/// left out of Python's document, with their base cluster.
fn leave_out(doc: &mut Value, pid: &Value) {
    let base = &mut doc["base-clusters"];
    let at = base["members"]
        .as_array()
        .unwrap()
        .iter()
        .position(|m| *m == json!([pid]))
        .expect("a base cluster of their own");
    let id = base["id"][at].clone();
    for key in ["id", "members", "x", "y", "count"] {
        base[key].as_array_mut().unwrap().remove(at);
    }
    let without = |list: &mut Value, gone: &Value| {
        list.as_array_mut().unwrap().retain(|v| v != gone);
    };
    without(&mut doc["in-conv"], pid);
    for g in doc["group-clusters"].as_array_mut().unwrap() {
        without(&mut g["members"], &id);
    }
}

/// An update passed over cannot change who is in conversation once there were
/// seven comments and fifteen participants in at the chain's first update, as
/// here. The seed after it is Python's document as written, one participant
/// short (so the seed's own line agrees on the set: it is a copy); at the next
/// update Python's set is still one short where the chain's, computed from
/// the votes, is not: a difference that neither the update passed over nor
/// the reason the seed leaves (`alternatives_unseeded`) explains, judged.
#[test]
fn an_update_passed_over_does_not_excuse_the_in_conversation_set_here() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 1);
    for (kind, fact, least) in [
        (MathKind::Pca, "comments", 7),
        (MathKind::Kmeans, "in_conv", 15),
    ] {
        let at_root = r.db.result(kind, 1).facts[fact].as_i64().unwrap();
        assert!(at_root >= least, "{fact} {at_root}");
    }
    // Someone who came in since, so the list has lost no one.
    let before = r.documents[0]["in-conv"].as_array().unwrap().clone();
    let list = r.documents[2]["in-conv"].as_array().unwrap();
    let new = list.iter().rfind(|p| !before.contains(p)).unwrap().clone();
    r.python_writes(2, |_| {});
    let line = r.update(3, |doc| leave_out(doc, &new));
    assert_eq!(line["updates_since_seed"], 0, "seeded again: {line}");
    assert_eq!(
        names(&line, "window_reasons"),
        [
            "reseeded_parted",
            "skipped_updates",
            "alternatives_unseeded"
        ],
        "{line}"
    );
    assert_eq!(
        line["in_conv_equal"], true,
        "the seed is the document: {line}"
    );
    let line = r.update(4, |doc| leave_out(doc, &new));
    assert_eq!(line["participants_in_one_in_conv_only"], 1, "{line}");
    assert_eq!(line["verdict"], "differs", "{line}");
    assert!(names(&line, "unexplained").contains(&"in_conv".to_owned()));
    assert_eq!(names(&line, "window_reasons"), ["alternatives_unseeded"]);
    assert_eq!(line["judged"], 1, "{line}");
}

/// Stands between the worker and the database, passing everything on. Once
/// armed, the next COMMIT of a transaction that inserted a math result is let
/// through to the server, and its answer is not let back: both ends are closed.
struct LosesACommit {
    armed: Arc<AtomicBool>,
    lost: Arc<AtomicUsize>,
    at: String,
}

impl LosesACommit {
    fn before(server: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let (armed, lost) = (Arc::default(), Arc::default());
        let of = (Arc::clone(&armed), Arc::clone(&lost));
        // Lives as long as the test's process; a connection ends with either end.
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(upstream) = TcpStream::connect(&server) else {
                    continue;
                };
                Self::relay(client, upstream, of.clone());
            }
        });
        Self { armed, lost, at }
    }

    fn relay(client: TcpStream, server: TcpStream, of: (Arc<AtomicBool>, Arc<AtomicUsize>)) {
        let has = |bytes: &[u8], text: &[u8]| bytes.windows(text.len()).any(|w| w == text);
        let both = || (client.try_clone().unwrap(), server.try_clone().unwrap());
        let cut = Arc::new(AtomicBool::new(false));
        let cutting = cut.clone();
        let (armed, lost) = of;
        let (mut from, mut to) = both();
        std::thread::spawn(move || {
            let (mut buffer, mut result) = (vec![0; 1 << 16], false);
            while let Ok(n @ 1..) = from.read(&mut buffer) {
                let sent = &buffer[..n];
                result |= has(sent, b"INSERT INTO public.math_job_results");
                if has(sent, b"COMMIT\0")
                    && std::mem::take(&mut result)
                    && armed.swap(false, Ordering::SeqCst)
                {
                    cutting.store(true, Ordering::SeqCst);
                }
                if to.write_all(sent).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Both);
        });
        let (mut to, mut from) = both();
        std::thread::spawn(move || {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(n @ 1..) = from.read(&mut buffer) {
                if cut.load(Ordering::SeqCst) {
                    // The server has committed once it says so.
                    if has(&buffer[..n], b"COMMIT\0") {
                        lost.fetch_add(1, Ordering::SeqCst);
                        break;
                    }
                } else if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(Shutdown::Both);
            let _ = from.shutdown(Shutdown::Both);
        });
    }
}

/// The representativeness step, which arms the lost COMMIT in the computation
/// of one update: the next result stored is its own.
struct ThenTheCommit {
    inner: MathStep,
    armed: Arc<AtomicBool>,
    at: i64,
}

impl Step for ThenTheCommit {
    fn kind(&self) -> MathKind {
        MathKind::Repness
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        if job.order_key() == self.at {
            self.armed.store(true, Ordering::SeqCst);
        }
        self.inner.run(job, read)
    }
}

/// The finish of update 2's representativeness commits and its answer is lost.
/// The worker finds the result stored, so the job succeeded, and the update has
/// its line like any other.
#[test]
fn a_finish_whose_commit_went_unanswered_still_has_its_line() {
    let server = url_for("", "postgres");
    let server = server.split('@').nth(1).unwrap().trim_end_matches('/');
    let proxy = LosesACommit::before(server.to_owned());
    let limits = ReadLimits::default;
    let mut r = Replay::with(KSWITCH, |db| {
        db.through = Some(proxy.at.clone());
        Steps::new()
            .with(Box::new(MathStep::new(MathKind::Pca, limits())))
            .with(Box::new(MathStep::new(MathKind::Kmeans, limits())))
            .with(Box::new(ThenTheCommit {
                inner: MathStep::new(MathKind::Repness, limits()),
                armed: proxy.armed.clone(),
                at: 2,
            }))
    });
    r.run(1, 1);
    assert_eq!(proxy.lost.load(Ordering::SeqCst), 0);
    // `update` holds every job of it to having succeeded, and to one line.
    let line = r.update(2, |_| {});
    assert_eq!(proxy.lost.load(Ordering::SeqCst), 1, "the answer was lost");
    unequal_is_expected(&line);
    assert_eq!(line["updates_since_seed"], 1);
    assert_eq!(
        line["job_id"],
        r.db.result(MathKind::Repness, 2).job_id.to_string()
    );
    assert_eq!(r.update(3, |_| {})["updates_since_seed"], 2);
}

/// The id that outlives a new seed, at ten thousand chains under one key and
/// as many under others: one step down the index of 000051, on the worker's
/// login, with and without the planner's statistics.
#[test]
fn the_first_chain_of_a_key_is_one_index_lookup_at_ten_thousand_chains() {
    let mut db = Db::new();
    let key = due::chain_key(ZID, LABEL, MathKind::Pca, None);
    db.su
        .batch_execute(&format!(
            "SET session_replication_role=replica;
             CREATE TEMP TABLE c AS SELECT i, gen_random_uuid() AS root FROM generate_series(1,20000) i;
             INSERT INTO math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,output,output_sha256)
               SELECT '{ENV}', root, {ZID}, root,
                 CASE WHEN i<=10000 THEN '{key}' ELSE encode(sha256(convert_to('k'||i,'UTF8')),'hex') END,
                 i, repeat('a',64), convert_to(repeat('x',1000),'UTF8'),
                 encode(sha256(convert_to(repeat('x',1000),'UTF8')),'hex')
               FROM c ORDER BY random();
             SET session_replication_role=origin;",
            key = key.as_str()
        ))
        .unwrap();
    let oldest: Uuid = db
        .su
        .query_one("SELECT root FROM c WHERE i=1", &[])
        .unwrap()
        .get(0);
    let mut login = db.login();
    for analyzed in [false, true] {
        if analyzed {
            db.su.batch_execute("ANALYZE math_job_results").unwrap();
        }
        let found: Uuid = login
            .query_one(observe::FIRST_CHAIN_SQL, &[&ENV, &key.as_str()])
            .unwrap()
            .get(0);
        assert_eq!(found, oldest);
        let sql = observe::FIRST_CHAIN_SQL
            .replace("$1", &format!("'{ENV}'"))
            .replace("$2", &format!("'{}'", key.as_str()));
        let plan: Value = login
            .query_one(
                &format!("EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) {sql}"),
                &[],
            )
            .unwrap()
            .get(0);
        println!("{plan}");
        let scan = &plan[0]["Plan"]["Plans"][0];
        assert_eq!(scan["Node Type"], "Index Scan", "{plan}");
        assert_eq!(scan["Index Name"], "math_job_results_newest", "{plan}");
        assert_eq!(scan["Scan Direction"], "Backward", "{plan}");
        let blocks = ["Shared Hit Blocks", "Shared Read Blocks"]
            .map(|b| scan[b].as_i64().unwrap())
            .iter()
            .sum::<i64>();
        assert!(blocks <= 8, "{blocks} blocks: {plan}");
    }
}

/// The representativeness step, which changes the update's stored capture once
/// it has read it: the comparison after it finds the capture as `sql` left it.
struct ThenTheCapture {
    inner: MathStep,
    su_url: String,
    sql: &'static str,
    at: i64,
}

impl Step for ThenTheCapture {
    fn kind(&self) -> MathKind {
        MathKind::Repness
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        let read = self.inner.read(db, job)?;
        if job.order_key() == self.at {
            let digest = job.source_id().split_once(";capture:").unwrap().1;
            let mut su = Client::connect(&self.su_url, NoTls).unwrap();
            su.batch_execute(
                "ALTER TABLE math_job_inputs DROP CONSTRAINT IF EXISTS math_job_inputs_check",
            )
            .unwrap();
            assert_eq!(su.execute(self.sql, &[&digest]).unwrap(), 1);
        }
        Ok(read)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        self.inner.run(job, read)
    }
}

fn a_capture_gone_bad(sql: &'static str, reason: &str) {
    let limits = ReadLimits::default;
    let mut r = Replay::with(KSWITCH, |db| {
        Steps::new()
            .with(Box::new(MathStep::new(MathKind::Pca, limits())))
            .with(Box::new(MathStep::new(MathKind::Kmeans, limits())))
            .with(Box::new(ThenTheCapture {
                inner: MathStep::new(MathKind::Repness, limits()),
                su_url: url_for(&db.name, "postgres"),
                sql,
                at: 2,
            }))
    });
    r.run(1, 1);
    // `update` holds every job of it to having succeeded.
    let line = r.update(2, |_| {});
    assert_eq!(line["verdict"], "not_compared", "{line}");
    assert_eq!(line["reason"], reason);
    assert!(line["chain"].is_null() && line["groups_equal"].is_null());
    assert_eq!(r.db.result(MathKind::Repness, 2).order_key, 2);
    // The chain goes on from it, and the next update is compared again.
    let line = r.update(3, |_| {});
    unequal_is_expected(&line);
    assert_eq!(line["updates_since_seed"], 2);
    assert_eq!(
        r.db.count("SELECT count(*) FROM math_job_chains WHERE state <> 'active'"),
        0
    );
}

#[test]
fn an_unreadable_capture_is_not_compared_and_the_job_succeeds_and_the_loop_goes_on() {
    a_capture_gone_bad(
        "UPDATE math_job_inputs SET body='{}' WHERE digest=$1",
        "capture_unreadable",
    );
}

#[test]
fn a_missing_capture_is_not_compared_and_the_job_succeeds_and_the_loop_goes_on() {
    a_capture_gone_bad(
        "DELETE FROM math_job_inputs WHERE digest=$1",
        "capture_missing",
    );
}

#[test]
fn a_document_whose_representativeness_has_another_shape_is_not_compared() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 1);
    let line = r.update(2, |d| d["repness"] = json!(7));
    assert_eq!(line["verdict"], "not_compared", "{line}");
    assert_eq!(line["reason"], "document_unreadable");
    unequal_is_expected(&r.update(3, |_| {}));
}

fn job_rows_and_versions(db: &mut Db) -> i64 {
    let sql =
        "SELECT (SELECT count(*) FROM math_job_inputs) + (SELECT count(*) FROM math_job_results)
       + (SELECT count(*) FROM math_job_admissions) + (SELECT count(*) FROM math_job_chains)
       + (SELECT count(*) FROM polis_queue_logs) + (SELECT count(*) FROM polis_queue_attempts)
       + (SELECT sum(version) FROM polis_queue_jobs)::bigint";
    db.count(sql)
}

#[test]
fn the_comparison_writes_nothing() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    let repness = r.db.result(MathKind::Repness, 2);
    // Everything the database holds of the jobs, before and after comparing
    // the same update again on the worker's login.
    let before = job_rows_and_versions(&mut r.db);
    let ctx = repness_ctx(&mut r.db, repness.job_id);
    let mut db = r.db.login();
    let again: Value = serde_json::from_str(&observe::observation(Some(&mut db), &ctx)).unwrap();
    let mut first: Value = serde_json::from_str(r.lines.lock().unwrap().last().unwrap()).unwrap();
    let mut again_without_times = again;
    for line in [&mut first, &mut again_without_times] {
        line.as_object_mut()
            .unwrap()
            .retain(|k, _| !k.ends_with("_ms"));
    }
    assert_eq!(
        again_without_times, first,
        "the same stored rows give the same line"
    );
    assert_eq!(job_rows_and_versions(&mut r.db), before);
    assert!(!db.is_closed());
}

/// The context of a finished representativeness job, as the worker had it
/// (what the comparison reads of it: its ids, tick and admission manifest).
fn repness_ctx(db: &mut Db, job: Uuid) -> JobContext {
    let row = db
        .su
        .query_one(
            "SELECT r.run_id, r.input_sha256, r.config_sha256 FROM polis_queue_runs r              JOIN polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id              WHERE q.env=$1 AND q.job_id=$2",
            &[&ENV, &job],
        )
        .unwrap();
    let lease = polis_queue_adapter::jobs::math::store::Lease {
        env: ENV.into(),
        job_id: job,
        run_id: row.get(0),
        owner_id: Uuid::new_v4(),
        attempt_id: Uuid::new_v4(),
        lease_epoch: "1".into(),
        input_sha256: row.get(1),
        config_sha256: row.get(2),
    };
    store::job_context(&mut db.login(), &lease)
        .unwrap()
        .unwrap()
}

/// The PCA and k-means results a representativeness job is bound to, found
/// without the comparison's code: the k-means its manifest names upstream,
/// and the PCA that k-means result's run record names as folded in.
fn bound_results(db: &mut Db, ctx: &JobContext) -> [store::ResultRow; 2] {
    let manifest: Value = serde_json::from_slice(ctx.manifest()).unwrap();
    let id = |v: &Value| -> Uuid { v["job_id"].as_str().unwrap().parse().unwrap() };
    let kmeans = store::result(&mut db.su, ENV, id(&manifest["upstream"]))
        .unwrap()
        .unwrap();
    let record = store::input(
        &mut db.su,
        ENV,
        ZID,
        kmeans.input_digest.as_deref().unwrap(),
    )
    .unwrap()
    .unwrap();
    let record: Value = serde_json::from_slice(&record).unwrap();
    let pca = store::result(&mut db.su, ENV, id(&record["folded_in"]))
        .unwrap()
        .unwrap();
    assert_eq!(
        (pca.order_key, kmeans.order_key),
        (ctx.order_key(), ctx.order_key())
    );
    [pca, kmeans]
}

/// The facts of a chain's results as a release that did not carry its history
/// stored them: `chain_past` taken out where `condition` holds (an
/// administrator's statement, in this test only). Returns how many rows.
fn strip_carried(db: &mut Db, condition: &str) -> u64 {
    db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    let n = db
        .su
        .execute(
            &format!(
                "UPDATE math_job_results SET facts = facts - 'chain_past'
                 WHERE facts ? 'chain_past' AND {condition}"
            ),
            &[],
        )
        .unwrap();
    db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
    n
}

/// Two runs' lines, key by key, but for the ids each database gave its jobs
/// and the times.
fn same_lines(got: &[Value], want: &[Value]) {
    assert_eq!(got.len(), want.len());
    let without = |line: &Value| {
        let mut line = line.clone();
        line.as_object_mut().unwrap().retain(|k, _| {
            !["job_id", "chain", "first_chain", "read_ms", "compare_ms"].contains(&k.as_str())
        });
        line
    };
    for (got, want) in got.iter().zip(want) {
        assert_eq!(without(got), without(want));
    }
}

/// PCA two updates ahead of the representativeness of update 3: the line of
/// update 3 reads the PCA result of update 3 and the history it carries,
/// which is the one counted from the rows at that update.
#[test]
fn carried_chain_past_equals_the_counted_one_with_pca_ahead_of_representativeness() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    let s = settings(&[ZID]);
    let ran = |w: &mut math::Worker| {
        matches!(
            w.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        )
    };
    // Update 3's PCA and k-means run; its representativeness is admitted and
    // waits.
    r.python_writes(3, |_| {});
    for _ in 0..2 {
        r.w.admit(&s).unwrap();
        assert!(ran(&mut r.w));
    }
    r.w.admit(&s).unwrap();
    // Python writes updates 4 and 5, and a worker of the PCA alone runs them.
    let mut pca = r.db.worker_with("math_pca", Steps::built());
    for tick in [4, 5] {
        r.python_writes(tick, |_| {});
        pca.admit(&s).unwrap();
        assert!(ran(&mut pca), "PCA of update {tick}");
    }
    let of = |kind: &str| {
        format!(
            "SELECT coalesce(max(r.order_key),0) FROM math_job_results r JOIN math_job_chains c
             ON c.env=r.env AND c.root_job_id=r.root_job_id WHERE c.kind='{kind}'"
        )
    };
    assert_eq!(r.db.count(&of("math_pca")), 5);
    assert_eq!(r.db.count(&of("math_repness")), 2);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &s, 5);
    let lines: Vec<Value> = r.lines.lock().unwrap()[before..]
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["math_tick"], 3, "{lines:?}");
    lines.iter().for_each(unequal_is_expected);
    // Update 3's line read update 3's PCA result and its history, not the
    // younger ones of updates 4 and 5 under the same key.
    for line in &lines {
        r.selection_holds(line);
    }
    let (whole, incomplete, without) = r.carried_equals_counted();
    assert_eq!((incomplete, without), (0, 0));
    assert!(whole >= 9, "{whole}");
    unequal_is_expected(&r.update(6, |_| {}));
}

/// A finished job's result and its records removed the existing way, with the
/// worker's own grants: the result, then `math_job_delete`, which splices the
/// admission after it to the one before.
fn remove(login: &mut Client, job: Uuid) {
    let mut tx = login.transaction().unwrap();
    assert_eq!(
        tx.execute(
            "DELETE FROM math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &job]
        )
        .unwrap(),
        1
    );
    let removed: String = tx
        .query_one("SELECT math_job_delete($1,$2)", &[&ENV, &job])
        .unwrap()
        .get(0);
    assert_eq!(removed, "deleted");
    tx.commit().unwrap();
}

/// Update 2's results, every kind, removed from the middle of their chains.
fn remove_update_2(r: &mut Replay) {
    let mut login = r.db.login();
    for kind in [MathKind::Repness, MathKind::Kmeans, MathKind::Pca] {
        let job = r.db.result(kind, 2).job_id;
        remove(&mut login, job);
    }
    // The admission after each removed job names the one before it.
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let (first, third) = (r.db.result(kind, 1).job_id, r.db.result(kind, 3).job_id);
        let previous: Uuid =
            r.db.su
                .query_one(
                    "SELECT previous_job_id FROM math_job_admissions WHERE env=$1 AND job_id=$2",
                    &[&ENV, &third],
                )
                .unwrap()
                .get(0);
        assert_eq!(previous, first, "{kind:?}");
    }
}

/// The same removal under results that carry their history (as newest-only
/// retention will leave them): the next updates' histories are carried on from
/// the newest result, equal to those of the run with nothing removed, and so
/// are their lines.
#[test]
fn a_result_removed_from_under_carried_histories_changes_no_history_and_no_line() {
    let mut whole = Replay::new(KSWITCH);
    let want = whole.run(1, 5);
    let mut r = Replay::new(KSWITCH);
    let mut lines = r.run(1, 3);
    remove_update_2(&mut r);
    // The rows are cut, so counting them is no reference here.
    r.cut = true;
    lines.extend(r.run(4, 5));
    same_lines(&lines, &want);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        for tick in 4..=5 {
            let got = Stored::of(&r.db.result(kind, tick).facts);
            assert_eq!(
                got,
                Stored::of(&whole.db.result(kind, tick).facts),
                "{kind:?} {tick}"
            );
            assert!(matches!(&got, Stored::Present(c) if c.incomplete.is_none()));
        }
    }
}

/// A representativeness job whose PCA result belongs to a chain replaced
/// since: update 5's PCA and k-means run and its representativeness waits;
/// Python restarts and writes update 6, and a worker of the PCA alone seeds a
/// new PCA chain there. Update 5's line reads update 5's PCA result, of the
/// chain no longer active, and the history it carries: the parent reader's
/// for that chain (test 0).
#[test]
fn a_representativeness_job_reading_a_pca_result_of_a_replaced_chain_selects_that_chains_history() {
    let mut r = Replay::new(RESTART);
    r.run(1, 4);
    let s = settings(&[ZID]);
    r.python_writes(5, |_| {});
    for _ in 0..2 {
        r.w.admit(&s).unwrap();
        assert!(matches!(
            r.w.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        ));
    }
    r.w.admit(&s).unwrap();
    let old_pca = r.db.result(MathKind::Pca, 5).root_job_id;
    r.python_writes(6, |_| {});
    let mut pca = r.db.worker_with("math_pca", Steps::built());
    pca.admit(&s).unwrap();
    assert!(matches!(
        pca.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    assert_ne!(r.db.result(MathKind::Pca, 6).root_job_id, old_pca);
    let active: i64 = r.db.count(&format!(
        "SELECT count(*) FROM math_job_chains WHERE root_job_id='{old_pca}' AND state='active'"
    ));
    assert_eq!(active, 0, "the PCA chain of update 5 was replaced");
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &s, 3);
    let lines: Vec<Value> = r.lines.lock().unwrap()[before..]
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["math_tick"], 5, "{lines:?}");
    assert_eq!(lines[0]["chain"], json!(old_pca.to_string()));
    for line in &lines {
        r.selection_holds(line);
    }
    r.carried_equals_counted();
    unequal_is_expected(&r.update(7, |_| {}));
}

/// The k-means step, its first result after a restart given an
/// in-conversation set at or under the greedy floor (as in a conversation of
/// fifteen people or fewer): what the finish stores and the comparison reads
/// of such a root, through the database.
struct SmallAtRestart {
    inner: MathStep,
    at: i64,
}

impl Step for SmallAtRestart {
    fn kind(&self) -> MathKind {
        MathKind::Kmeans
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        let mut out = self.inner.run(job, read)?;
        if job.order_key() == self.at {
            assert_eq!(job.job_id(), job.root_job_id(), "a root");
            out.facts["in_conv"] = json!(12);
        }
        Ok(out)
    }
}

/// A rebuilt k-means root at the floor: the history its result carries, and
/// the comparison's selection of it, are the parent reader's at every update
/// (test 0), and the lines name the small conversation's restart while the
/// root is in the window.
#[test]
fn a_rebuilt_kmeans_root_at_the_floor_is_carried_and_selected_as_the_rows_give_it() {
    let limits = ReadLimits::default;
    let mut r = Replay::with(RESTART, |_| {
        Steps::new()
            .with(Box::new(MathStep::new(MathKind::Pca, limits())))
            .with(Box::new(SmallAtRestart {
                inner: MathStep::new(MathKind::Kmeans, limits()),
                at: 6,
            }))
            .with(Box::new(MathStep::new(MathKind::Repness, limits())))
    });
    let lines = r.run(1, 10);
    for (i, line) in lines.iter().enumerate() {
        let tick = i as i64 + 1;
        let small =
            names(line, "window_reasons").contains(&"restart_small_conversation".to_owned());
        assert_eq!(small, (6..=6 + WINDOW as i64).contains(&tick), "{line}");
    }
    let root = Stored::of(&r.db.result(MathKind::Kmeans, 6).facts)
        .present()
        .unwrap();
    assert_eq!(
        (root.in_conv_at_root, root.updates_since_seed),
        (Some(12), 0)
    );
}

// ------------------------------------------------ the history at a finish, and the re-seed

/// Stands between the worker and the database, passing everything on both
/// ways, and reads what the worker sends. On the worker's own connection (the
/// one that claims jobs) it counts the round trips (a simple query, or the
/// Sync that ends an extended query), records every SQL statement sent (`Q`
/// simple query and `P` extended-query parse), and counts any statements that
/// read a chain's history as an earlier build's finish did.
struct Trips {
    at: String,
    trips: Arc<AtomicUsize>,
    history: Arc<AtomicUsize>,
    statements: Arc<Mutex<Vec<String>>>,
}

impl Trips {
    const HISTORY: [&[u8]; 2] = [
        b"SELECT root_job_id,order_key,facts FROM",
        b"LEFT JOIN public.math_job_inputs i",
    ];

    fn sql_of(kind: u8, body: &[u8]) -> Option<String> {
        let bytes = match kind {
            b'Q' => body.split(|&b| b == 0).next()?,
            b'P' => body.split(|&b| b == 0).nth(1)?,
            _ => return None,
        };
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn before(server: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let (trips, history) = (Arc::<AtomicUsize>::default(), Arc::<AtomicUsize>::default());
        let statements = Arc::new(Mutex::new(Vec::new()));
        let of = (
            Arc::clone(&trips),
            Arc::clone(&history),
            Arc::clone(&statements),
        );
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(upstream) = TcpStream::connect(&server) else {
                    continue;
                };
                let (trips, history, statements) = of.clone();
                let both = || (client.try_clone().unwrap(), upstream.try_clone().unwrap());
                let (mut from, mut to) = both();
                std::thread::spawn(move || {
                    let mut buffer = vec![0; 1 << 16];
                    let (mut main, mut started, mut pending) = (false, false, Vec::new());
                    while let Ok(n @ 1..) = from.read(&mut buffer) {
                        if to.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                        pending.extend_from_slice(&buffer[..n]);
                        loop {
                            let int = |at: usize| {
                                u32::from_be_bytes(pending[at..at + 4].try_into().unwrap()) as usize
                            };
                            if !started {
                                // The startup message, after an SSL or GSS request
                                // the server declined: no type byte.
                                if pending.len() < 8 || pending.len() < int(0) {
                                    break;
                                }
                                started = !matches!(int(4), 80_877_103 | 80_877_104);
                                pending.drain(..int(0));
                                continue;
                            }
                            if pending.len() < 5 || pending.len() < 1 + int(1) {
                                break;
                            }
                            let (kind, end) = (pending[0], 1 + int(1));
                            let body = &pending[5..end];
                            let has = |s: &[u8]| body.windows(s.len()).any(|w| w == s);
                            main |= has(b"pq_claim");
                            if main && matches!(kind, b'Q' | b'S') {
                                trips.fetch_add(1, Ordering::SeqCst);
                            }
                            if main && let Some(sql) = Self::sql_of(kind, body) {
                                statements.lock().unwrap().push(sql);
                            }
                            if main && Self::HISTORY.iter().any(|s| has(s)) {
                                history.fetch_add(1, Ordering::SeqCst);
                            }
                            pending.drain(..end);
                        }
                    }
                });
                let (mut to, mut from) = both();
                std::thread::spawn(move || {
                    let mut buffer = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from.read(&mut buffer) {
                        if to.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                    let _ = to.shutdown(Shutdown::Both);
                });
            }
        });
        Self {
            at,
            trips,
            history,
            statements,
        }
    }
}

/// Update `tick` by hand, one job at a time: each job admitted, then
/// `before` with its kind, then its pass alone. The round trips, history
/// statements, and full SQL statement sequence each pass sent on the worker's
/// connection.
fn counted_update(
    r: &mut Replay,
    trips: &Trips,
    tick: usize,
    mut before: impl FnMut(&mut Replay, MathKind),
) -> Vec<(MathKind, usize, usize, Vec<String>)> {
    r.python_writes(tick, |_| {});
    let s = settings(&[ZID]);
    let mut counted = vec![];
    for kind in [MathKind::Pca, MathKind::Kmeans, MathKind::Repness] {
        let report = r.w.admit(&s).unwrap();
        assert_eq!(report.admitted().len(), 1, "{kind:?}");
        before(r, kind);
        trips.trips.store(0, Ordering::SeqCst);
        trips.history.store(0, Ordering::SeqCst);
        trips.statements.lock().unwrap().clear();
        assert!(
            matches!(
                r.w.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ),
            "{kind:?}"
        );
        let statements = std::mem::take(&mut *trips.statements.lock().unwrap());
        counted.push((
            kind,
            trips.trips.load(Ordering::SeqCst),
            trips.history.load(Ordering::SeqCst),
            statements,
        ));
    }
    counted
}

fn server() -> String {
    let url = url_for("", "postgres");
    url.split('@')
        .nth(1)
        .unwrap()
        .trim_end_matches('/')
        .to_owned()
}

/// A finish makes the round trips it made before the history was carried: the
/// history is built in memory from the result the step bound, so no statement
/// reads it, whether that result carries a whole history or (a job admitted
/// before the release, finishing after it) none.
#[test]
fn a_finish_sends_no_statement_for_the_history_even_after_a_result_stored_before_it() {
    let run = |strip: bool| {
        let trips = Trips::before(server());
        let mut r = Replay::with(KSWITCH, |db| {
            db.through = Some(trips.at.clone());
            Steps::built()
        });
        r.run(1, 3);
        let counted = counted_update(&mut r, &trips, 4, |r, kind| {
            if strip && kind != MathKind::Repness {
                // Its job is admitted; the result it continues from is as a
                // release before the carried history stored it.
                let previous = r.db.result(kind, 3).job_id;
                assert_eq!(strip_carried(&mut r.db, &format!("job_id='{previous}'")), 1);
            }
        });
        (counted, r)
    };
    let (whole, mut w) = run(false);
    let (legacy, mut l) = run(true);
    // Pin the exact ordinary finish statement sequence (`store::finish`) and
    // per-pass counts on both the whole and legacy paths so any extra SQL added
    // unconditionally to both paths (before, inside, or after finish, or during
    // bind) fails the test.
    let votes_query = "SELECT zid, tid, pid, created, vote FROM public.votes WHERE zid = $1::integer AND created IS NOT NULL AND created <= $2::bigint ORDER BY zid, tid, pid, created, vote";
    let ordinary_finish = [
        "",
        "START TRANSACTION ISOLATION LEVEL READ COMMITTED",
        store::BOUNDS,
        "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array('polis-math:job', $1::text, $2::text)::text, 0))",
        "SELECT COALESCE((s->>'job_id') IS NOT NULL AND (s->>'state') = 'running' AND (s->>'owner_id') = $3::text AND (s->>'attempt_id') = $4::text AND (s->>'lease_epoch') = $5::text AND (s->>'run_id')::uuid = $6 AND (s->'input'->>'config_sha256') = $7::text AND (s->'input'->>'sha256') = $8::text AND (s->>'locked_until')::timestamptz > clock_timestamp(), false) FROM public.pq_job_status($1::text, $2::uuid) s",
        "SELECT a.zid,a.root_job_id,a.source_id,a.previous_job_id,c.kind,c.chain_key,i.body FROM public.math_job_admissions a JOIN public.math_job_chains c ON c.env=a.env AND c.root_job_id=a.root_job_id JOIN public.math_job_inputs i ON i.env=a.env AND i.zid=a.zid AND i.digest=$3 WHERE a.env=$1 AND a.job_id=$2",
        "INSERT INTO public.math_job_inputs(env,zid,digest,body) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        "INSERT INTO public.math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,code_digest,input_digest,output,output_sha256,facts) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
        "INSERT INTO public.polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2,0,'manifest',$3) ON CONFLICT DO NOTHING",
        "SELECT public.pq_finalize($1::text,$2::uuid,$3::uuid,$4::uuid,$5::bigint,$6::text,$7::text)",
        "UPDATE public.math_job_chains SET consecutive_failures=0,updated_at=clock_timestamp() WHERE env=$1 AND root_job_id=$2 AND consecutive_failures<>0",
        "COMMIT",
    ];
    for (label, run_passes) in [("whole", &whole), ("legacy", &legacy)] {
        for (kind, trips, history, statements) in run_passes {
            assert_eq!(*history, 0, "{label} {kind:?}");
            let (want_trips, want_stmts) = match kind {
                MathKind::Pca => (79, 41),
                MathKind::Kmeans => (85, 43),
                MathKind::Repness => (107, 53),
                MathKind::RoutingWeights | MathKind::VoteFactors => unreachable!(),
            };
            assert_eq!(
                (*trips, statements.len()),
                (want_trips, want_stmts),
                "{label} {kind:?}: pass round trips or statement count changed"
            );
            let votes_idx = statements.iter().position(|s| s == votes_query).unwrap();
            assert_eq!(
                statements.get(votes_idx + 1).map(String::as_str),
                Some("COMMIT"),
                "{label} {kind:?}: votes read transaction commit"
            );
            let after_bind: Vec<&str> = statements[votes_idx + 2..]
                .iter()
                .map(String::as_str)
                .collect();
            if *kind == MathKind::Repness {
                assert_eq!(
                    &after_bind[..ordinary_finish.len()],
                    &ordinary_finish[..],
                    "{label} {kind:?}: finish statement sequence changed"
                );
            } else {
                assert_eq!(
                    after_bind, ordinary_finish,
                    "{label} {kind:?}: statements after bind must be only the ordinary finish"
                );
            }
        }
    }
    for ((kind, trips, history, stmts), (_, legacy_trips, legacy_history, legacy_stmts)) in
        whole.iter().zip(&legacy)
    {
        assert_eq!((*history, *legacy_history), (0, 0), "{kind:?}");
        if *kind != MathKind::Repness {
            assert_eq!(trips, legacy_trips, "{kind:?}");
            assert_eq!(stmts, legacy_stmts, "{kind:?}");
        }
    }
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let c = Stored::of(&w.db.result(kind, 4).facts).present().unwrap();
        assert!(c.is_whole(), "{kind:?}");
        assert_eq!(c.updates_since_seed, 3);
        let c = Stored::of(&l.db.result(kind, 4).facts).present().unwrap();
        assert_eq!(c.incomplete, Some(Incomplete::NotCarried), "{kind:?}");
        assert_eq!(c.updates_since_seed, 1);
    }
}

#[test]
fn a_pca_finish_with_a_changed_lease_digest_is_fenced_without_writes() {
    let mut db = Db::new();
    let mut c = db.login();
    let req = store::AdmitRequest {
        zid: ZID,
        kind: MathKind::Pca,
        chain_key: &store::ChainKey::of(b"pca"),
        source_id: "1",
        order_key: 1,
        expected_previous: None,
        code_digest: math::steps::code_digest(),
        manifest: b"{}",
        inputs: &[],
        priority: 1,
        max_attempts: 3,
        refused: None,
    };
    store::admit(&mut c, ENV, &req).unwrap().admitted().unwrap();
    let mut worker = db.worker_with("math_pca", Steps::built());
    let lease = worker.claim().unwrap().unwrap();
    let genuine = store::job_context(&mut c, &lease).unwrap().unwrap();
    assert_eq!(genuine.kind(), MathKind::Pca);
    let out = Output {
        input: Some(b"step input".to_vec()),
        output: b"step output".to_vec(),
        facts: json!({}),
        code_digest: req.code_digest.into(),
    };

    // Load a matching context so only the run can disprove the copied lease.
    let body = store::input(&mut c, ENV, ZID, &lease.config_sha256)
        .unwrap()
        .unwrap();
    let mut frame: store::AdmissionFrame = serde_json::from_slice(&body).unwrap();
    frame.order_key = i64::MAX;
    let mut altered = lease.clone();
    altered.config_sha256 =
        store::put_input(&mut c, ENV, ZID, &serde_json::to_vec(&frame).unwrap()).unwrap();
    let alternate = store::job_context(&mut c, &altered).unwrap().unwrap();
    assert_eq!(alternate.order_key(), i64::MAX);

    let before = job_rows_and_versions(&mut db);
    assert_eq!(
        store::finish(&mut c, &altered, &alternate, &out).unwrap(),
        store::Finish::Fenced
    );
    assert_eq!(job_rows_and_versions(&mut db), before);
    assert!(store::result(&mut c, ENV, lease.job_id).unwrap().is_none());
    assert!(matches!(
        store::finish(&mut c, &lease, &genuine, &out).unwrap(),
        store::Finish::Succeeded { .. }
    ));
    assert_eq!(db.result(MathKind::Pca, 1).job_id, lease.job_id);
}

/// The history a result carries on is that of the result its step bound and
/// checked as the one it continues from. A k-means job reads two results, its
/// own chain's previous one and the PCA result upstream: it carries on the
/// first, as the step read it when it ran (marked here after the job was
/// admitted), never the second.
#[test]
fn the_history_carried_on_is_the_predecessor_the_step_bound() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    r.cut = true;
    let mark = |r: &mut Replay, job: Uuid, why: Incomplete| {
        let marked = serde_json::to_value(
            Carried::incomplete(why, None, PastUpdate::default()).then(PastUpdate::default()),
        )
        .unwrap();
        r.db.su
            .batch_execute("SET session_replication_role=replica")
            .unwrap();
        assert_eq!(
            r.db.su
                .execute(
                    "UPDATE math_job_results SET facts = jsonb_set(facts, '{chain_past}', $3)
                     WHERE env=$1 AND job_id=$2",
                    &[&ENV, &job, &marked],
                )
                .unwrap(),
            1
        );
        r.db.su
            .batch_execute("SET session_replication_role=origin")
            .unwrap();
    };
    let s = settings(&[ZID]);
    r.python_writes(4, |_| {});
    let run_one = |r: &mut Replay| {
        assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    };
    run_one(&mut r);
    assert!(matches!(
        r.w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let pca = r.db.result(MathKind::Pca, 4);
    let kmeans_3 = r.db.result(MathKind::Kmeans, 3).job_id;
    run_one(&mut r);
    // Admitted: the upstream PCA result and the k-means result it continues
    // from are marked, each differently.
    mark(&mut r, pca.job_id, Incomplete::OverBudget);
    mark(&mut r, kmeans_3, Incomplete::HistoryCut);
    assert!(matches!(
        r.w.pass().unwrap(),
        Pass::Ran {
            outcome: Outcome::Succeeded,
            ..
        }
    ));
    let kmeans = r.db.result(MathKind::Kmeans, 4);
    let previous: Uuid =
        r.db.su
            .query_one(
                "SELECT previous_job_id FROM math_job_admissions WHERE env=$1 AND job_id=$2",
                &[&ENV, &kmeans.job_id],
            )
            .unwrap()
            .get(0);
    assert_eq!(previous, kmeans_3);
    let c = Stored::of(&kmeans.facts).present().unwrap();
    assert_eq!(c.incomplete, Some(Incomplete::HistoryCut));
    // The marked k-means result's two, and this one.
    assert_eq!(c.updates_since_seed, 3);
    // The PCA result's own history was its predecessor's, carried on whole.
    let pca_3 = Stored::of(&r.db.result(MathKind::Pca, 3).facts)
        .present()
        .unwrap();
    assert!(pca_3.is_whole());
}

/// The state and reason of the chain whose first job is `root`.
fn chain_state(db: &mut Db, root: Uuid) -> (String, Option<String>) {
    let row = db
        .su
        .query_one(
            "SELECT state, state_reason FROM math_job_chains WHERE env=$1 AND root_job_id=$2",
            &[&ENV, &root],
        )
        .unwrap();
    (row.get(0), row.get(1))
}

/// A chain's newest result without a whole history (none at all, as every
/// result stored before the carried facts; or one whose root tick is null) is
/// seeded again at the next update by the path a tick that went down takes:
/// the PCA chain superseded with the reason, new PCA, k-means and
/// representativeness chains from roots, each result whole, the update's line
/// seeded. Then two updates advance the new chains: the same roots, one
/// update deeper each time.
#[test]
fn a_chain_whose_newest_result_carries_no_whole_history_is_seeded_again_and_then_advances() {
    let null_root_tick =
        "UPDATE math_job_results SET facts = jsonb_set(facts, '{chain_past,root_tick}', 'null')
         WHERE order_key=3 AND facts ? 'chain_past'";
    for case in ["stripped", "null root tick"] {
        let mut r = Replay::new(KSWITCH);
        r.run(1, 3);
        let old: Vec<Uuid> = [MathKind::Pca, MathKind::Kmeans, MathKind::Repness]
            .into_iter()
            .map(|k| r.db.result(k, 3).root_job_id)
            .collect();
        match case {
            "stripped" => assert_eq!(strip_carried(&mut r.db, "true"), 6),
            _ => {
                r.db.su
                    .batch_execute("SET session_replication_role=replica")
                    .unwrap();
                assert_eq!(r.db.su.execute(null_root_tick, &[]).unwrap(), 2);
                r.db.su
                    .batch_execute("SET session_replication_role=origin")
                    .unwrap();
                // It parses, and is not whole.
                let c = Stored::of(&r.db.result(MathKind::Pca, 3).facts)
                    .present()
                    .unwrap();
                assert!(c.incomplete.is_none() && !c.is_whole(), "{case}");
            }
        }
        // The results of update 3 were changed here; the new chains are held
        // to the counted history from their first update on.
        r.whole_from = 4;
        let line = r.update(4, |_| {});
        assert!(
            names(&line, "window_reasons").contains(&"seeded".to_owned()),
            "{case}: {line}"
        );
        assert_ne!(line["verdict"], "not_compared", "{case}: {line}");
        let (state, reason) = chain_state(&mut r.db, old[0]);
        assert_eq!(state, "superseded", "{case}");
        assert!(
            reason
                .as_deref()
                .is_some_and(|r| r.contains("no whole history")),
            "{case}: {reason:?}"
        );
        for root in &old[1..] {
            assert_eq!(chain_state(&mut r.db, *root).0, "superseded", "{case}");
        }
        let new: Vec<Uuid> = [MathKind::Pca, MathKind::Kmeans, MathKind::Repness]
            .into_iter()
            .map(|k| {
                let row = r.db.result(k, 4);
                assert_eq!(row.job_id, row.root_job_id, "{case} {k:?}: a root");
                row.root_job_id
            })
            .collect();
        for (o, n) in old.iter().zip(&new) {
            assert_ne!(o, n, "{case}");
        }
        for (n, tick) in [4_i64, 5, 6].into_iter().enumerate() {
            if tick > 4 {
                let line = r.update(tick as usize, |_| {});
                assert_eq!(line["updates_since_seed"], n as i64, "{case}: {line}");
            }
            for (i, kind) in [MathKind::Pca, MathKind::Kmeans].into_iter().enumerate() {
                let row = r.db.result(kind, tick);
                assert_eq!(row.root_job_id, new[i], "{case} {kind:?} {tick}");
                let c = Stored::of(&row.facts).present().unwrap();
                assert!(c.is_whole(), "{case} {kind:?} {tick}");
                assert_eq!(
                    (c.updates_since_seed, c.root_tick),
                    (n as i64, Some(4)),
                    "{case} {kind:?} {tick}"
                );
            }
        }
        assert_eq!(r.db.result(MathKind::Repness, 6).root_job_id, new[2]);
    }
}

/// Only the k-means chain's newest result without a whole history: that chain
/// alone is seeded again, under the same key (its PCA chain is unchanged); the
/// PCA chain continues.
#[test]
fn a_kmeans_chain_alone_without_a_whole_history_is_seeded_again_under_its_key() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    let (pca, kmeans) = (
        r.db.result(MathKind::Pca, 3),
        r.db.result(MathKind::Kmeans, 3),
    );
    assert_eq!(
        strip_carried(&mut r.db, &format!("job_id='{}'", kmeans.job_id)),
        1
    );
    let line = r.update(4, |_| {});
    assert!(
        names(&line, "window_reasons").contains(&"seeded".to_owned()),
        "{line}"
    );
    let pca_4 = r.db.result(MathKind::Pca, 4);
    assert_eq!(pca_4.root_job_id, pca.root_job_id);
    let c = Stored::of(&pca_4.facts).present().unwrap();
    assert!(c.is_whole());
    assert_eq!(c.updates_since_seed, 3);
    let kmeans_4 = r.db.result(MathKind::Kmeans, 4);
    assert_eq!(kmeans_4.job_id, kmeans_4.root_job_id);
    assert_ne!(kmeans_4.root_job_id, kmeans.root_job_id);
    assert_eq!(kmeans_4.chain_key, kmeans.chain_key, "the same key");
    assert_eq!(chain_state(&mut r.db, kmeans.root_job_id).0, "superseded");
    assert_eq!(chain_state(&mut r.db, pca.root_job_id).0, "active");
    let line = r.update(5, |_| {});
    assert_eq!(line["updates_since_seed"], 1, "{line}");
}

/// The PCA of updates 4 and 5 runs before the k-means of update 4 is
/// admitted, so the k-means chain has no job for update 4. It does not go on
/// from update 3 to update 5: it alone is seeded again at update 5, as
/// parted, under the same key: its result is Python's document of update 5,
/// stored intact. The PCA chain, which passed over nothing, continues.
#[test]
fn a_kmeans_chain_that_would_pass_over_an_update_is_seeded_again_under_its_key() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    let s = settings(&[ZID]);
    let (pca, kmeans) = (
        r.db.result(MathKind::Pca, 3),
        r.db.result(MathKind::Kmeans, 3),
    );
    // The PCA's admissions alone, so that no pass admits the k-means of
    // update 4 on its way.
    let mut ahead = r.db.worker_with("math_pca", Steps::built());
    let mut login = r.db.login();
    for tick in [4, 5] {
        r.python_writes(tick, |_| {});
        let pca_due = due::due(&mut login, &s)
            .unwrap()
            .due
            .into_iter()
            .find(|d| d.view.kind == MathKind::Pca)
            .unwrap();
        math::admission::act(&mut login, &s, &pca_due).unwrap();
        assert!(
            matches!(
                ahead.pass().unwrap(),
                Pass::Ran {
                    outcome: Outcome::Succeeded,
                    ..
                }
            ),
            "PCA of update {tick}"
        );
    }
    let before = r.lines.lock().unwrap().len();
    // The k-means of update 5 and its representativeness.
    drive(&mut r.w, &s, 2);
    let lines: Vec<Value> = r.lines.lock().unwrap()[before..]
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line["math_tick"], 5, "{line}");
    unequal_is_expected(line);
    assert_eq!(
        names(line, "window_reasons"),
        [
            "reseeded_parted",
            "skipped_updates",
            "alternatives_unseeded"
        ],
        "{line}"
    );
    assert_eq!(line["verdict"], "seed", "{line}");
    assert_eq!(line["updates_since_seed"], 0, "{line}");
    assert_eq!(line["skipped_updates"], 1, "{line}");
    assert_eq!(line["skipped_since_seed"], 0, "{line}");
    let pca_5 = r.db.result(MathKind::Pca, 5);
    assert_eq!(pca_5.root_job_id, pca.root_job_id);
    let kmeans_5 = r.db.result(MathKind::Kmeans, 5);
    assert_eq!(kmeans_5.job_id, kmeans_5.root_job_id);
    assert_ne!(kmeans_5.root_job_id, kmeans.root_job_id);
    assert_eq!(kmeans_5.chain_key, kmeans.chain_key, "the same key");
    assert_eq!(kmeans_5.facts["reseed"], "parted");
    assert_eq!(kmeans_5.facts["skipped_updates"], 1);
    assert_eq!(kmeans_5.facts[observe::ALTERNATIVES_UNSEEDED], true);
    assert_eq!(
        read_kmeans(&kmeans_5.output).unwrap(),
        seed_from_document(&r.documents[4]).unwrap().kmeans
    );
    let (m, _) = r.db.bound(MathKind::Kmeans, 5);
    assert!(m.completes_a_seed());
    assert_eq!(
        chain_state(&mut r.db, kmeans.root_job_id),
        (
            "superseded".to_owned(),
            Some(
                "reseed (parted) at tick 5: 1 of python's updates since tick 3 passed over"
                    .to_owned()
            )
        )
    );
    assert_eq!(chain_state(&mut r.db, pca.root_job_id).0, "active");
    assert_eq!(
        r.db.count("SELECT count(*) FROM math_job_results WHERE order_key=4"),
        1,
        "the PCA result of update 4 and nothing else"
    );
    let line = r.update(6, |_| {});
    assert_eq!(line["updates_since_seed"], 1, "{line}");
    assert_eq!(line["chain"], lines[0]["chain"], "{line}");
    after_a_completed_seed(&line);
}

/// Updates 1 and 2 followed, update 3 passed over, and the PCA alone at
/// updates 4 (seeded again after the gap) and 5 before any k-means job is
/// admitted. The k-means chain then starts at update 5, under a PCA chain
/// seeded after a gap: the gap is its own too (the build before this read
/// it as an ordinary first job, ran update 5 again from its document with
/// none of the gap counted, and judged k 2 against Python's 3 at update 10).
/// Its first job counts the updates it missed (3 and 4) and stores Python's
/// document of update 5; every line after it names `alternatives_unseeded`
/// and leaves k unjudged.
#[test]
fn a_kmeans_chain_started_late_under_a_pca_chain_seeded_after_a_gap_carries_the_gap() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.cut = true;
    r.python_writes(3, |_| {});
    pca_alone(&mut r, 4);
    pca_alone(&mut r, 5);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 2);
    let line: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(line["math_tick"], 5, "{line}");
    assert_eq!(line["verdict"], "seed", "{line}");
    assert_eq!(line["skipped_updates"], 2, "{line}");
    assert_eq!(
        names(&line, "window_reasons"),
        [
            "reseeded_parted",
            "skipped_updates",
            "alternatives_unseeded"
        ],
        "{line}"
    );
    let (m, _) = r.db.bound(MathKind::Kmeans, 5);
    assert!(m.completes_a_seed());
    assert_eq!((m.skipped_updates, m.reseed), (2, Some(Reseed::Parted)));
    let kmeans = r.db.result(MathKind::Kmeans, 5);
    assert_eq!(
        read_kmeans(&kmeans.output).unwrap(),
        seed_from_document(&r.documents[4]).unwrap().kmeans
    );
    assert_eq!(kmeans.facts[observe::ALTERNATIVES_UNSEEDED], true);
    for tick in 6..=10 {
        let line = r.update(tick, |_| {});
        after_a_completed_seed(&line);
        assert_ne!(
            names(&line, "unexplained"),
            ["k", "groups", "repness"],
            "{line}"
        );
    }
}

/// Admission frames of other sources, each well formed and under its own
/// digest, until the conversation's inputs hold `total` admission frames:
/// what a long-lived conversation's chains leave there. None is a chain's
/// first, so none is a frame the read of a root's admission looks for.
fn frames_up_to(r: &mut Replay, total: i64) {
    let prefix = format!("{{\"schema\":\"{}\"", store::ADMISSION_SCHEMA);
    let have: i64 =
        r.db.su
            .query_one(
                "SELECT count(*) FROM public.math_job_inputs WHERE env=$1 AND zid=$2 \
             AND octet_length(body) <= 4096 \
             AND substring(body FROM 1 FOR octet_length(convert_to($3::text,'UTF8'))) \
                 = convert_to($3::text,'UTF8')",
                &[&ENV, &ZID, &prefix],
            )
            .unwrap()
            .get(0);
    let k = r.db.result(MathKind::Kmeans, 2);
    let mut frame = store::AdmissionFrame {
        schema: store::ADMISSION_SCHEMA.into(),
        kind: MathKind::Kmeans.name().into(),
        chain_key: k.chain_key.as_str().into(),
        source_id: String::new(),
        order_key: 0,
        previous_job_id: Some(k.job_id.to_string()),
        manifest_sha256: "c".repeat(64),
    };
    let mut tx = r.db.su.transaction().unwrap();
    for n in 0..(total - have) {
        frame.source_id = format!("tick:{};capture:{n:064x}", 100 + n);
        frame.order_key = 100 + n;
        store::put_input(&mut tx, ENV, ZID, &serde_json::to_vec(&frame).unwrap()).unwrap();
    }
    tx.commit().unwrap();
}

/// The k-means chain started late under a PCA chain seeded after a gap (as
/// above), in a conversation whose inputs hold as many admission frames as
/// the read of the PCA root's admission reads (`store::ROOT_FRAMES_READ`),
/// and then one more. At the bound the gap is found, as above. One more and
/// it is not found within the bound, which is never read as no gap: the
/// first job computes its update (its manifest has no field for a gap not
/// found), its results carry `gap_not_found`, and every line after it names
/// it and leaves k (2 against Python's 3), the groups and their centres
/// unjudged, as after a gap (the build before this read it as no gap,
/// counted none of it and judged k 2 against 3 at update 10).
#[test]
fn a_kmeans_chain_started_late_whose_pca_roots_gap_is_past_the_reads_bound_leaves_k_unjudged() {
    for over in [0, 1] {
        let mut r = Replay::new(KSWITCH);
        r.run(1, 2);
        r.cut = true;
        r.python_writes(3, |_| {});
        pca_alone(&mut r, 4);
        pca_alone(&mut r, 5);
        frames_up_to(&mut r, store::ROOT_FRAMES_READ + over);
        let before = r.lines.lock().unwrap().len();
        drive(&mut r.w, &settings(&[ZID]), 2);
        let line: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
        assert_eq!(line["math_tick"], 5, "{line}");
        let kmeans = r.db.result(MathKind::Kmeans, 5);
        if over == 0 {
            assert_eq!(line["verdict"], "seed", "{line}");
            assert_eq!(line["skipped_updates"], 2, "{line}");
            assert_eq!(kmeans.facts[observe::ALTERNATIVES_UNSEEDED], true);
            assert!(kmeans.facts.get(observe::GAP_NOT_FOUND).is_none());
            continue;
        }
        let (m, _) = r.db.bound(MathKind::Kmeans, 5);
        assert!(!m.completes_a_seed());
        assert_eq!(
            kmeans.facts[observe::GAP_NOT_FOUND],
            true,
            "{}",
            kmeans.facts
        );
        assert!(kmeans.facts.get(observe::ALTERNATIVES_UNSEEDED).is_none());
        assert!(
            names(&line, "window_reasons").contains(&"gap_not_found".to_owned()),
            "{line}"
        );
        assert_eq!(line["judged"], 0, "{line}");
        let mut k_apart = 0;
        for tick in 6..=10 {
            let line = r.update(tick, |_| {});
            let reasons = names(&line, "window_reasons");
            assert!(reasons.contains(&"gap_not_found".to_owned()), "{line}");
            // Begun after its PCA chain's first update, so from Python's
            // document of a warm state: `alternatives_unseeded` too.
            assert!(
                reasons.contains(&"alternatives_unseeded".to_owned()),
                "{line}"
            );
            assert_ne!(line["verdict"], "agrees", "{line}");
            assert!(
                names(&line, "unexplained")
                    .iter()
                    .all(|f| !BY_THE_GROUPS[..3].contains(&f.as_str())),
                "{line}"
            );
            if line["k_rust"] != line["k_python"] {
                k_apart += 1;
                assert_eq!(line["judged"], 0, "k apart is not judged: {line}");
            }
            assert_eq!(
                r.db.result(MathKind::Kmeans, tick as i64).facts[observe::GAP_NOT_FOUND],
                true,
                "update {tick}"
            );
        }
        assert!(k_apart > 0, "k apart at some update after the seed");
    }
}

/// The k-means chain alone seeded again after an update it passed over
/// (update 1 followed, the PCA alone at 2 and 3, then the k-means at 3), and
/// Python's update 4 written with its PCA centre, a component and a base
/// cluster's centre changed. The PCA chain's own seed (update 1) is still in
/// its window and explains the component and, through it, the base
/// cluster's centre; nothing explains the centre, a mean of votes. The line
/// is `differs` and judged: on a chain seeded after a gap no reason takes a
/// whole line's judgment away (the build before this left it unjudged).
#[test]
fn a_centre_no_reason_explains_is_judged_beside_the_pca_chains_older_seed() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 1);
    r.cut = true;
    pca_alone(&mut r, 2);
    pca_alone(&mut r, 3);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 2);
    let seed: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(
        (&seed["math_tick"], &seed["verdict"]),
        (&json!(3), &json!("seed")),
        "{seed}"
    );
    let line = r.update(4, |d| {
        d["pca"]["center"][0] = json!(0.987_654);
        d["pca"]["comps"][1][0] = json!(0.987_654);
        d["base-clusters"]["x"][0] = json!(99.0);
    });
    assert_eq!(
        names(&line, "window_reasons"),
        ["seeded", "alternatives_unseeded"],
        "{line}"
    );
    assert_eq!(
        names(&line, "differing"),
        ["pca_center", "pca_comps", "base_centers"],
        "{line}"
    );
    assert_eq!(names(&line, "unexplained"), ["pca_center"], "{line}");
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(line["judged"], 1, "{line}");
}

/// The stepped biodiversity recording from update 25, the PCA alone at 26
/// and 27 and the k-means chain alone seeded again at 27 after update 26
/// passed over; Python's update 28 written with two participants exchanged
/// between base clusters. The PCA chain's seed at 25 is still in its window,
/// but the k-means chain started from Python's own state at 27, and the PCA
/// at 28 is Python's: nothing explains the base clusters. The line is
/// `differs` and judged (the build before this said `differs_in_window`).
#[test]
fn base_clusters_apart_after_a_kmeans_seed_after_a_gap_are_judged() {
    let mut r = Replay::stepped();
    r.cut = true;
    r.engine_writes(25);
    drive(&mut r.w, &settings(&[ZID]), 3);
    for u in [26, 27] {
        pca_alone_by(&mut r, u, Replay::engine_writes);
    }
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 2);
    let seed: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(
        (&seed["math_tick"], &seed["verdict"]),
        (&json!(27), &json!("seed")),
        "{seed}"
    );
    let mut d = r.documents[28].clone();
    let members = d["base-clusters"]["members"].as_array_mut().unwrap();
    let wide: Vec<usize> = (0..members.len())
        .filter(|&i| members[i].as_array().unwrap().len() > 1)
        .collect();
    let p = members[wide[0]][0].clone();
    members[wide[0]][0] = members[wide[1]][0].clone();
    members[wide[1]][0] = p;
    r.db.python_document(28, r.cuts[28], &d);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 3);
    let line: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(line["math_tick"], 28, "{line}");
    assert_eq!(line["participants_in_another_base_cluster"], 2, "{line}");
    assert!(
        names(&line, "unexplained").contains(&"base_clusters".to_owned()),
        "{line}"
    );
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(line["judged"], 1, "{line}");
}

/// Update `tick`'s PCA alone, through a worker of its own, so that no pass
/// admits a k-means or representativeness job on its way.
fn pca_alone(r: &mut Replay, tick: usize) {
    pca_alone_by(r, tick, |r, t| r.python_writes(t, |_| {}));
}

/// The same, with Python writing update `tick` by `write`.
fn pca_alone_by(r: &mut Replay, tick: usize, write: fn(&mut Replay, usize)) {
    let s = settings(&[ZID]);
    let mut login = r.db.login();
    let mut ahead = r.db.worker_with("math_pca", Steps::built());
    write(r, tick);
    let pca_due = due::due(&mut login, &s)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    math::admission::act(&mut login, &s, &pca_due).unwrap();
    assert!(
        matches!(
            ahead.pass().unwrap(),
            Pass::Ran {
                outcome: Outcome::Succeeded,
                ..
            }
        ),
        "PCA of update {tick}"
    );
}

/// Python writes update `at` - 1 while the k-means job of update `at` - 2 is
/// claimed and not finished, and the chains are seeded again at `at` (the
/// update `at` - 1 passed over): update `at` - 2's PCA runs alone, its
/// k-means is claimed by a second worker, update `at`'s PCA runs alone (a new
/// chain), its k-means is admitted and claimed, then the first k-means job
/// finishes, then the new one, then the representativeness of `at`. Python
/// writes each update by `write`.
fn a_seed_after_a_gap_with_a_kmeans_job_in_flight(
    r: &mut Replay,
    at: usize,
    write: fn(&mut Replay, usize),
) {
    let s = settings(&[ZID]);
    pca_alone_by(r, at - 2, write);
    assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    let mut second = r.db.worker_with("math_kmeans", Steps::built());
    let lease = second.claim().unwrap().unwrap();
    write(r, at - 1);
    pca_alone_by(r, at, write);
    assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    let last = r.w.claim().unwrap().unwrap();
    assert_eq!(second.run_claimed(&lease).unwrap(), Outcome::Succeeded);
    assert_eq!(r.w.run_claimed(&last).unwrap(), Outcome::Succeeded);
    drive(&mut r.w, &s, 1);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let (m, _) = r.db.bound(kind, at as i64);
        assert!(m.completes_a_seed(), "{kind:?} at {at}");
    }
}

/// The k-means result of update `tick`: its silhouettes and smoother.
fn kmeans_state_at(r: &mut Replay, tick: i64) -> polis_pca_kmeans::kmeans::KmeansOutput {
    polis_pca_kmeans::state::read_kmeans(&r.db.result(MathKind::Kmeans, tick).output).unwrap()
}

/// A k-means job of update 2 in flight when update 3 is passed over and the
/// chains are seeded again at update 4 (the public vw export): update 4's
/// PCA and k-means results are Python's document of update 4, which holds
/// neither the smoother's count nor the groupings of the k not chosen.
/// Python, and the chain that followed every update, choose k = 3 from
/// update 6. The seeded chain's best k is the warm chain's at every update,
/// yet it keeps choosing 2 to the last update, past any window (pinned as it
/// is). Each line after the seed names `alternatives_unseeded`, a difference
/// in k and the groups is not judged, and a difference in any other field
/// (the PCA, the base clusters) is judged `differs` (on the build that ran
/// this update again from older components, the PCA's components differed
/// at update 10 and that line was not judged).
#[test]
fn a_seed_after_a_gap_with_a_kmeans_job_in_flight_judges_what_the_groups_do_not_explain() {
    let mut straight = Replay::new(KSWITCH);
    for tick in 1..=10 {
        straight.update(tick, |_| {});
    }
    let mut r = Replay::new(KSWITCH);
    r.update(1, |_| {});
    r.cut = true;
    let before = r.lines.lock().unwrap().len();
    a_seed_after_a_gap_with_a_kmeans_job_in_flight(&mut r, 4, |r, t| r.python_writes(t, |_| {}));
    let line: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(line["math_tick"], 4, "{line}");
    assert_eq!(line["verdict"], "seed", "{line}");
    let seeded = kmeans_state_at(&mut r, 4);
    assert_eq!(seeded, seed_from_document(&r.documents[3]).unwrap().kmeans);
    for tick in 5..=10 {
        let line = r.update(tick, |_| {});
        let (seeded, warm) = (
            kmeans_state_at(&mut r, tick as i64),
            kmeans_state_at(&mut straight, tick as i64),
        );
        println!(
            "update {tick}: k rust {:?} python {} warm {:?}; best {:?}/{:?}; {} {} judged {}",
            seeded.chosen_k,
            line["k_python"],
            warm.chosen_k,
            seeded.state.smoother.last_k,
            warm.state.smoother.last_k,
            line["verdict"],
            line["differing"],
            line["judged"]
        );
        after_a_completed_seed(&line);
        // The best k is the warm chain's at every update, yet from update 6
        // the choice stays 2 where Python's and the warm chain's is 3: the
        // smoother's count the document could not hold decides it, and the
        // best k then moves between 2 and 3, so no count of updates ends it.
        assert_eq!(
            seeded.state.smoother.last_k, warm.state.smoother.last_k,
            "update {tick}: the best k"
        );
        if tick >= 6 {
            assert_eq!((seeded.chosen_k, warm.chosen_k), (Some(2), Some(3)));
            assert_eq!(names(&line, "differing"), ["k", "groups", "repness"]);
            assert_eq!(line["verdict"], "differs_in_window", "{line}");
        }
    }
}

/// The stepped biodiversity recording followed from update 34, with update
/// 36's k-means job in flight when update 37 is passed over, so the chains
/// are seeded again at 38 from Python's document of update 38. On the build
/// that ran update 38 again, one participant sat in another base cluster at
/// updates 43 and 44 and those lines were not judged; here each line of the
/// seeded chain is held to the rule: a difference in the base clusters, if
/// any, is `differs` and judged.
#[test]
fn a_stepped_seed_after_a_gap_with_a_kmeans_job_in_flight_judges_the_base_clusters() {
    let mut r = Replay::stepped();
    r.follow(34);
    r.follow(35);
    r.cut = true;
    let before = r.lines.lock().unwrap().len();
    a_seed_after_a_gap_with_a_kmeans_job_in_flight(&mut r, 38, |r, u| r.engine_writes(u));
    let seed: Value = serde_json::from_str(&r.lines.lock().unwrap()[before]).unwrap();
    assert_eq!(seed["math_tick"], 38, "{seed}");
    assert_eq!(seed["verdict"], "seed", "{seed}");
    for u in 39..=50 {
        let line = r.follow(u);
        println!(
            "update {u}: {} judged {} reasons {} differing {} unexplained {}",
            line["verdict"],
            line["judged"],
            line["window_reasons"],
            line["differing"],
            line["unexplained"]
        );
        if line["chain"] != seed["chain"] {
            // Seeded again (the orders part, no update passed over): an
            // ordinary seed and its window, as before.
            assert_ne!(line["verdict"], "seed", "{line}");
            continue;
        }
        after_a_completed_seed(&line);
    }
}

/// Keep-one retention passes until they have nothing more to do; the
/// results then held, as (kind, update).
fn keep_one(login: &mut Client, su: &mut Client, state: &mut RetentionState) -> Vec<(String, i64)> {
    let policy = PassPolicy::new(KeepResults::Newest(NonZeroUsize::new(1).unwrap()));
    let mut pace = Pace::none();
    for _ in 0..8 {
        let (rep, _) = run_pass_paced(login, ENV, LABEL, ZID, policy, state, &mut pace).unwrap();
        if !rep.more_work() {
            break;
        }
    }
    su.query(
        "SELECT c.kind, r.order_key FROM math_job_results r JOIN math_job_chains c
         ON c.env=r.env AND c.root_job_id=r.root_job_id
         WHERE r.env=$1 AND r.zid=$2 ORDER BY 1, 2",
        &[&ENV, &ZID],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

fn held(kinds: &[(&str, i64)]) -> Vec<(String, i64)> {
    kinds.iter().map(|(k, t)| ((*k).to_owned(), *t)).collect()
}

/// A k-means job claimed and not finished when Python writes an update the
/// chains pass over: the PCA chain is seeded again at the update after it,
/// and the k-means chain under it replaces the chain whose job is in flight.
/// The new chain's first jobs store Python's document of that update; keep-one
/// holds one result per kind, the in-flight job's once it finishes, and no
/// older one of the replaced chain.
#[test]
fn a_kmeans_job_in_flight_when_its_chain_is_replaced_leaves_one_result_per_kind() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    r.cut = true;
    let s = settings(&[ZID]);
    pca_alone(&mut r, 4);
    assert_eq!(r.w.admit(&s).unwrap().admitted().len(), 1);
    let mut second = r.db.worker_with("math_kmeans", Steps::built());
    let lease = second.claim().unwrap().unwrap();
    let middle = store::job_context(&mut r.db.login(), &lease)
        .unwrap()
        .unwrap()
        .root_job_id();
    r.python_writes(5, |_| {});
    pca_alone(&mut r, 6);
    let report = r.w.admit(&s).unwrap();
    assert_eq!(report.admitted().len(), 1, "{report:?}");
    assert_eq!(chain_state(&mut r.db, middle).0, "superseded");
    let last = r.w.claim().unwrap().unwrap();
    let m = Manifest::parse(
        store::job_context(&mut r.db.login(), &last)
            .unwrap()
            .unwrap()
            .manifest(),
    )
    .unwrap();
    assert!(m.completes_a_seed());
    assert_eq!(second.run_claimed(&lease).unwrap(), Outcome::Succeeded);
    let mut login = r.db.login();
    let mut state = RetentionState::default();
    assert_eq!(
        keep_one(&mut login, &mut r.db.su, &mut state),
        held(&[("math_kmeans", 4), ("math_pca", 6), ("math_repness", 3)]),
        "one result per kind with update 6's k-means pending"
    );
    assert_eq!(r.w.run_claimed(&last).unwrap(), Outcome::Succeeded);
    assert_eq!(
        keep_one(&mut login, &mut r.db.su, &mut state),
        held(&[("math_kmeans", 6), ("math_pca", 6), ("math_repness", 3)])
    );
    drive(&mut r.w, &s, 1);
    assert_eq!(
        keep_one(&mut login, &mut r.db.su, &mut state),
        held(&[("math_kmeans", 6), ("math_pca", 6), ("math_repness", 6)])
    );
}

/// The replay's driver, when an admission pass meets the database's own
/// failure: every k-means admission is refused with SQLSTATE 57014 (a
/// statement cancelled, made up here by a trigger), so the pass admits the
/// PCA and nothing after it. The driver fails, naming the failure, instead of
/// returning one job where three are due; without the failure the two left
/// run.
#[test]
fn a_pass_that_meets_the_databases_failure_fails_the_replays_driver() {
    let mut r = Replay::new(KSWITCH);
    let s = settings(&[ZID]);
    r.db.su
        .batch_execute(
            "CREATE FUNCTION made_up_cancel() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
               IF EXISTS (SELECT 1 FROM math_job_chains WHERE env=NEW.env
                 AND root_job_id=NEW.root_job_id AND kind='math_kmeans')
               THEN RAISE EXCEPTION 'made up' USING ERRCODE='57014'; END IF;
               RETURN NEW; END $$;
             CREATE TRIGGER made_up_cancel BEFORE INSERT ON math_job_admissions
               FOR EACH ROW EXECUTE FUNCTION made_up_cancel();",
        )
        .unwrap();
    r.python_writes(1, |_| {});
    let w = &mut r.w;
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(w, &s, 3)))
        .expect_err("one job of three ran and the driver went on");
    let said = failure
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(said.contains("57014"), "{said}");
    r.db.su
        .batch_execute("DROP TRIGGER made_up_cancel ON math_job_admissions")
        .unwrap();
    drive(&mut r.w, &s, 2);
}

/// Keep-one retention after every admission and every job, over the first 70
/// stepped biodiversity updates with every seventh passed over (each a new
/// seed whose first jobs store Python's document, binding no older result):
/// every job succeeds, and the results held for the conversation are one per
/// kind for the active chains, and the newest result of a kind's superseded
/// chain only until the chain replacing it has stored one (four at most at
/// any moment of this replay). Once each update is done, the three active
/// chains' newest results are all that is left.
#[test]
fn keep_one_retention_over_70_updates_with_new_seeds_holds_one_result_per_kind() {
    let mut r = Replay::stepped();
    let s = settings(&[ZID]);
    let mut login = r.db.login();
    let mut state = RetentionState::default();
    let policy = PassPolicy::new(KeepResults::Newest(NonZeroUsize::new(1).unwrap()));
    let mut retain = |login: &mut Client, su: &mut Client| -> i64 {
        let mut pace = Pace::none();
        for _ in 0..8 {
            let (rep, _) =
                run_pass_paced(login, ENV, LABEL, ZID, policy, &mut state, &mut pace).unwrap();
            if !rep.more_work() {
                break;
            }
        }
        su.query_one(
            "SELECT count(*) FROM math_job_results WHERE env=$1 AND zid=$2",
            &[&ENV, &ZID],
        )
        .unwrap()
        .get(0)
    };
    let (mut most, mut seeds) = (0, 0);
    for u in 0..70 {
        if u % 7 == 6 {
            r.engine_writes(u);
            continue;
        }
        r.engine_writes(u);
        loop {
            let report = r.w.admit(&s).unwrap();
            assert!(report.failed.is_empty(), "{:?}", report.failed);
            most = most.max(retain(&mut login, &mut r.db.su));
            let mut any = false;
            while let Pass::Ran { outcome, job_id } = r.w.pass().unwrap() {
                assert_eq!(outcome, Outcome::Succeeded, "update {u}: job {job_id}");
                any = true;
                most = most.max(retain(&mut login, &mut r.db.su));
            }
            if report.admitted().is_empty() && !any {
                break;
            }
        }
        let held = retain(&mut login, &mut r.db.su);
        assert_eq!(held, 3, "update {u}: one result per kind");
        if u > 0 && u % 7 == 0 {
            for kind in [MathKind::Pca, MathKind::Kmeans] {
                let (m, _) = r.db.bound(kind, u as i64);
                assert!(m.reseed.is_some(), "update {u}");
                assert!(m.completes_a_seed(), "update {u}");
                assert_eq!(m.pca_start, None, "update {u}");
            }
            seeds += 1;
        }
    }
    assert_eq!(seeds, 9);
    assert!(most <= 4, "at most {most} results held at once");
    println!("most results held at once: {most}");
}

/// The stepped biodiversity recording followed from update 36, every update
/// taken: the row orders part at 38 and the chains are seeded again there as
/// "parted" with no update passed over. That seed is not one completed after
/// a gap: it runs its update as before (its PCA starts from the superseded
/// chain's components), counts no update passed over, and its k-means chain
/// carries no `alternatives_unseeded` fact; it carries `reseeded_warm`
/// from 38 on (Python's document of a warm state), so its lines name the
/// reason `alternatives_unseeded` all the same. So does the first chain,
/// at 36 and 37: it began after Python's first update (0).
#[test]
fn a_seed_where_the_row_orders_part_with_no_update_passed_over_runs_its_update() {
    let mut r = Replay::stepped();
    for u in 36..=45 {
        r.follow(u);
    }
    let pca = r.db.bound(MathKind::Pca, 38).0;
    assert_eq!(pca.reseed, Some(Reseed::Parted), "the orders part at 38");
    assert!(pca.pca_start.is_some());
    assert_eq!(pca.skipped_updates, 0);
    assert!(!pca.completes_a_seed());
    let kmeans = r.db.bound(MathKind::Kmeans, 38).0;
    assert_eq!(kmeans.reseed, Some(Reseed::Parted));
    assert!(!kmeans.completes_a_seed());
    for u in 36..=45 {
        let facts = r.db.result(MathKind::Kmeans, u).facts;
        assert_eq!(
            facts.get(observe::ALTERNATIVES_UNSEEDED),
            None,
            "update {u}"
        );
        assert_eq!(facts[observe::RESEEDED_WARM], true, "update {u}");
    }
}

/// Two workers read the same newest result without a whole history and both
/// act on it: one supersedes the chain and admits the root, the other finds the
/// chain moved; one root, and the chain goes on from it.
#[test]
fn two_workers_seeding_the_same_chain_again_admit_one_root() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    let old = r.db.result(MathKind::Pca, 3).root_job_id;
    assert_eq!(strip_carried(&mut r.db, "true"), 6);
    r.python_writes(4, |_| {});
    let s = settings(&[ZID]);
    let (mut a, mut b) = (r.db.login(), r.db.login());
    let pca_due = |c: &mut Client| {
        due::due(c, &s)
            .unwrap()
            .due
            .into_iter()
            .find(|d| d.view.kind == MathKind::Pca)
            .unwrap()
    };
    let (da, db) = (pca_due(&mut a), pca_due(&mut b));
    for d in [&da, &db] {
        assert_eq!(d.start, Some(due::Start::Root));
        assert!(
            matches!(&d.ends[..], [due::End::Supersede { root_job_id, .. }] if *root_job_id == old)
        );
    }
    let first = math::admission::act(&mut a, &s, &da).unwrap();
    let second = math::admission::act(&mut b, &s, &db).unwrap();
    assert!(
        matches!(first.outcome, math::admission::Outcome::Admitted(_)),
        "{first:?}"
    );
    assert!(
        !matches!(second.outcome, math::admission::Outcome::Admitted(_)),
        "{second:?}"
    );
    let active: i64 = r.db.count(&format!(
        "SELECT count(*) FROM math_job_chains WHERE env='{ENV}' AND kind='math_pca' AND state='active'"
    ));
    assert_eq!(active, 1);
    let roots: i64 = r.db.count(&format!(
        "SELECT count(*) FROM math_job_admissions a JOIN math_job_chains c
         ON c.env=a.env AND c.root_job_id=a.root_job_id
         WHERE a.env='{ENV}' AND c.kind='math_pca' AND a.job_id=a.root_job_id AND a.source_id LIKE 'tick:4;%'"
    ));
    assert_eq!(roots, 1);
    assert_eq!(chain_state(&mut r.db, old).0, "superseded");
    drive(&mut r.w, &s, 3);
    let new = r.db.result(MathKind::Pca, 4).root_job_id;
    assert_ne!(new, old);
    r.update(5, |_| {});
    assert_eq!(r.db.result(MathKind::Pca, 5).root_job_id, new);
}

/// The stepped biodiversity recording from its first update to its last,
/// with the updates in `passed_over` written by Python and never read by the
/// chains: every line, and the PCA and k-means results whose carried history
/// was held to the rows at the end.
fn stepped_with(passed_over: &[usize]) -> Vec<Value> {
    let mut r = Replay::stepped();
    let mut lines = vec![];
    for u in 0..r.documents.len() {
        if passed_over.contains(&u) {
            r.engine_writes(u);
        } else {
            lines.push(r.follow(u));
        }
    }
    let (whole, incomplete, without) = r.carried_equals_counted();
    assert_eq!((incomplete, without), (0, 0));
    assert_eq!(whole, 2 * lines.len());
    lines
}

/// The updates of the lines that say `differs`; `judged`: only those counted
/// as evidence.
fn differs_at(lines: &[Value], judged: bool) -> Vec<i64> {
    lines
        .iter()
        .filter(|l| l["verdict"] == "differs" && (!judged || l["judged"] == 1))
        .map(|l| l["math_tick"].as_i64().unwrap())
        .collect()
}

/// One line of a table: the verdicts' counts and where a line differs.
fn told(passed_over: &[usize], lines: &[Value]) -> String {
    let count = |verdict: &str| lines.iter().filter(|l| l["verdict"] == verdict).count();
    let judged = lines.iter().filter(|l| l["judged"] == 1).count();
    format!(
        "passed over {passed_over:?}: {} lines, {judged} judged, {} agrees, {} agrees_in_part, \
         {} agrees_at_seed, {} seed, {} differs_in_window, differs at {:?}, of them judged {:?}",
        lines.len(),
        count("agrees"),
        count("agrees_in_part"),
        count("agrees_at_seed"),
        count("seed"),
        count("differs_in_window"),
        differs_at(lines, false),
        differs_at(lines, true),
    )
}

/// Every update followed: one chain from the seed, and no line differs.
#[test]
fn the_stepped_biodiversity_updates_followed_one_by_one_never_differ() {
    let lines = stepped_with(&[]);
    println!("{}", told(&[], &lines));
    assert_eq!(lines.len(), 105);
    assert_eq!(differs_at(&lines, false), Vec::<i64>::new());
    for line in &lines {
        assert_eq!(line["chain"], lines[0]["chain"], "one chain: {line}");
        assert_eq!(line["skipped_since_seed"], 0, "{line}");
    }
    let judged = lines.iter().filter(|l| l["judged"] == 1).count();
    assert_eq!(judged, 105 - 1 - WINDOW, "every update past the window");
}

/// The stepped recording with each single update from 1 to 104 passed over,
/// one replay each, several at a time: what the lines say of each.
fn each_single_update_passed_over() -> Vec<(usize, Vec<Value>)> {
    let next = AtomicUsize::new(1);
    let done = Mutex::new(Vec::new());
    let at_once = std::thread::available_parallelism().map_or(4, |n| n.get().min(8));
    std::thread::scope(|s| {
        for _ in 0..at_once {
            s.spawn(|| {
                loop {
                    let u = next.fetch_add(1, Ordering::SeqCst);
                    if u > 104 {
                        return;
                    }
                    let lines = stepped_with(&[u]);
                    done.lock().unwrap().push((u, lines));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(u, _)| *u);
    done
}

/// The PCA and base-cluster fields of a line.
const PCA_AND_BASES: [&str; 8] = [
    "comments",
    "column_order",
    "row_order",
    "in_conv",
    "pca_center",
    "pca_comps",
    "base_clusters",
    "base_centers",
];

/// The lines of the chain seeded at the first update after `passed_over`
/// (its seed's line first), and the lines after it of other chains.
fn of_the_chain_seeded_after(passed_over: usize, lines: &[Value]) -> (Vec<&Value>, Vec<&Value>) {
    let at = lines
        .iter()
        .position(|l| l["math_tick"].as_i64().unwrap() > passed_over as i64)
        .unwrap();
    let chain = &lines[at]["chain"];
    lines[at..].iter().partition(|l| l["chain"] == *chain)
}

/// One update of the stepped biodiversity recording passed over (26, where
/// Python's k-means took a step the chains did not, a 100th base cluster
/// split off with no new participant, and 35, 36, 37), every other one
/// followed. At the update after it the chains are seeded again from Python's
/// finished result of that update: its line says `seed`. On every later line
/// of that chain no PCA or base-cluster field differs, only
/// `alternatives_unseeded` holds, and the lines say what the module's rule
/// says (`after_a_completed_seed`). Every line is printed.
#[test]
fn single_updates_passed_over_leave_the_pca_and_base_clusters_pythons_after_the_seed() {
    let omissions = [26, 35, 36, 37];
    let done = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for u in omissions {
            let done = &done;
            s.spawn(move || {
                let lines = stepped_with(&[u]);
                done.lock().unwrap().push((u, lines));
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(u, _)| *u);
    for (u, lines) in &done {
        println!("{}", told(&[*u], lines));
        for line in lines
            .iter()
            .filter(|l| !["agrees", "agrees_in_part"].contains(&l["verdict"].as_str().unwrap()))
        {
            println!(
                "  update {}: {} judged {} reasons {} differing {} unexplained {} since seed {} k {}/{}",
                line["math_tick"],
                line["verdict"],
                line["judged"],
                line["window_reasons"],
                line["differing"],
                line["unexplained"],
                line["updates_since_seed"],
                line["k_rust"],
                line["k_python"],
            );
        }
        assert_eq!(lines.len(), 104, "update {u}");
        let (seeded, _) = of_the_chain_seeded_after(*u, lines);
        let seed = seeded[0];
        assert_eq!(seed["math_tick"], *u as i64 + 1, "{seed}");
        assert_eq!(seed["updates_since_seed"], 0, "{seed}");
        assert_eq!(seed["skipped_updates"], 1, "{seed}");
        assert_eq!(seed["verdict"], "seed", "{seed}");
        for line in &seeded[1..] {
            after_a_completed_seed(line);
            let differing = names(line, "differing");
            assert!(
                differing
                    .iter()
                    .all(|f| !PCA_AND_BASES.contains(&f.as_str())),
                "update {u} passed over: {line}"
            );
        }
    }
}

/// Each single update from 1 to 104 passed over, every other one followed.
/// Before chains were seeded again after an update passed over, 20 of the 104
/// left lines that said `differs` and were counted, 600 lines in all, and for
/// 19 of the 20 they ran to the last update. Now the update after each is a
/// seed completed from Python's finished result, and on every line of that
/// chain after it no PCA or base-cluster field differs and the lines follow
/// the rule (`after_a_completed_seed`); the table of each replay is printed.
/// 104 replays of 104 updates, so it is run by hand:
/// `cargo test --release --features jobs-integration,graph-test-models --test math_observation -- --ignored each_single_update --nocapture`.
#[test]
#[ignore = "104 replays of 104 updates"]
fn each_single_update_passed_over_leaves_the_pca_and_base_clusters_pythons_after_the_seed() {
    let mut judged = vec![];
    for (u, lines) in each_single_update_passed_over() {
        println!("{}", told(&[u], &lines));
        assert_eq!(lines.len(), 104, "update {u}");
        let (seeded, _) = of_the_chain_seeded_after(u, &lines);
        assert_eq!(seeded[0]["skipped_updates"], 1, "update {u}: {}", seeded[0]);
        for line in &seeded[1..] {
            after_a_completed_seed(line);
            assert!(
                names(line, "differing")
                    .iter()
                    .all(|f| !PCA_AND_BASES.contains(&f.as_str())),
                "update {u} passed over: {line}"
            );
        }
        if !differs_at(&lines, true).is_empty() {
            judged.push(u);
        }
    }
    println!("judged differs after: {judged:?}");
}

/// Python's in-conversation list at one update with its first two
/// participants in each other's place: the chain's carried rows and the
/// document's list then part with no update passed over.
fn swap_two_rows(doc: &mut Value) {
    doc["in-conv"].as_array_mut().unwrap().swap(0, 1);
}

/// The recorded vw updates in the shape of a live replay's chain: with `gap`,
/// update 2 passed over and update 3 a seed after a gap (its document's first
/// two rows swapped); without, updates 2 and 3 followed (3 swapped, so the
/// rows part there). At update 4 Python's own list is back and the rows part
/// again: an ordinary reseed, no update passed over, from Python's warm state.
/// The chain of update 4 is followed to 10. The lines of updates 4 to 10.
fn gap_seed_then_ordinary_reseeds(gap: bool) -> Vec<Value> {
    let mut r = Replay::new(KSWITCH);
    r.update(1, |_| {});
    if gap {
        r.python_writes(2, |_| {});
        let seed = r.update(3, swap_two_rows);
        assert_eq!(seed["verdict"], "seed", "{seed}");
        assert!(names(&seed, "window_reasons").contains(&"alternatives_unseeded".to_owned()));
    } else {
        r.update(2, |_| {});
        let parted = r.update(3, swap_two_rows);
        assert_eq!(
            names(&parted, "window_reasons"),
            ["reseeded_parted", "alternatives_unseeded"],
            "{parted}"
        );
    }
    let lines = r.run(4, 10);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let (m, _) = r.db.bound(kind, 4);
        assert_eq!(
            (m.reseed, m.skipped_updates),
            (Some(Reseed::Parted), 0),
            "{kind:?}"
        );
        assert!(!m.completes_a_seed(), "{kind:?}");
    }
    for line in &lines {
        assert_eq!(line["chain"], lines[0]["chain"], "one chain from 4: {line}");
        let tick = line["math_tick"].as_i64().unwrap();
        let facts = r.db.result(MathKind::Kmeans, tick).facts;
        assert_eq!(facts.get(observe::ALTERNATIVES_UNSEEDED), None, "{line}");
        assert_eq!(facts[observe::RESEEDED_WARM], true, "{line}");
        let pca = r.db.result(MathKind::Pca, tick).facts;
        assert_eq!(pca.get(observe::RESEEDED_WARM), None, "{line}");
    }
    lines
}

/// The live replay's vw-revote line 13 of 16 (update 14): `differs`, first
/// field k, k, groups and representativeness unexplained, no reason, on a
/// chain begun by an ordinary reseed (the rows parted, no update passed over)
/// after two seeds after a gap. Here: the seed after a gap at 3, the ordinary
/// reseed at 4, and from update 9 (past the window of 4) the chain chooses
/// k = 2 where Python chooses 3, with or without the gap before it (the
/// lines from 4 on are the same). The seed at 4 is Python's document of a
/// warm state: it holds neither the groupings of the k not chosen nor the
/// smoother's count, as after a gap, and the best k moves between 2 and 3,
/// so no count of updates ends the split. By the design k is then not
/// judged: every line of that k-means chain names `alternatives_unseeded`.
/// The build before this judged k at 9 and 10 (`differs`, judged 1, no
/// reason), as the base does: its window after an ordinary reseed ends after
/// the smoother's buffer.
#[test]
fn k_after_an_ordinary_reseed_from_pythons_warm_state_is_not_judged() {
    let (with_gap, without) = (
        gap_seed_then_ordinary_reseeds(true),
        gap_seed_then_ordinary_reseeds(false),
    );
    let key = |l: &Value| {
        [
            "math_tick",
            "verdict",
            "judged",
            "window_reasons",
            "differing",
            "unexplained",
            "k_rust",
            "k_python",
        ]
        .map(|k| l[k].clone())
    };
    assert_eq!(
        with_gap.iter().map(key).collect::<Vec<_>>(),
        without.iter().map(key).collect::<Vec<_>>()
    );
    let past: Vec<&Value> = with_gap
        .iter()
        .filter(|l| l["updates_since_seed"].as_i64().unwrap() > WINDOW as i64)
        .collect();
    assert_eq!(past.len(), 2, "updates 9 and 10");
    for line in &past {
        assert_eq!(
            (&line["k_rust"], &line["k_python"]),
            (&json!(2), &json!(3)),
            "{line}"
        );
        assert_eq!(
            names(line, "differing"),
            ["k", "groups", "repness"],
            "{line}"
        );
    }
    let judged: Vec<String> = past
        .iter()
        .filter(|l| l["judged"] == 1 || names(l, "unexplained").iter().any(|f| f == "k"))
        .map(|l| {
            format!(
                "update {}: {} judged {} unexplained {}",
                l["math_tick"], l["verdict"], l["judged"], l["unexplained"]
            )
        })
        .collect();
    assert!(
        judged.is_empty(),
        "k judged after an ordinary reseed from Python's warm state: {judged:?}"
    );
    for line in &with_gap[1..] {
        let reasons: &[&str] = if line["updates_since_seed"].as_i64().unwrap() > WINDOW as i64 {
            &["alternatives_unseeded"]
        } else {
            &["reseeded_parted", "alternatives_unseeded"]
        };
        after_a_completed_seed_naming(line, reasons);
    }
    for line in &past {
        assert_eq!(line["verdict"], "differs_in_window", "{line}");
    }
}

/// A chain from a cold start at the conversation's first update, with no
/// reseed and no update passed over: no k-means result carries
/// `reseeded_warm` or `alternatives_unseeded`, and past the window k is
/// judged (`agrees`, judged, no reason), so the rule for an ordinary reseed
/// leaves every other chain as it was.
#[test]
fn a_chain_from_a_cold_start_at_the_first_update_still_judges_k() {
    let mut r = Replay::new(KSWITCH);
    let lines = r.run(1, r.documents.len());
    assert_eq!(names(&lines[0], "window_reasons"), ["seeded"]);
    for line in &lines {
        let tick = line["math_tick"].as_i64().unwrap();
        let facts = r.db.result(MathKind::Kmeans, tick).facts;
        assert_eq!(facts.get(observe::RESEEDED_WARM), None, "{line}");
        assert_eq!(facts.get(observe::ALTERNATIVES_UNSEEDED), None, "{line}");
        assert_eq!(line["chain"], lines[0]["chain"], "{line}");
    }
    let past: Vec<&Value> = lines
        .iter()
        .filter(|l| l["updates_since_seed"].as_i64().unwrap() > WINDOW as i64)
        .collect();
    assert!(!past.is_empty());
    for line in past {
        assert_eq!(
            names(line, "window_reasons"),
            Vec::<String>::new(),
            "{line}"
        );
        assert_eq!(line["verdict"], "agrees", "{line}");
        assert_eq!(line["judged"], 1, "{line}");
        assert_eq!(line["k_rust"], line["k_python"], "{line}");
    }
}

/// The k-means of update `tick` as the step computes it from `state`: the
/// stored PCA of the same update, the votes up to its T read by the one votes
/// reader, folded in that PCA's order without Python's moderated-out
/// comments, and the counts before moderation.
fn kmeans_of_update(r: &mut Replay, tick: i64, state: &KmeansState) -> KmeansOutput {
    let (m, _) = r.db.bound(MathKind::Kmeans, tick);
    let p = read_pca(&r.db.result(MathKind::Pca, tick).output).unwrap();
    let votes = read_votes_up_to(&mut r.db.login(), ZID, m.capture.t, &ReadLimits::default())
        .unwrap()
        .votes;
    let held: BTreeSet<Tid> = r.documents[(tick - r.db.first_tick) as usize]["mod-out"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| Tid(t.as_i64().unwrap() as i32))
        .collect();
    let matrix = fold(&p.order, &votes, &held);
    let proj: Vec<(Pid, Point)> = matrix
        .rows()
        .iter()
        .copied()
        .zip(project(&matrix, &p.pca))
        .collect();
    let counts = vote_counts_before_moderation(matrix.rows(), &votes);
    kmeans_update(
        &KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        },
        state,
    )
}

/// The seed the k-means job of update `tick` was bound to (a chain's first
/// job), as the step reads it.
fn kmeans_seed(r: &mut Replay, tick: i64) -> Seed {
    let (_, record) = r.db.bound(MathKind::Kmeans, tick);
    let bytes = store::input(
        &mut r.db.su,
        ENV,
        ZID,
        record.seed_sha256.as_deref().unwrap(),
    )
    .unwrap()
    .unwrap();
    seed_from_document(&serde_json::from_slice(&bytes).unwrap()).unwrap()
}

/// A k-means chain begun cold with Python at the conversation's first update
/// computes that update from nothing, exactly as the library's first update
/// of a conversation does (`cold_kmeans`, the start the library's own tests
/// give one): no groups, no k, the smoother as at a conversation's start. Its
/// stored result is that, never the update from the seed's groups at
/// Python's k and its count of 1, which the build before this stored; so its
/// smoother has counted this update's best k once, as Python's had.
#[test]
fn a_kmeans_chain_begun_cold_at_the_first_update_computes_it_from_nothing() {
    let mut r = Replay::new(KSWITCH);
    r.update(1, |_| {});
    let (m, _) = r.db.bound(MathKind::Kmeans, 1);
    assert_eq!(
        observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY),
        observe::carried::KmeansStart::Cold
    );
    let stored = read_kmeans(&r.db.result(MathKind::Kmeans, 1).output).unwrap();
    let from_nothing = kmeans_of_update(&mut r, 1, &cold_kmeans().state);
    let seed = kmeans_seed(&mut r, 1);
    assert!(
        seed.kmeans.chosen_k.is_some(),
        "the seed holds Python's groups"
    );
    let from_the_seed = kmeans_of_update(&mut r, 1, &seed.kmeans.state);
    assert_ne!(
        from_the_seed, from_nothing,
        "the two starts give two results"
    );
    assert_eq!(stored, from_nothing, "computed from nothing");
    assert_eq!(stored.state.smoother.last_k_count, 1);
    // Every later update of the chain continues from its own result, and its
    // smoother is Python's at every update (Python's recording of the same
    // ten updates).
    let python: Value = serde_json::from_str(KSWITCH_PRODUCTION).unwrap();
    let mut previous = stored;
    for tick in 1..=r.documents.len() as i64 {
        if tick > 1 {
            r.update(tick as usize, |_| {});
        }
        let got = read_kmeans(&r.db.result(MathKind::Kmeans, tick).output).unwrap();
        if tick > 1 {
            assert_eq!(got, kmeans_of_update(&mut r, tick, &previous.state));
        }
        let sm = &python["ticks"][(tick - 1) as usize];
        assert_eq!(sm["tick"], tick);
        let sm = &sm["smoother"];
        assert_eq!(
            (
                got.state.smoother.last_k.map(|k| k as u64),
                u64::from(got.state.smoother.last_k_count),
                got.state.smoother.smoothed_k.map(|k| k as u64),
            ),
            (
                sm["last_k"].as_u64(),
                sm["last_k_count"].as_u64().unwrap(),
                sm["smoothed_k"].as_u64(),
            ),
            "update {tick}: the smoother is Python's"
        );
        previous = got;
    }
}

/// A chain's first k-means job at any start but the cold one still starts
/// from Python's document: here a first chain begun at update 3, after
/// Python's first update (`KmeansStart::AfterPythonsFirstUpdate`). Its
/// stored result is the update from the seed's groups at Python's k and its
/// count of 1, and not the update from nothing.
#[test]
fn a_kmeans_chain_begun_warm_still_starts_from_pythons_document() {
    let mut r = Replay::new(KSWITCH);
    r.python_writes(1, |_| {});
    r.python_writes(2, |_| {});
    r.update(3, |_| {});
    let (m, _) = r.db.bound(MathKind::Kmeans, 3);
    let start = observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY);
    assert_eq!(
        start,
        observe::carried::KmeansStart::AfterPythonsFirstUpdate
    );
    assert!(start.is_warm());
    let stored = read_kmeans(&r.db.result(MathKind::Kmeans, 3).output).unwrap();
    let seed = kmeans_seed(&mut r, 3);
    assert!(
        seed.kmeans.chosen_k.is_some(),
        "the seed holds Python's groups"
    );
    let from_the_seed = kmeans_of_update(&mut r, 3, &seed.kmeans.state);
    let from_nothing = kmeans_of_update(&mut r, 3, &cold_kmeans().state);
    assert_ne!(
        from_the_seed, from_nothing,
        "the two starts give two results"
    );
    assert_eq!(stored, from_the_seed, "copied from Python's document");
}

/// Python publishes twice under a staged label, its second computation
/// restoring the first one's base clusters, and the second is promoted to an
/// empty target label, where the target's own counter numbers it 0. Both
/// Rust roots then start at a row numbered 0 that was not computed from empty
/// state, with no Rust history, no reseed and nothing passed over. Here the
/// target holds the recording's update 2 as its update 0 (and 3 to 10 as 1
/// to 8), and nothing is declared of the source, as in production. The
/// k-means chain's first job starts from Python's document (the update from
/// the seed, never from nothing), every k-means result carries
/// `reseeded_warm`, and no line judges the group count. The rule before
/// this, which read update 0 as proof of a first computation, called this
/// root cold. The control: the same recording's direct first computation,
/// from a source declared to compute it from empty state, is cold.
#[test]
fn a_promoted_update_numbered_0_with_nothing_declared_starts_warm_and_leaves_k_unjudged() {
    // The recording's update u is the target's update u - 2: the document
    // index of a target update is its number + 1.
    let mut r = Replay::with(KSWITCH, |db| {
        db.from_empty = false;
        db.first_tick = -1;
        Steps::built()
    });
    assert!(
        !r.documents[1]["base-clusters"]["id"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the promoted document holds the base clusters its computation restored"
    );
    let mut lines = vec![];
    for target in 0..=(r.documents.len() as i64 - 2) {
        let u = (target + 1) as usize;
        r.db.python_document(target, r.cuts[u], &r.documents[u]);
        let before = r.lines.lock().unwrap().len();
        drive(&mut r.w, &settings(&[ZID]), 3);
        let got = r.lines.lock().unwrap();
        assert_eq!(got.len(), before + 1, "one line per update: {target}");
        let line: Value = serde_json::from_str(got.last().unwrap()).unwrap();
        assert_eq!(line["math_tick"], target, "{line}");
        lines.push(line);
    }
    let (m, _) = r.db.bound(MathKind::Kmeans, 0);
    assert_eq!(
        (m.reseed, m.skipped_updates, m.capture.math_tick),
        (None, 0, 0)
    );
    let up = m.upstream.as_ref().unwrap();
    assert_eq!(up.job_id, up.root_job_id, "at its PCA chain's first job");
    assert_eq!(
        observe::carried::KmeansStart::of(&m, FirstUpdate::Undeclared),
        observe::carried::KmeansStart::Undeclared
    );
    assert_eq!(
        observe::carried::KmeansStart::of(&m, FirstUpdate::FromEmptyAt(0)),
        observe::carried::KmeansStart::Cold,
        "the row a promotion numbers 0 is the start update 0 alone cannot tell"
    );
    // The warm computation.
    let stored = read_kmeans(&r.db.result(MathKind::Kmeans, 0).output).unwrap();
    let seed = kmeans_seed(&mut r, 0);
    assert!(
        seed.kmeans.chosen_k.is_some(),
        "the seed holds Python's groups"
    );
    let from_the_seed = kmeans_of_update(&mut r, 0, &seed.kmeans.state);
    let from_nothing = kmeans_of_update(&mut r, 0, &cold_kmeans().state);
    assert_ne!(
        from_the_seed, from_nothing,
        "the two starts give two results"
    );
    assert_eq!(stored, from_the_seed, "copied from Python's document");
    for line in &lines {
        assert_eq!(line["chain"], lines[0]["chain"], "{line}");
    }
    // The carried warm fact on every k-means result, and no judgment of the
    // group count on any line.
    let past = k_unjudged_from(&mut r, &lines, 0);
    assert!(!past.is_empty());
    for line in &lines {
        assert!(
            !(line["judged"] == 1
                && !names(line, "window_reasons").contains(&"alternatives_unseeded".to_owned())),
            "k judged on a chain begun at a promoted update 0: {line}"
        );
    }

    // The control: a direct first computation, declared.
    let mut c = Replay::new(KSWITCH);
    c.update(1, |_| {});
    let (m, _) = c.db.bound(MathKind::Kmeans, 1);
    assert_eq!(
        observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY),
        observe::carried::KmeansStart::Cold
    );
    let stored = read_kmeans(&c.db.result(MathKind::Kmeans, 1).output).unwrap();
    let from_nothing = kmeans_of_update(&mut c, 1, &cold_kmeans().state);
    assert_eq!(stored, from_nothing, "computed from nothing");
    let facts = c.db.result(MathKind::Kmeans, 1).facts;
    assert_eq!(facts.get(observe::RESEEDED_WARM), None);
}

/// Every k-means result at and after update `from` carries `reseeded_warm`,
/// and every line from `from` names `alternatives_unseeded`; past the
/// window none says `agrees` or `differs` and none leaves k unexplained. The
/// lines past the window.
fn k_unjudged_from(r: &mut Replay, lines: &[Value], from: i64) -> Vec<Value> {
    let mut past = vec![];
    for line in lines {
        let tick = line["math_tick"].as_i64().unwrap();
        if tick < from {
            continue;
        }
        let facts = r.db.result(MathKind::Kmeans, tick).facts;
        assert_eq!(facts[observe::RESEEDED_WARM], true, "{line}");
        assert_eq!(facts.get(observe::ALTERNATIVES_UNSEEDED), None, "{line}");
        let pca = r.db.result(MathKind::Pca, tick).facts;
        assert_eq!(pca.get(observe::RESEEDED_WARM), None, "{line}");
        assert!(
            names(line, "window_reasons").contains(&"alternatives_unseeded".to_owned()),
            "{line}"
        );
        assert!(
            !names(line, "unexplained").contains(&"k".to_owned()),
            "{line}"
        );
        if line["updates_since_seed"].as_i64().unwrap() > WINDOW as i64 {
            assert_eq!(
                names(line, "window_reasons"),
                ["alternatives_unseeded"],
                "{line}"
            );
            assert_ne!(line["verdict"], "agrees", "{line}");
            assert_ne!(line["verdict"], "differs", "{line}");
            past.push(line.clone());
        }
    }
    past
}

/// (a) A first chain begun after Python's first update: Python wrote updates
/// 1 and 2 before the worker followed the conversation, so the chains' first
/// jobs are at update 3, from Python's document of a running state. Nothing
/// was reseeded and nothing passed over, but k is judged on no line: past the
/// window every line agrees only in part. The build before this judged k
/// there (`agrees`, judged, no reason).
#[test]
fn a_first_chain_begun_after_pythons_first_update_leaves_k_unjudged() {
    let mut r = Replay::new(KSWITCH);
    r.python_writes(1, |_| {});
    r.python_writes(2, |_| {});
    let lines = r.run(3, r.documents.len());
    assert_eq!(
        names(&lines[0], "window_reasons")[0],
        "seeded",
        "{}",
        lines[0]
    );
    let (m, _) = r.db.bound(MathKind::Kmeans, 3);
    assert_eq!(
        (m.reseed, m.skipped_updates, m.capture.math_tick),
        (None, 0, 3)
    );
    assert_eq!(
        observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY),
        observe::carried::KmeansStart::AfterPythonsFirstUpdate
    );
    for line in &lines {
        assert_eq!(line["chain"], lines[0]["chain"], "{line}");
    }
    let past = k_unjudged_from(&mut r, &lines, 3);
    assert!(!past.is_empty());
    for line in &past {
        assert_eq!(line["verdict"], "agrees_in_part", "{line}");
        assert_eq!(line["judged"], 1, "{line}");
    }
}

/// (b) A chain seeded again because its history was not whole: the results of
/// update 3 lose their carried histories, so the due rule seeds every chain
/// again at update 4, with no class (the path a tick that went down takes).
/// The new k-means chain starts from Python's document of update 4, a running
/// state, and past the window it chooses another k than Python: k is judged
/// on no line of it. The build before this judged k there (updates 9 and 10,
/// `differs`, judged, k unexplained).
#[test]
fn a_chain_seeded_again_because_its_history_was_not_whole_leaves_k_unjudged() {
    let mut r = Replay::new(KSWITCH);
    let first = r.run(1, 3);
    assert_eq!(strip_carried(&mut r.db, "true"), 6);
    r.whole_from = 4;
    let lines = r.run(4, r.documents.len());
    let (m, _) = r.db.bound(MathKind::Kmeans, 4);
    assert_eq!((m.reseed, m.skipped_updates), (None, 0));
    let up = m.upstream.as_ref().unwrap();
    assert_eq!(up.job_id, up.root_job_id, "at its PCA chain's first job");
    assert_eq!(
        observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY),
        observe::carried::KmeansStart::AfterPythonsFirstUpdate
    );
    for line in &first {
        let tick = line["math_tick"].as_i64().unwrap();
        let facts = r.db.result(MathKind::Kmeans, tick).facts;
        assert_eq!(facts.get(observe::RESEEDED_WARM), None, "{line}");
    }
    let past = k_unjudged_from(&mut r, &lines, 4);
    assert_eq!(past.len(), 2, "updates 9 and 10");
    // The chain chooses another k than Python there: the difference is the
    // history its seed lacks, not a finding.
    assert!(
        past.iter().any(|l| l["k_rust"] != l["k_python"]),
        "{past:?}"
    );
}

/// (c) A k-means chain begun after its PCA chain's first update, with no gap
/// behind that root: the PCA of updates 1 and 2 runs alone, so the k-means
/// chain's first job is at update 2, bound to the PCA chain's second job
/// (the PCA root at 1 completed no seed, so nothing is counted). It starts
/// from Python's document of update 2, a running state, and past the window
/// it chooses another k than Python: k is judged on no line of it. The build
/// before this judged k there (`differs`, judged, k unexplained).
#[test]
fn a_kmeans_chain_begun_after_its_pca_chains_first_update_leaves_k_unjudged() {
    let mut r = Replay::new(KSWITCH);
    pca_alone(&mut r, 1);
    pca_alone(&mut r, 2);
    let before = r.lines.lock().unwrap().len();
    drive(&mut r.w, &settings(&[ZID]), 2);
    let mut lines: Vec<Value> = r.lines.lock().unwrap()[before..]
        .iter()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["math_tick"], 2, "{}", lines[0]);
    let (m, _) = r.db.bound(MathKind::Kmeans, 2);
    assert_eq!((m.reseed, m.skipped_updates), (None, 0));
    assert!(!m.completes_a_seed());
    let up = m.upstream.as_ref().unwrap();
    assert_ne!(up.job_id, up.root_job_id, "after its PCA chain's first job");
    assert_eq!(
        observe::carried::KmeansStart::of(&m, VW_FROM_EMPTY),
        observe::carried::KmeansStart::AfterItsPcaChain
    );
    lines.extend(r.run(3, r.documents.len()));
    let past = k_unjudged_from(&mut r, &lines, 2);
    assert!(!past.is_empty());
    assert!(
        past.iter().any(|l| l["k_rust"] != l["k_python"]),
        "{past:?}"
    );
}

/// On a chain begun by an ordinary reseed (update 4, the rows parted with no
/// update passed over) a difference in the PCA is judged as ever: in the
/// window `reseeded_parted` explains the components (`differs_in_window`,
/// the window as before), and past it a component no reason explains is
/// `differs`, judged, beside `alternatives_unseeded`, which explains k and
/// the groups only.
#[test]
fn a_pca_difference_on_a_chain_begun_by_an_ordinary_reseed_is_still_differs() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.update(3, swap_two_rows);
    let seed = r.update(4, |_| {});
    assert_eq!(
        names(&seed, "window_reasons"),
        ["reseeded_parted", "alternatives_unseeded"],
        "{seed}"
    );
    assert_eq!(
        r.db.bound(MathKind::Kmeans, 4).0.reseed,
        Some(Reseed::Parted)
    );
    r.update(5, |_| {});
    let inside = r.update(6, shift_a_component);
    assert_eq!(inside["updates_since_seed"], 2, "{inside}");
    assert_eq!(
        names(&inside, "window_reasons"),
        ["reseeded_parted", "alternatives_unseeded"],
        "{inside}"
    );
    assert!(
        names(&inside, "differing").contains(&"pca_comps".to_owned()),
        "{inside}"
    );
    assert_eq!(inside["verdict"], "differs_in_window", "{inside}");
    assert_eq!(inside["judged"], 0, "{inside}");
    r.run(7, 8);
    let past = r.update(9, shift_a_component);
    assert_eq!(past["updates_since_seed"], 5, "{past}");
    assert_eq!(
        names(&past, "window_reasons"),
        ["alternatives_unseeded"],
        "{past}"
    );
    assert_eq!(past["verdict"], "differs", "{past}");
    assert_eq!(past["judged"], 1, "{past}");
    let unexplained = names(&past, "unexplained");
    assert!(unexplained.contains(&"pca_comps".to_owned()), "{past}");
    assert!(
        unexplained
            .iter()
            .all(|f| !BY_THE_GROUPS[..3].contains(&f.as_str())),
        "{past}"
    );
    after_a_completed_seed(&past);
}
