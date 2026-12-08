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

use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, Vote};
use polis_queue_adapter::{
    jobs::{
        config::{self, Load},
        math::{
            self, MathKind, Outcome, Pass, Read, Step, StepFailure, Steps,
            due::{self, MathSettings},
            observe::PastUpdate,
            observe::{
                self, MAX_LINE_BYTES, WINDOW,
                carried::{Carried, Incomplete, Stored},
            },
            steps::{MathStep, RUN_SCHEMA, ResultRef, RunRecord, VotesRef},
            store::{self, ChainKey, JobContext, Output},
        },
    },
    math::votes::ReadLimits,
};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{Read as _, Write as _},
    net::{Shutdown, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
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
const RESTART: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart-documents.json");
const RESTART_2: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart2-documents.json");
const RESTART_3: &str =
    include_str!("../polis-pca-kmeans/tests/fixtures/recorded/vw-restart3-documents.json");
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
    /// Where the worker connects instead of the server itself.
    through: Option<String>,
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
        }
    }

    fn login(&self) -> Client {
        Client::connect(&url_for(&self.name, LOGIN), NoTls).unwrap()
    }

    /// Another administrator's session on this database.
    fn login_as_postgres(&self) -> Client {
        Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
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
        math::start(&cfg, steps).unwrap_or_else(|e| panic!("{e:?}"))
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
}

impl Replay {
    fn new(recording: &str) -> Self {
        Self::with(recording, |_| Steps::built())
    }

    fn with(recording: &str, steps: impl FnOnce(&mut Db) -> Steps) -> Self {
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
        let votes = export_votes();
        db.store_votes(&votes);
        let cuts = cuts(&votes, documents.len());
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
            assert_eq!(
                carried.past(r.order_key),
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
        assert_eq!(drive(&mut self.w, &settings(&[ZID])), 3, "update {tick}");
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
            self.carried_equals_counted();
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
    /// selects the same two and gives the same line, ids included, but for
    /// its times.
    fn selection_holds(&mut self, line: &Value) {
        let tick = line["math_tick"].as_i64().unwrap();
        let ctx = repness_ctx(
            &mut self.db,
            line["job_id"].as_str().unwrap().parse().unwrap(),
        );
        assert_eq!(ctx.order_key, tick);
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
        selected(&mut login);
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
        assert_eq!(without_times(&again), without_times(line), "tick {tick}");
    }

    /// Updates `from` to `to` with Python's documents as recorded.
    fn run(&mut self, from: usize, to: usize) -> Vec<Value> {
        (from..=to).map(|t| self.update(t, |_| {})).collect()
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
/// differs.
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
        if since > WINDOW {
            assert_eq!(line["verdict"], "agrees", "update {tick}: {line}");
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

/// Python's update 3 is written and passed over (a surge: update 4 is there
/// when the worker looks). The chain's path is then not Python's: the line of
/// update 4 and those of the four after it say so (the chain's smoother is a
/// step behind, so it takes the new k an update later than Python), and the
/// column order stays explained after them.
#[test]
fn an_update_passed_over_is_a_reason_for_the_window_and_for_the_column_order_after_it() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    r.python_writes(3, |_| {});
    let line = r.update(4, swap_two_columns);
    assert_eq!(line["skipped_updates"], 1);
    assert_eq!(line["skipped_since_seed"], 1);
    assert_eq!(line["updates_since_seed"], 2);
    assert_eq!(
        names(&line, "window_reasons"),
        ["seeded", "skipped_updates", "skipped_since_seed"]
    );
    assert_eq!(line["verdict"], "differs_in_window", "{line}");
    assert!(names(&line, "differing").contains(&"column_order".to_owned()));
    r.run(5, 8).iter().for_each(unequal_is_expected);
    let line = r.update(9, swap_two_columns);
    assert_eq!(names(&line, "window_reasons"), ["skipped_since_seed"]);
    assert_eq!(line["verdict"], "differs_in_window", "{line}");
    let line = r.update(10, shift_a_component);
    assert_eq!(line["verdict"], "differs", "{line}");
    assert_eq!(names(&line, "unexplained"), ["pca_comps"]);
}

/// A conversation that Python updates faster than its chains follow: every
/// second update is written and passed over. The next admission finds the row
/// order parted and seeds again, so no chain gets past its first update: each
/// line starts from Python's own document, never says `agrees` and is never
/// judged, and the conversation is many chains under one `first_chain`.
#[test]
fn a_conversation_updated_in_bursts_is_never_judged_and_is_one_conversation_in_the_lines() {
    let mut r = Replay::new(KSWITCH);
    let first = r.update(1, |_| {});
    let conversation = first["first_chain"].clone();
    assert_eq!(conversation, first["chain"]);
    // The second update read still continues the first chain.
    r.python_writes(2, |_| {});
    let line = r.update(3, |_| {});
    assert_eq!(
        (&line["updates_since_seed"], &line["skipped_updates"]),
        (&json!(1), &json!(1))
    );
    assert_eq!(
        (&line["judged"], &line["chain"]),
        (&json!(0), &conversation)
    );
    unequal_is_expected(&line);
    let mut chains = vec![line["chain"].clone()];
    for tick in [5, 7, 9] {
        r.python_writes(tick - 1, |_| {});
        let line = r.update(tick, |_| {});
        assert_eq!(line["updates_since_seed"], 0, "{line}");
        // The new chain's start vectors are two updates old, and its row order
        // had parted.
        assert_eq!(
            names(&line, "window_reasons"),
            ["reseeded_parted", "skipped_updates"],
            "{line}"
        );
        // Everything is equal, and everything it is equal to was given.
        assert_eq!(line["verdict"], "agrees_at_seed", "{line}");
        assert_eq!(line["judged"], 0, "{line}");
        assert_eq!(line["first_chain"], conversation, "{line}");
        assert!(!chains.contains(&line["chain"]), "a new chain: {line}");
        chains.push(line["chain"].clone());
    }
    assert_eq!(chains.len(), 4);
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
/// here: Python's set one participant short after one is a difference, and not
/// one of the update passed over.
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
    assert_eq!(line["updates_since_seed"], 1, "the chain went on: {line}");
    assert_eq!(
        names(&line, "window_reasons"),
        ["seeded", "skipped_updates"],
        "{line}"
    );
    assert_eq!(line["participants_in_one_in_conv_only"], 1, "{line}");
    assert_eq!(line["verdict"], "differs", "{line}");
    assert!(names(&line, "unexplained").contains(&"in_conv".to_owned()));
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
        if job.order_key == self.at {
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
        if job.order_key == self.at {
            let digest = job.source_id.split_once(";capture:").unwrap().1;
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

#[test]
fn the_comparison_writes_nothing() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 2);
    let repness = r.db.result(MathKind::Repness, 2);
    // Everything the database holds of the jobs, before and after comparing
    // the same update again on the worker's login.
    let sql =
        "SELECT (SELECT count(*) FROM math_job_inputs) + (SELECT count(*) FROM math_job_results)
       + (SELECT count(*) FROM math_job_admissions) + (SELECT count(*) FROM math_job_chains)
       + (SELECT count(*) FROM polis_queue_logs) + (SELECT count(*) FROM polis_queue_attempts)
       + (SELECT sum(version) FROM polis_queue_jobs)::bigint";
    let before = r.db.count(sql);
    let ctx = JobContext {
        env: ENV.into(),
        job_id: repness.job_id,
        zid: ZID,
        kind: MathKind::Repness,
        root_job_id: repness.root_job_id,
        chain_key: repness.chain_key.clone(),
        source_id: String::new(),
        order_key: 2,
        previous_job_id: None,
        manifest: manifest(&mut r.db, &repness),
    };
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
    assert_eq!(r.db.count(sql), before);
    assert!(!db.is_closed());
}

/// The context of a finished representativeness job, as the worker had it
/// (what the comparison reads of it: its ids, tick and admission manifest).
fn repness_ctx(db: &mut Db, job: Uuid) -> JobContext {
    let repness = store::result(&mut db.su, ENV, job).unwrap().unwrap();
    JobContext {
        env: ENV.into(),
        job_id: repness.job_id,
        zid: ZID,
        kind: MathKind::Repness,
        root_job_id: repness.root_job_id,
        chain_key: repness.chain_key.clone(),
        source_id: String::new(),
        order_key: repness.order_key,
        previous_job_id: None,
        manifest: manifest(db, &repness),
    }
}

/// The PCA and k-means results a representativeness job is bound to, found
/// without the comparison's code: the k-means its manifest names upstream,
/// and the PCA that k-means result's run record names as folded in.
fn bound_results(db: &mut Db, ctx: &JobContext) -> [store::ResultRow; 2] {
    let manifest: Value = serde_json::from_slice(&ctx.manifest).unwrap();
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
        (ctx.order_key, ctx.order_key)
    );
    [pca, kmeans]
}

/// The admission manifest of a finished job, through its run record.
fn manifest(db: &mut Db, result: &store::ResultRow) -> Vec<u8> {
    let record = store::input(
        &mut db.su,
        ENV,
        ZID,
        result.input_digest.as_deref().unwrap(),
    )
    .unwrap()
    .unwrap();
    let record: Value = serde_json::from_slice(&record).unwrap();
    store::input(
        &mut db.su,
        ENV,
        ZID,
        record["manifest_sha256"].as_str().unwrap(),
    )
    .unwrap()
    .unwrap()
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
    drive(&mut r.w, &s);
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

/// Results stored before the history was carried: the next result of each
/// chain counts the history once from the rows and carries it from then on,
/// and a result without it after carried ones is counted again. Every line is
/// the one the same updates give with the history carried throughout.
#[test]
fn a_history_stored_before_it_was_carried_is_counted_once_and_the_lines_are_the_same() {
    let expected = Replay::new(KSWITCH).run(1, 10);
    let mut r = Replay::new(KSWITCH);
    let mut lines = r.run(1, 3);
    assert_eq!(strip_carried(&mut r.db, "true"), 6);
    assert_eq!(r.carried_equals_counted(), (0, 0, 6));
    lines.push(r.update(4, |_| {}));
    assert_eq!(r.carried_equals_counted(), (2, 0, 6));
    assert_eq!(strip_carried(&mut r.db, "order_key=4"), 2);
    lines.extend(r.run(5, 10));
    assert_eq!(r.carried_equals_counted(), (12, 0, 8));
    same_lines(&lines, &expected);
}

/// The chains' first results are gone and no result carries a history (a
/// release that does not carry it stored them and ran after a removal), so
/// nothing whole is left to rebuild from: the next results are stored with the
/// history incomplete, never counted from the cut rows; their lines are inside the window with the counts since the seed
/// null, and the verdicts are the ones the whole history gives. The chains'
/// next seed (Python's restart before update 6) starts whole, and from it on
/// every line is the same as with nothing cut.
#[test]
fn a_history_cut_at_its_root_is_stored_incomplete_and_read_in_the_window_until_the_next_seed() {
    let expected = Replay::new(RESTART).run(1, 10);
    let mut r = Replay::new(RESTART);
    let mut lines = r.run(1, 3);
    r.cut = true;
    assert_eq!(strip_carried(&mut r.db, "true"), 6);
    r.db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    let gone =
        r.db.su
            .execute(
                "DELETE FROM math_job_results r USING math_job_chains c
             WHERE c.env=r.env AND c.root_job_id=r.root_job_id
               AND c.kind IN ('math_pca','math_kmeans') AND r.job_id=r.root_job_id",
                &[],
            )
            .unwrap();
    r.db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
    assert_eq!(gone, 2);
    for tick in 4..=5 {
        let line = r.update(tick, |_| {});
        unequal_is_expected(&line);
        assert_eq!(
            names(&line, "window_reasons"),
            ["history_incomplete"],
            "{line}"
        );
        assert!(line["updates_since_seed"].is_null(), "{line}");
        assert!(line["skipped_since_seed"].is_null(), "{line}");
        assert_eq!(line["judged"], 0, "{line}");
        let want = &expected[tick - 1];
        for key in ["verdict", "differing", "unexplained", "skipped_updates"] {
            assert_eq!(line[key], want[key], "{key}: {line} {want}");
        }
        lines.push(line);
    }
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        for tick in 4..=5 {
            let c = Stored::of(&r.db.result(kind, tick).facts)
                .present()
                .unwrap();
            assert_eq!(
                c.incomplete,
                Some(Incomplete::HistoryCut),
                "{kind:?} {tick}"
            );
        }
    }
    lines.extend(r.run(6, 10));
    assert_eq!(r.carried_equals_counted_from(6), (10, 0, 0));
    same_lines(&lines[..3], &expected[..3]);
    same_lines(&lines[5..], &expected[5..]);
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

fn the_line(r: &Replay, tick: i64) -> Value {
    r.lines
        .lock()
        .unwrap()
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| l["math_tick"] == tick)
        .unwrap()
}

/// A result removed from the middle of a chain, under a newest result stored
/// without a carried history (a release before them ran after the removal).
/// Counting the rows takes the gap for an update passed over; the run records
/// name the removed result, so the history is incomplete instead: the update
/// read again, and the next update stored and read, are inside the window with
/// the counts since the seed null, never counted over the gap.
#[test]
fn a_result_removed_from_the_middle_is_a_gap_and_never_an_update_passed_over() {
    let mut r = Replay::new(KSWITCH);
    r.run(1, 3);
    let mut login = r.db.login();
    let line_3 = the_line(&r, 3);
    // Before the removal: two updates since the seed, none passed over.
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let row = r.db.result(kind, 3);
        let past = observe::counted(&mut login, ENV, ZID, &row.chain_key, row.root_job_id, 3)
            .unwrap()
            .past;
        assert_eq!((past.updates_since_seed, past.skipped_since_seed), (2, 0));
    }
    assert_eq!(
        (&line_3["updates_since_seed"], &line_3["skipped_since_seed"]),
        (&json!(2), &json!(0))
    );
    r.cut = true;
    assert_eq!(strip_carried(&mut r.db, "order_key=3"), 2);
    remove_update_2(&mut r);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let row = r.db.result(kind, 3);
        // Counting the rows: one update since the seed and one passed over.
        let counted = observe::counted(&mut login, ENV, ZID, &row.chain_key, row.root_job_id, 3)
            .unwrap()
            .past;
        assert_eq!(
            (counted.updates_since_seed, counted.skipped_since_seed),
            (1, 1)
        );
        // Rebuilding: the result update 3 continued from is not there.
        assert_eq!(
            observe::reconstructed(
                &mut login,
                ENV,
                ZID,
                &row.chain_key,
                row.root_job_id,
                row.job_id,
                3
            ),
            Err(observe::NotCompared::ResultMismatch)
        );
    }
    // Update 3 read again: inside the window, not counted.
    let repness = r.db.result(MathKind::Repness, 3).job_id;
    let ctx = repness_ctx(&mut r.db, repness);
    let again: Value = serde_json::from_str(&observe::observation(Some(&mut login), &ctx)).unwrap();
    let incomplete = |line: &Value| {
        assert!(
            names(line, "window_reasons").contains(&"history_incomplete".to_owned()),
            "{line}"
        );
        assert!(line["updates_since_seed"].is_null(), "{line}");
        assert!(line["skipped_since_seed"].is_null(), "{line}");
        assert!(
            !names(line, "window_reasons").contains(&"skipped_since_seed".to_owned()),
            "{line}"
        );
        assert_eq!(line["judged"], 0, "{line}");
    };
    incomplete(&again);
    for key in ["differing", "skipped_updates", "verdict"] {
        assert_eq!(again[key], line_3[key], "{key}: {again} {line_3}");
    }
    // The next update: stored with its history cut, read inside the window.
    let line_4 = r.update(4, |_| {});
    incomplete(&line_4);
    unequal_is_expected(&line_4);
    for kind in [MathKind::Pca, MathKind::Kmeans] {
        let c = Stored::of(&r.db.result(kind, 4).facts).present().unwrap();
        assert_eq!(c.incomplete, Some(Incomplete::HistoryCut), "{kind:?}");
        assert_eq!(c.root_tick, None);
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

/// An update the chains passed over is no gap: the result after it names the
/// one before it. Every result, stored without a carried history around the
/// update passed over, is rebuilt from the rows to exactly the history it
/// carried before that was taken out, and the next update carries on from
/// them with the line of a run that carried throughout.
#[test]
fn an_update_passed_over_under_results_without_a_carried_history_is_rebuilt_whole() {
    let skipping = |r: &mut Replay, to: usize| {
        let mut lines = r.run(1, 2);
        r.python_writes(3, |_| {});
        lines.push(r.update(4, |_| {}));
        lines.extend(r.run(5, to));
        lines
    };
    let want = skipping(&mut Replay::new(KSWITCH), 7);
    let mut r = Replay::new(KSWITCH);
    let mut lines = skipping(&mut r, 6);
    assert_eq!(lines[2]["skipped_since_seed"], 1);
    let rows: Vec<store::ResultRow> =
        r.db.su
            .query(
                "SELECT r.job_id FROM math_job_results r JOIN math_job_chains c
             ON c.env=r.env AND c.root_job_id=r.root_job_id
             WHERE r.env=$1 AND c.kind IN ('math_pca','math_kmeans') ORDER BY r.order_key",
                &[&ENV],
            )
            .unwrap()
            .iter()
            .map(|row| {
                store::result(&mut r.db.su, ENV, row.get(0))
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>();
    let kept: Vec<(store::ResultRow, Carried)> = rows
        .into_iter()
        .map(|row| {
            let c = Stored::of(&row.facts).present().unwrap();
            assert_eq!(c.incomplete, None);
            (row, c)
        })
        .collect();
    assert_eq!(kept.len(), 10);
    assert_eq!(strip_carried(&mut r.db, "true"), 10);
    let mut login = r.db.login();
    for (row, carried) in &kept {
        let rebuilt = observe::reconstructed(
            &mut login,
            ENV,
            ZID,
            &row.chain_key,
            row.root_job_id,
            row.job_id,
            row.order_key,
        );
        assert_eq!(rebuilt.as_ref(), Ok(carried), "tick {}", row.order_key);
    }
    lines.push(r.update(7, |_| {}));
    same_lines(&lines, &want);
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
    drive(&mut r.w, &s);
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
        if job.order_key == self.at {
            assert_eq!(job.job_id, job.root_job_id, "a root");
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

/// Stands between the worker and the database, passing everything on. Once
/// armed, the next statement that reads a previous result's carried history
/// is not passed on: both ends of that connection are closed. It counts the
/// statements of a rebuild's walk it passes on.
struct LosesARead {
    armed: Arc<AtomicBool>,
    lost: Arc<AtomicUsize>,
    walks: Arc<AtomicUsize>,
    at: String,
}

impl LosesARead {
    const READ: &[u8] = b"SELECT root_job_id,order_key,facts FROM public.math_job_results";
    /// A statement of the walk down a chain's rows (`Reading::reconstructed`).
    const WALK: &[u8] = b"LEFT JOIN public.math_job_inputs i";

    fn before(server: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap().to_string();
        let (armed, lost) = (Arc::<AtomicBool>::default(), Arc::<AtomicUsize>::default());
        let walks = Arc::<AtomicUsize>::default();
        let of = (Arc::clone(&armed), Arc::clone(&lost), Arc::clone(&walks));
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let Ok(upstream) = TcpStream::connect(&server) else {
                    continue;
                };
                let (armed, lost, walks) = of.clone();
                let both = || (client.try_clone().unwrap(), upstream.try_clone().unwrap());
                let (mut from, mut to) = both();
                let (c, u) = both();
                std::thread::spawn(move || {
                    let mut buffer = vec![0; 1 << 16];
                    while let Ok(n @ 1..) = from.read(&mut buffer) {
                        let sent = &buffer[..n];
                        if sent.windows(Self::WALK.len()).any(|w| w == Self::WALK) {
                            walks.fetch_add(1, Ordering::SeqCst);
                        }
                        if sent.windows(Self::READ.len()).any(|w| w == Self::READ)
                            && armed.swap(false, Ordering::SeqCst)
                        {
                            lost.fetch_add(1, Ordering::SeqCst);
                            break;
                        }
                        if to.write_all(sent).is_err() {
                            break;
                        }
                    }
                    let _ = c.shutdown(Shutdown::Both);
                    let _ = u.shutdown(Shutdown::Both);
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
            armed,
            lost,
            walks,
            at,
        }
    }
}

/// The PCA step, which arms the lost read in the computation of one update:
/// the next statement reading a previous result's history is its finish's.
struct ThenTheRead {
    inner: MathStep,
    armed: Arc<AtomicBool>,
    at: i64,
}

impl Step for ThenTheRead {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        if job.order_key == self.at {
            self.armed.store(true, Ordering::SeqCst);
        }
        self.inner.run(job, read)
    }
}

/// The connection is lost in the middle of the read for update 2's PCA
/// history, after the step has computed. The finish does not use that lost
/// session: the connection is checked and replaced before the write, and the
/// job succeeds on the same attempt, its result stored with the history
/// marked as a failed read. The next update rebuilds it whole.
#[test]
fn a_connection_lost_in_the_read_for_the_history_costs_the_job_nothing() {
    let server = url_for("", "postgres");
    let server = server.split('@').nth(1).unwrap().trim_end_matches('/');
    let proxy = LosesARead::before(server.to_owned());
    let limits = ReadLimits::default;
    let mut r = Replay::with(KSWITCH, |db| {
        db.through = Some(proxy.at.clone());
        Steps::new()
            .with(Box::new(ThenTheRead {
                inner: MathStep::new(MathKind::Pca, limits()),
                armed: proxy.armed.clone(),
                at: 2,
            }))
            .with(Box::new(MathStep::new(MathKind::Kmeans, limits())))
            .with(Box::new(MathStep::new(MathKind::Repness, limits())))
    });
    r.run(1, 1);
    r.cut = true;
    // `update` holds every job of it to having succeeded, and to one line.
    let line = r.update(2, |_| {});
    assert_eq!(proxy.lost.load(Ordering::SeqCst), 1, "the read was lost");
    let pca = r.db.result(MathKind::Pca, 2);
    let attempts: i64 =
        r.db.su
            .query_one(
                "SELECT count(*) FROM polis_queue_attempts WHERE env=$1 AND job_id=$2",
                &[&ENV, &pca.job_id],
            )
            .unwrap()
            .get(0);
    assert_eq!(attempts, 1, "the same attempt");
    let c = Stored::of(&pca.facts).present().unwrap();
    assert_eq!(c.incomplete, Some(Incomplete::ReadFailed));
    assert!(
        names(&line, "window_reasons").contains(&"history_incomplete".to_owned()),
        "{line}"
    );
    unequal_is_expected(&line);
    // The next update rebuilds the history past the failed read, whole.
    let line = r.update(3, |_| {});
    assert_eq!(line["updates_since_seed"], 2, "{line}");
    assert!(!names(&line, "window_reasons").contains(&"history_incomplete".to_owned()));
    let c = Stored::of(&r.db.result(MathKind::Pca, 3).facts)
        .present()
        .unwrap();
    assert_eq!(c.incomplete, None);
    assert_eq!(r.carried_equals_counted(), (5, 1, 0));
}

// ------------------------------------------------ the bound on the finish's read

/// The ids of a chain written by [`written_chain`]: its result at `tick`.
fn written(tick: i64) -> Uuid {
    Uuid::from_u128(0x7000_0000 + u128::try_from(tick).unwrap())
}

/// A whole carried history of a written chain at `tick` (its root at 1).
fn whole_at(tick: i64) -> Carried {
    Carried {
        incomplete: None,
        updates_since_seed: tick - 1,
        root_tick: Some(1),
        recent: (0..=WINDOW as i64)
            .map(|i| tick - i)
            .filter(|u| *u >= 1)
            .map(|u| PastUpdate::of_facts(u == 1, &json!({})))
            .collect(),
        comments_at_root: None,
        in_conv_at_root: None,
        root_started_from_an_older_update: false,
    }
}

/// A PCA chain of `n` results at ticks 1 to `n`, written straight into the
/// tables as an administrator (the foreign keys not checked, in this test
/// only): each run record names the result before it, as a step writes it,
/// and no result carries a history but the one at `whole`, which carries a
/// whole one. Its first job's admission is there. Returns the chain's key.
fn written_chain(db: &mut Db, n: i64, whole: Option<i64>) -> ChainKey {
    let key = ChainKey::of(b"a written chain");
    let root = written(1);
    db.su
        .batch_execute("SET session_replication_role=replica")
        .unwrap();
    db.su
        .execute(
            "INSERT INTO math_job_admissions(env,job_id,zid,root_job_id,source_id,previous_job_id)
             VALUES($1,$2,$3,$2,$4,NULL)",
            &[
                &ENV,
                &root,
                &ZID,
                &format!("tick:1;capture:{}", "e".repeat(64)),
            ],
        )
        .unwrap();
    let mut previous: Option<ResultRef> = None;
    for t in 1..=n {
        let record = RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: MathKind::Pca.name().into(),
            manifest_sha256: "d".repeat(64),
            code_digest: "a".repeat(64),
            votes: VotesRef {
                schema: "votes".into(),
                t: 0,
                storage_agree: StorageConvention::CURRENT.agree,
                rows: 0,
                exact_duplicates: 0,
                sha256: "b".repeat(64),
            },
            previous: previous.clone(),
            seed_sha256: (t == 1).then(|| "c".repeat(64)),
            upstream: None,
            folded_in: None,
        };
        let digest = store::put_input(&mut db.su, ENV, ZID, &record.bytes()).unwrap();
        let facts = match whole {
            Some(w) if w == t => json!({"chain_past": serde_json::to_value(whole_at(t)).unwrap()}),
            _ => json!({}),
        };
        let output = format!("written {t}").into_bytes();
        let sha: String = db
            .su
            .query_one(
                "INSERT INTO math_job_results(env,job_id,zid,root_job_id,chain_key,order_key,
                   code_digest,input_digest,output,output_sha256,facts)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,encode(sha256($9),'hex'),$10)
                 RETURNING output_sha256",
                &[
                    &ENV,
                    &written(t),
                    &ZID,
                    &root,
                    &key.as_str(),
                    &t,
                    &"a".repeat(64),
                    &digest,
                    &output,
                    &facts,
                ],
            )
            .unwrap()
            .get(0);
        previous = Some(ResultRef {
            job_id: written(t).to_string(),
            output_sha256: sha,
        });
    }
    db.su
        .batch_execute("SET session_replication_role=origin")
        .unwrap();
    key
}

/// The job after the newest of a written chain of `n`, about to store its
/// result.
fn after_written(key: &ChainKey, n: i64) -> JobContext {
    JobContext {
        env: ENV.into(),
        job_id: Uuid::from_u128(0x7fff_ffff),
        zid: ZID,
        kind: MathKind::Pca,
        root_job_id: written(1),
        chain_key: key.clone(),
        source_id: format!("tick:{};capture:{}", n + 1, "e".repeat(64)),
        order_key: n + 1,
        previous_job_id: Some(written(n)),
        manifest: vec![],
    }
}

/// The finish's optional read for the job after a written chain of `n`, on
/// the worker's login: the history it stores, its new mark and whether a
/// read failed, and how long it took.
fn finish_read(
    login: &mut Client,
    key: &ChainKey,
    n: i64,
) -> (Carried, Option<Incomplete>, bool, Duration) {
    let began = Instant::now();
    let got = store::carried_facts(Some(login), &after_written(key, n), json!({}));
    let took = began.elapsed();
    let c = Stored::of(&got.facts).present().unwrap();
    (c, got.new_mark, got.read_failed, took)
}

/// The rows a finish walks are counted from its previous result (row 1)
/// down. A whole history on row 128 is reached in the one page a finish
/// reads, and the history stored is the one the comparison's unbounded
/// rebuild gives; on row 129 it is not, and the result is stored marked
/// over budget, with null lifetime counts. The same for the chain's first
/// result on row 128 and on row 129.
#[test]
fn the_finish_reads_one_page_of_128_rows_and_marks_a_longer_walk_over_budget() {
    let n = 200;
    for (whole, reached) in [(Some(n - 127), true), (Some(n - 128), false)] {
        let mut db = Db::new();
        let key = written_chain(&mut db, n, whole);
        let mut login = db.login();
        let (c, mark, read_failed, _) = finish_read(&mut login, &key, n);
        assert!(!read_failed);
        if reached {
            assert_eq!((c.incomplete, mark), (None, None));
            assert_eq!(c.updates_since_seed, n);
            let rebuilt =
                observe::reconstructed(&mut login, ENV, ZID, &key, written(1), written(n), n)
                    .unwrap();
            assert_eq!(c, rebuilt.then(PastUpdate::of_facts(false, &json!({}))));
        } else {
            assert_eq!(c.incomplete, Some(Incomplete::OverBudget));
            assert_eq!(mark, Some(Incomplete::OverBudget));
            let past = c.past(n + 1);
            assert!(past.history_incomplete);
            assert_eq!((past.comments_at_root, past.skipped_since_seed), (None, 0));
            // The comparison's own rebuild, with no allowance, would reach it.
            assert!(
                observe::reconstructed(&mut login, ENV, ZID, &key, written(1), written(n), n)
                    .is_ok()
            );
        }
    }
    for (n, reached) in [(128, true), (129, false)] {
        let mut db = Db::new();
        let key = written_chain(&mut db, n, None);
        let mut login = db.login();
        let (c, mark, _, _) = finish_read(&mut login, &key, n);
        if reached {
            assert_eq!((c.incomplete, mark), (None, None), "{n}");
            assert_eq!((c.updates_since_seed, c.root_tick), (n, Some(1)));
        } else {
            assert_eq!(c.incomplete, Some(Incomplete::OverBudget), "{n}");
        }
    }
}

/// A read that waits (here on a lock another session holds on the run
/// records) is cancelled when the finish's allowance is spent: the result is
/// stored marked over budget, not as a failed read, and the read took about
/// the allowance, not the statement's ordinary bounds.
#[test]
fn a_slow_read_at_a_finish_ends_with_its_allowance_and_is_marked_over_budget() {
    let mut db = Db::new();
    let key = written_chain(&mut db, 3, None);
    let mut login = db.login();
    let mut holder = db.login_as_postgres();
    let mut held = holder.transaction().unwrap();
    held.batch_execute("LOCK TABLE math_job_inputs IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let (c, mark, read_failed, took) = finish_read(&mut login, &key, 3);
    held.rollback().unwrap();
    assert_eq!(c.incomplete, Some(Incomplete::OverBudget));
    assert_eq!(mark, Some(Incomplete::OverBudget));
    assert!(!read_failed, "the connection is not in doubt");
    assert!(
        took >= observe::FINISH_READ_TIME / 2 && took < Duration::from_millis(900),
        "{took:?}"
    );
    // Unblocked, the same read is whole.
    let (c, mark, _, _) = finish_read(&mut login, &key, 3);
    assert_eq!((c.incomplete, mark), (None, None));
}

/// The PCA step, which at one update holds a lock on the run records for a
/// while once it has computed, so that its finish's read for the history
/// waits on it (the finish's own write then waits too, within its bounds).
struct ThenALock {
    inner: MathStep,
    url: String,
    at: i64,
    held: Duration,
}

impl Step for ThenALock {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.inner.read(db, job)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        let out = self.inner.run(job, read);
        if job.order_key == self.at {
            let (locked, is_locked) = std::sync::mpsc::channel();
            let (url, held) = (self.url.clone(), self.held);
            std::thread::spawn(move || {
                let mut su = Client::connect(&url, NoTls).unwrap();
                let mut tx = su.transaction().unwrap();
                tx.batch_execute("LOCK TABLE math_job_inputs IN ACCESS EXCLUSIVE MODE")
                    .unwrap();
                locked.send(()).unwrap();
                std::thread::sleep(held);
                tx.commit().unwrap();
            });
            is_locked.recv().unwrap();
        }
        out
    }
}

/// A PCA chain whose previous result holds no history, and whose finish's
/// read is slow: the job succeeds on its first attempt with its history
/// marked over budget. On the following finish, and the one after, the
/// chain carries the mark on: the jobs succeed on their first attempts and
/// not one statement of a walk is sent, while the k-means chain beside it,
/// rebuilt whole at the same update, carries a whole history.
#[test]
fn an_over_budget_chain_never_walks_again_and_its_jobs_succeed_first_time() {
    let server = url_for("", "postgres");
    let server = server.split('@').nth(1).unwrap().trim_end_matches('/');
    let proxy = LosesARead::before(server.to_owned());
    let limits = ReadLimits::default;
    let mut r = Replay::with(KSWITCH, |db| {
        db.through = Some(proxy.at.clone());
        Steps::new()
            .with(Box::new(ThenALock {
                inner: MathStep::new(MathKind::Pca, limits()),
                url: url_for(&db.name, "postgres"),
                at: 3,
                held: Duration::from_millis(800),
            }))
            .with(Box::new(MathStep::new(MathKind::Kmeans, limits())))
            .with(Box::new(MathStep::new(MathKind::Repness, limits())))
    });
    r.run(1, 2);
    r.cut = true;
    // Update 2's PCA and k-means results as a release before the carried
    // history stored them: update 3's finishes rebuild.
    assert_eq!(strip_carried(&mut r.db, "order_key=2"), 2);
    let attempts = |r: &mut Replay, job: Uuid| -> i64 {
        r.db.su
            .query_one(
                "SELECT count(*) FROM polis_queue_attempts WHERE env=$1 AND job_id=$2",
                &[&ENV, &job],
            )
            .unwrap()
            .get(0)
    };
    let before = proxy.walks.load(Ordering::SeqCst);
    let line = r.update(3, |_| {});
    // The k-means rebuild walked; the PCA's was cut short by its allowance.
    assert_eq!(proxy.walks.load(Ordering::SeqCst) - before, 2);
    let pca = r.db.result(MathKind::Pca, 3);
    assert_eq!(attempts(&mut r, pca.job_id), 1);
    let c = Stored::of(&pca.facts).present().unwrap();
    assert_eq!(c.incomplete, Some(Incomplete::OverBudget));
    let kmeans = Stored::of(&r.db.result(MathKind::Kmeans, 3).facts)
        .present()
        .unwrap();
    assert_eq!(kmeans.incomplete, None);
    assert!(
        names(&line, "window_reasons").contains(&"history_incomplete".to_owned()),
        "{line}"
    );
    for tick in [4, 5] {
        let before = proxy.walks.load(Ordering::SeqCst);
        let line = r.update(tick, |_| {});
        assert_eq!(
            proxy.walks.load(Ordering::SeqCst) - before,
            0,
            "update {tick}: no walk"
        );
        let pca = r.db.result(MathKind::Pca, tick as i64);
        assert_eq!(attempts(&mut r, pca.job_id), 1, "update {tick}");
        let c = Stored::of(&pca.facts).present().unwrap();
        assert_eq!(c.incomplete, Some(Incomplete::OverBudget), "update {tick}");
        assert!(
            names(&line, "window_reasons").contains(&"history_incomplete".to_owned()),
            "{line}"
        );
        assert!(line["updates_since_seed"].is_null(), "{line}");
    }
}
