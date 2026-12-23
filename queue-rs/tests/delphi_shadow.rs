//! `polis-delphi-shadow` against a throwaway PostgreSQL 17 holding the
//! release migration chain: what it admits, under which env, one at a time,
//! and that its two sessions never make the participation path wait.
//! Run with `--features jobs-integration` and `POLIS_JOBS_TEST_DATABASE_URL`
//! (a superuser DSN on a loopback port), as `tests/jobs_integration.rs`.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/teardown.rs"]
mod teardown;

use polis_queue_adapter::jobs::inputs::contract;
use polis_queue_adapter::shadow::{
    config, db, plan,
    scheduler::{self, Scheduler},
    state,
};
use postgres::{Client, NoTls};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const ENV: &str = "shadow-delphi-1";
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
/// A moderator's rejection (comments.mod), as the next-comment read filters it.
const REJECTED_COMMENT_MOD: i32 = -1;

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

struct Fixture {
    name: String,
    login: String,
    dir: PathBuf,
    /// Every conversation code this fixture created (`z<zid>`: a letter no
    /// digest or id has, so that no part of one is ever a code).
    codes: std::cell::RefCell<Vec<String>>,
    /// Every line a scheduler process this fixture started wrote, on
    /// standard output and standard error (`scheduler_output`).
    lines: std::cell::RefCell<Vec<String>>,
}

/// No line the scheduler writes names a conversation by its code: a code is
/// the conversation's address. Checked at the end of every test, over every
/// line the test's own thread's scheduler wrote (`scheduler::kept_lines`) and
/// every line of every scheduler process the test started. A code counts
/// only as a whole word (letters and digits on neither side), so a digest or
/// an id that happens to contain the same characters does not.
fn assert_no_code(codes: &[String], lines: &[String]) {
    for line in lines {
        for code in codes {
            let whole = line.match_indices(code.as_str()).any(|(i, _)| {
                let before = line[..i].chars().next_back();
                let after = line[i + code.len()..].chars().next();
                !before.is_some_and(|c| c.is_ascii_alphanumeric())
                    && !after.is_some_and(|c| c.is_ascii_alphanumeric())
            });
            assert!(!whole, "a scheduler line names conversation {code}: {line}");
        }
    }
}

impl Fixture {
    /// A fresh database with the release chain and a queue login.
    fn new() -> Self {
        scheduler::keep_lines();
        let id = Uuid::new_v4().simple().to_string();
        let name = format!("shadow_{}", &id[..16]);
        let login = format!("shadow_exec_{}", &id[..12]);
        let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        let dsn = url_for(&name, "postgres");
        let release = polis_migrate::load(&root().join("../server/postgres/migrations")).unwrap();
        let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        let mut c = Client::connect(&dsn, NoTls).unwrap();
        c.batch_execute(&format!(
            "CREATE ROLE {login} LOGIN; GRANT polis_queue_executor TO {login}"
        ))
        .unwrap();
        let dir = std::env::temp_dir().join(format!("delphi-shadow-test-{id}"));
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            name,
            login,
            dir,
            codes: Default::default(),
            lines: Default::default(),
        }
    }

    fn superuser(&self) -> Client {
        Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
    }

    fn config(&self, extra: &[(&str, &str)]) -> config::Config {
        let m = self.environment(extra);
        match config::load(|k| m.get(k).cloned()).unwrap() {
            config::Load::Ready(c) => *c,
            config::Load::Disabled => panic!("disabled"),
        }
    }

    /// The scheduler's environment, as `config` loads it (and as the
    /// scheduler's own process is started with).
    fn environment(&self, extra: &[(&str, &str)]) -> HashMap<String, String> {
        let mut m: HashMap<String, String> = [
            ("DELPHI_SHADOW_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", url_for(&self.name, &self.login)),
            (
                "DELPHI_SHADOW_READ_DATABASE_URL",
                url_for(&self.name, "postgres"),
            ),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("DELPHI_SHADOW_CODE_VERSION", CODE.to_owned()),
            (
                "DELPHI_SHADOW_STATE_PATH",
                self.dir.join("state.json").display().to_string(),
            ),
            (
                "DELPHI_SHADOW_PAUSE_FILE",
                self.dir.join("pause").display().to_string(),
            ),
            ("DELPHI_SHADOW_DISK_PATH", self.dir.display().to_string()),
            ("DELPHI_SHADOW_DISK_FREE_MIN_MB", "0".to_owned()),
            ("DELPHI_SHADOW_DISK_USED_MAX_PCT", "100".to_owned()),
            ("DELPHI_SHADOW_DUTY_CYCLE", "1".to_owned()),
            ("DELPHI_SHADOW_PROBE_MAX_MS", "5000".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        for (k, v) in extra {
            m.insert((*k).to_owned(), (*v).to_owned());
        }
        m
    }

    /// A conversation with `n` comments, its code (`c<zid>`), its math row
    /// and one vote (a pass, 0: the same value in every sign convention, as
    /// jobs_integration.rs seeds its vote) so the math engine reads as caught
    /// up.
    fn conversation(&self, zid: i32, n: usize) {
        let mut c = self.superuser();
        let owner = zid * 1000;
        c.execute(
            "INSERT INTO users(uid,hname) VALUES($1,'generated owner')",
            &[&owner],
        )
        .unwrap();
        c.execute(
            "INSERT INTO conversations(zid,owner,topic,is_active) VALUES($1,$2,'generated',true)",
            &[&zid, &owner],
        )
        .unwrap();
        c.execute(
            "INSERT INTO zinvites(zid,zinvite) VALUES($1,$2)",
            &[&zid, &format!("z{zid}")],
        )
        .unwrap();
        self.codes.borrow_mut().push(format!("z{zid}"));
        let pid: i32 = c
            .query_one(
                "INSERT INTO participants(zid,uid) VALUES($1,$2) RETURNING pid",
                &[&zid, &owner],
            )
            .unwrap()
            .get(0);
        for i in 0..n {
            c.execute(
                "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES($1,$2,$3,$4,0,true)",
                &[
                    &zid,
                    &pid,
                    &owner,
                    &format!("generated comment {i} of conversation {zid}"),
                ],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,0,0,now_as_millis()-1000)",
            &[&zid, &pid],
        )
        .unwrap();
        c.execute(
            "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,modified) \
             VALUES($1,'python','{}'::jsonb,0,now_as_millis())",
            &[&zid],
        )
        .unwrap();
    }

    /// A conversation with no comment created or moderated for a long time
    /// (outside every live window) and `participants` participants.
    fn quiet(&self, zid: i32, n: usize, participants: i32) {
        self.conversation(zid, n);
        let mut c = self.superuser();
        c.execute(
            "UPDATE comments SET modified = 1000 WHERE zid = $1",
            &[&zid],
        )
        .unwrap();
        c.execute(
            "UPDATE conversations SET participant_count = $2 WHERE zid = $1",
            &[&zid, &participants],
        )
        .unwrap();
    }

    /// The owner's "anyone can export a data dump" setting on: the
    /// conversation is open data, of the featured set.
    fn open_data(&self, zid: i32) {
        self.superuser()
            .execute(
                "UPDATE conversations SET is_data_open = true WHERE zid = $1",
                &[&zid],
            )
            .unwrap();
    }

    /// The named set each job's run record says it was selected from, by
    /// conversation id, in admission order.
    fn sets(&self) -> Vec<(i32, Value)> {
        self.jobs()
            .into_iter()
            .filter(|(env, ..)| env == ENV)
            .map(|(_, zid, _, config)| (zid, config["shadow"]["set"].clone()))
            .collect()
    }

    fn jobs(&self) -> Vec<(String, i32, String, Value)> {
        self.superuser()
            .query(
                "SELECT env,zid,job_id::text,config_effective FROM delphi_jobs ORDER BY created_at",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }

    fn cancel(&self, job: &str) {
        let mut c = self.superuser();
        let status: Value = c
            .query_one("SELECT pq_job_status($1,$2::text::uuid)", &[&ENV, &job])
            .unwrap()
            .get(0);
        let version: i64 = status["mgmt_version"].as_str().unwrap().parse().unwrap();
        c.query_one(
            "SELECT pq_cancel($1,$2::text::uuid,$3)",
            &[&ENV, &job, &version],
        )
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let directory = std::fs::remove_dir_all(&self.dir);
        // A single batch would put DROP DATABASE inside a transaction.
        teardown::database(
            Client::connect(&admin_url(), NoTls),
            &self.name,
            Some(&self.login),
        );
        if let Err(error) = directory {
            teardown::failed(&format!("remove fixture directory: {error}"));
        }
        if !std::thread::panicking() {
            let mut lines = scheduler::kept_lines();
            lines.extend(self.lines.borrow().iter().cloned());
            assert_no_code(&self.codes.borrow(), &lines);
        }
    }
}

#[test]
fn changed_sets_are_admitted_one_at_a_time_under_the_shadow_env_only() {
    let f = Fixture::new();
    f.conversation(101, 3); // below the 20-comment floor
    f.conversation(102, 25);
    f.conversation(103, 40);
    let cfg = f.config(&[("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0")]);
    let mut s = Scheduler::new(&cfg).unwrap();

    // The smallest conversation inside the bounds goes first.
    s.cycle().unwrap();
    let jobs = f.jobs();
    assert_eq!(jobs.len(), 1);
    let (env, zid, job, config) = &jobs[0];
    assert_eq!((env.as_str(), *zid), (ENV, 102));
    let digest = db::read_only(&mut f.superuser(), 30_000, |tx| db::comment_set(tx, 102)).unwrap();
    assert_eq!(
        config["shadow"]["comment_set_sha256"],
        digest.digest.as_str()
    );
    assert_eq!(config["shadow"]["comments"], 25);
    assert_eq!(config["shadow"]["twin_of"], Value::Null);
    assert_eq!(config["shadow"]["set"], "current", "live: the current set");
    assert_eq!(config["result_backend"], "postgres");
    assert_eq!(s.state.in_flight.as_ref().unwrap().job_id, *job);

    // While it is not terminal, nothing else is admitted.
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert_eq!(f.jobs().len(), 1);

    // Terminal: the next set goes.
    f.cancel(job);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    s.cycle().unwrap();
    let jobs = f.jobs();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1].1, 103);
    f.cancel(&jobs[1].2);
    s.cycle().unwrap();

    // Nothing changed: nothing more is admitted.
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert_eq!(f.jobs().len(), 2);

    // A new comment changes 102's set: it is admitted again, keyed by the new set.
    f.superuser()
        .execute(
            "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(102,0,102000,'one more generated comment',0,true)",
            &[],
        )
        .unwrap();
    s.cycle().unwrap();
    let jobs = f.jobs();
    assert_eq!(jobs.len(), 3);
    assert_eq!(jobs[2].1, 102);
    assert_ne!(
        jobs[2].3["shadow"]["comment_set_sha256"],
        jobs[0].3["shadow"]["comment_set_sha256"]
    );
    assert_eq!(jobs[2].3["shadow"]["comments"], 26);

    // A moderation that leaves the text alone still changes the set.
    f.cancel(&jobs[2].2);
    s.cycle().unwrap();
    f.superuser()
        .execute(
            "UPDATE comments SET mod=-1, modified=now_as_millis() WHERE zid=103 AND tid=0",
            &[],
        )
        .unwrap();
    s.cycle().unwrap();
    assert_eq!(f.jobs().len(), 4);

    // Only the shadow env holds anything, in every queue and result table.
    let mut c = f.superuser();
    for table in [
        "delphi_jobs",
        "polis_queue_jobs",
        "polis_queue_runs",
        "delphi_graphs",
        "delphi_result_batches",
        "delphi_graph_served",
        "delphi_comment_embeddings",
    ] {
        let envs: Vec<String> = c
            .query(&format!("SELECT DISTINCT env FROM {table}"), &[])
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert!(envs.iter().all(|e| e == ENV), "{table}: {envs:?}");
    }
    // The state file survives a restart and admits nothing twice.
    s.state.save(&cfg.state_path).unwrap();
    let mut again = Scheduler::new(&cfg).unwrap();
    again.cycle().unwrap();
    assert_eq!(f.jobs().len(), 4);
}

/// What participants are shown, by a query written here from the comment list
/// participants are served (server/src/comment.ts, participantVisibleClause),
/// not by the code under test: the expected tids and the selection's digest of
/// them (`polis-jobs.selection/1`: the header, the name, `tid\tsha256(txt)`).
fn shown(c: &mut Client, zid: i32) -> (Vec<i64>, String) {
    let rows = c
        .query(
            "SELECT c.tid::bigint, c.txt FROM comments c JOIN conversations v USING (zid) \
             WHERE c.zid = $1 AND c.active AND c.velocity > 0 \
             AND CASE WHEN coalesce(v.strict_moderation, false) THEN c.mod = 1 ELSE c.mod <> -1 END \
             ORDER BY c.tid",
            &[&zid],
        )
        .unwrap();
    let mut text = String::from("polis-jobs.selection/1\nparticipant_visible/1\n");
    let mut tids = Vec::new();
    for r in &rows {
        let (tid, txt): (i64, String) = (r.get(0), r.get(1));
        text.push_str(&format!(
            "{tid}\t{}\n",
            contract::sha256_hex(txt.as_bytes())
        ));
        tids.push(tid);
    }
    (tids, contract::sha256_hex(text.as_bytes()))
}

/// The selection is part of each run's identity. A run embeds every comment
/// and lays out, clusters and names what participants are shown; its
/// admission names the selection with both census digests and their counts;
/// a moderation that changes what participants are shown is a new run, and
/// one that does not (an unmoderated comment accepted outside strict
/// moderation, a rejected comment added) is not. A state entry an earlier
/// build wrote (its runs laid out every comment) is run once more, then not
/// again.
#[test]
fn the_selection_keys_each_run_and_follows_moderation() {
    let f = Fixture::new();
    f.conversation(301, 30);
    f.conversation(302, 30);
    let mut c = f.superuser();
    // 301, open: rejected, inactive, muted, accepted; the rest unmoderated.
    // 302, strict: 22 accepted; rejected, inactive, muted among the rest.
    c.batch_execute(&format!(
        "UPDATE comments SET mod = {REJECTED_COMMENT_MOD} WHERE zid = 301 AND tid = 0;
         UPDATE comments SET active = false WHERE zid = 301 AND tid = 1;
         UPDATE comments SET velocity = 0 WHERE zid = 301 AND tid = 2;
         UPDATE comments SET mod = 1 WHERE zid = 301 AND tid = 3;
         UPDATE conversations SET strict_moderation = true WHERE zid = 302;
         UPDATE comments SET mod = 1 WHERE zid = 302 AND tid < 25;
         UPDATE comments SET mod = {REJECTED_COMMENT_MOD} WHERE zid = 302 AND tid = 22;
         UPDATE comments SET active = false WHERE zid = 302 AND tid = 23;
         UPDATE comments SET velocity = 0 WHERE zid = 302 AND tid = 24;"
    ))
    .unwrap();
    let cfg = f.config(&[("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(301));
    assert_eq!(next_admitted(&f, &mut s), Some(302));
    for (job, zid, selected) in [(0, 301, 27), (1, 302, 22)] {
        let config = &f.jobs()[job].3;
        let census = db::read_only(&mut c, 30_000, |tx| db::comment_set(tx, zid)).unwrap();
        let (tids, digest) = shown(&mut c, zid);
        assert_eq!(tids.len(), selected, "{zid}: {tids:?}");
        assert_eq!(config["selection"], "participant_visible/1");
        assert_eq!(config["exclude_comment_selections"], false);
        assert!(config.get("include_moderation").is_none());
        let shadow = &config["shadow"];
        assert_eq!(shadow["schema"], "delphi-shadow/2");
        // The embedded set: every comment, the run's census digest.
        assert_eq!(shadow["comment_set_sha256"], census.digest.as_str());
        assert_eq!(shadow["comments"], 30);
        // The selection: what participants are shown.
        assert_eq!(shadow["selection"], "participant_visible/1");
        assert_eq!(shadow["selection_sha256"], digest.as_str());
        assert_eq!(shadow["selected"], selected as i64);
    }
    assert_eq!(next_admitted(&f, &mut s), None, "nothing changed");

    // The same comments shown: no run. 301 accepts an unmoderated comment
    // (shown before, shown now), and a rejected comment arrives.
    let before = s.state.totals.unchanged;
    c.batch_execute(&format!(
        "UPDATE comments SET mod = 1, modified = now_as_millis() WHERE zid = 301 AND tid = 4;
         INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(301,0,301000,'a generated rejected comment',{REJECTED_COMMENT_MOD},true);"
    ))
    .unwrap();
    assert_eq!(next_admitted(&f, &mut s), None);
    assert!(
        s.state.totals.unchanged > before,
        "read, and found unchanged"
    );
    assert_eq!(f.jobs().len(), 2);

    // What participants are shown changes: a new run, keyed by the new
    // selection, which is what participants are shown at its admission.
    let admitted = |s: &mut Scheduler<'_>, c: &mut Client, zid: i32, why: &str| {
        assert_eq!(next_admitted(&f, s), Some(zid), "{why}");
        let (tids, digest) = shown(c, zid);
        let jobs = f.jobs();
        let (_, job_zid, _, config) = jobs.last().unwrap();
        assert_eq!(*job_zid, zid);
        assert_eq!(
            config["shadow"]["selection_sha256"],
            digest.as_str(),
            "{why}"
        );
        assert_eq!(config["shadow"]["selected"], tids.len() as i64, "{why}");
        config["shadow"]["selection_sha256"].clone()
    };
    c.batch_execute(
        "UPDATE comments SET mod = 1, modified = now_as_millis() WHERE zid = 302 AND tid = 25",
    )
    .unwrap();
    let strict_more = admitted(&mut s, &mut c, 302, "strict: one more accepted");
    assert_ne!(strict_more, f.jobs()[1].3["shadow"]["selection_sha256"]);
    c.batch_execute(&format!(
        "UPDATE comments SET mod = {REJECTED_COMMENT_MOD}, modified = now_as_millis() WHERE zid = 301 AND tid = 3"
    ))
    .unwrap();
    admitted(&mut s, &mut c, 301, "an accepted comment rejected");
    // Strict moderation turned off, seen at the next comment change.
    c.batch_execute(
        "UPDATE conversations SET strict_moderation = false WHERE zid = 302;
         UPDATE comments SET modified = now_as_millis() WHERE zid = 302 AND tid = 0",
    )
    .unwrap();
    admitted(&mut s, &mut c, 302, "strict off: the unmoderated shown");
    assert_eq!(f.jobs().len(), 5);
    assert_eq!(f.jobs()[4].3["shadow"]["selected"], 27);
    assert_eq!(next_admitted(&f, &mut s), None);

    // A conversation an earlier build ran: its admission named no selection
    // (every comment laid out, keyed by every comment's digest) and its state
    // entry names none. Every comment of it is shown, and still it is run once
    // more, because its stored run cannot be told from a run of every comment
    // by anything but its record; then not again.
    f.conversation(303, 30);
    let census = db::read_only(&mut c, 30_000, |tx| db::comment_set(tx, 303)).unwrap();
    assert_eq!(census.selected, census.comments, "nothing hidden");
    let earlier = serde_json::json!({"include_moderation": false, "exclude_comment_selections": true,
        "embeddings_table": true, "shadow": {"schema": "delphi-shadow/1",
        "comment_set_sha256": census.digest, "comments": 30, "size_class": "b 20-99",
        "set": "current", "twin_of": null, "scheduler": "polis-delphi-shadow (an earlier build)"}});
    let job = Uuid::new_v4().to_string();
    let reply: Value = Client::connect(&cfg.queue_dsn, NoTls)
        .unwrap()
        .query_one(
            "SELECT pd_writer_admit($1,303,$2,$3,$4,repeat('a',64),$5::text::uuid,gen_random_uuid(),\
             'delphi_full_pipeline',NULL,$6::text::jsonb,$7)",
            &[&ENV, &config::SCOPE, &config::ACTOR,
              &format!("shadow:first:303:{}", &census.digest[..48]), &job, &earlier.to_string(), &CODE],
        )
        .unwrap()
        .get(0);
    assert_eq!(reply["outcome"], "enqueued");
    f.cancel(&job);
    let last_modified: i64 = c
        .query_one("SELECT max(modified) FROM comments WHERE zid = 303", &[])
        .unwrap()
        .get(0);
    s.state.conversations.insert(
        303,
        state::Seen {
            last_modified,
            digest: census.digest.clone(),
            comments: 30,
            admitted_digest: Some(census.digest.clone()),
            admitted_at_ms: Some(scheduler::now_ms() - 2 * 86_400_000),
            job_id: Some(job.clone()),
            outcome: Some("cancelled".into()),
            ..state::Seen::default()
        },
    );
    s.state.save(&cfg.state_path).unwrap();
    let mut again = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut again), Some(303));
    let jobs = f.jobs();
    assert_eq!(jobs.len(), 7);
    // Told apart by their records: the earlier run names no selection.
    let old = jobs.iter().find(|j| j.2 == job).unwrap();
    assert!(old.3.get("selection").is_none());
    assert_eq!(old.3["shadow"]["schema"], "delphi-shadow/1");
    let new = &jobs[6].3;
    assert_eq!(
        (jobs[6].1, &new["selection"]),
        (303, &Value::from("participant_visible/1"))
    );
    assert_eq!(
        new["shadow"]["comment_set_sha256"],
        old.3["shadow"]["comment_set_sha256"]
    );
    assert_eq!(new["shadow"]["selected"], 30);
    for _ in 0..3 {
        assert_eq!(next_admitted(&f, &mut again), None);
    }
    assert_eq!(f.jobs().len(), 7, "nothing else runs again");
}

/// A conversation with enough comments in all but too few shown is below the
/// floor, and is not read again until a comment changes.
#[test]
fn the_floor_counts_what_participants_are_shown() {
    let f = Fixture::new();
    f.conversation(311, 25);
    let mut c = f.superuser();
    c.batch_execute(&format!(
        "UPDATE comments SET mod = {REJECTED_COMMENT_MOD} WHERE zid = 311 AND tid < 10"
    ))
    .unwrap();
    let cfg = f.config(&[("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(
        next_admitted(&f, &mut s),
        None,
        "15 shown: below the floor of 20"
    );
    let seen = s.state.conversations.get(&311).unwrap();
    assert_eq!((seen.comments, seen.selected), (25, 15));
    assert_eq!(seen.selection.as_deref(), Some("participant_visible/1"));
    assert_eq!(f.jobs().len(), 0);
    c.batch_execute(
        "UPDATE comments SET mod = 0, modified = now_as_millis() WHERE zid = 311 AND tid < 6",
    )
    .unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(311), "21 shown");
    assert_eq!(f.jobs()[0].3["shadow"]["selected"], 21);
}

/// The comments a query written here keeps, and their digest under `name`
/// (`polis-jobs.selection/1`: the header, the name, `tid\tsha256(txt)`), not
/// by the code under test. `keep` is a SQL condition on `comments`.
fn kept_by(c: &mut Client, zid: i32, name: &str, keep: &str) -> (Vec<i64>, String) {
    let rows = c
        .query(
            &format!(
                "SELECT tid::bigint, txt FROM comments WHERE zid = $1 AND ({keep}) ORDER BY tid"
            ),
            &[&zid],
        )
        .unwrap();
    let mut text = format!("polis-jobs.selection/1\n{name}\n");
    let mut tids = Vec::new();
    for r in &rows {
        let (tid, txt): (i64, String) = (r.get(0), r.get(1));
        text.push_str(&format!(
            "{tid}\t{}\n",
            contract::sha256_hex(txt.as_bytes())
        ));
        tids.push(tid);
    }
    (tids, contract::sha256_hex(text.as_bytes()))
}

/// What each of the three rules keeps of a conversation, by the queries
/// above: every comment; every comment but the moderated-out ones; what
/// participants are shown (`shown`).
fn expected_under(c: &mut Client, zid: i32, selection: &str) -> (Vec<i64>, String) {
    match selection {
        "all_comments/1" => kept_by(c, zid, selection, "true"),
        "all_but_moderated_out/1" => {
            kept_by(c, zid, selection, &format!("mod <> {REJECTED_COMMENT_MOD}"))
        }
        "participant_visible/1" => shown(c, zid),
        other => panic!("not a rule: {other}"),
    }
}

/// A strict-moderation conversation of 40 comments in all three moderation
/// states: 0-9 moderated out, 10-34 moderated in (11 inactive, 12 muted),
/// 35-39 unmoderated. Participants are shown 23; every comment but the
/// moderated-out ones is 30; every comment is 40.
fn three_states(f: &Fixture, zid: i32) {
    f.conversation(zid, 40);
    f.superuser()
        .batch_execute(&format!(
            "UPDATE conversations SET strict_moderation = true WHERE zid = {zid};
             UPDATE comments SET mod = {REJECTED_COMMENT_MOD} WHERE zid = {zid} AND tid < 10;
             UPDATE comments SET mod = 1 WHERE zid = {zid} AND tid BETWEEN 10 AND 34;
             UPDATE comments SET active = false WHERE zid = {zid} AND tid = 11;
             UPDATE comments SET velocity = 0 WHERE zid = {zid} AND tid = 12;"
        ))
        .unwrap();
}

/// Admit, record and cancel the next run, as `next_admitted`; its
/// conversation, job and run record's `config_effective` (None: nothing).
fn next_run(f: &Fixture, s: &mut Scheduler<'_>) -> Option<(i32, String, Value)> {
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone()?;
    let record: Value = f
        .superuser()
        .query_one(
            "SELECT pd_run_record($1,$2::text::uuid)",
            &[&ENV, &flight.job_id],
        )
        .unwrap()
        .get(0);
    f.cancel(&flight.job_id);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    Some((
        flight.zid,
        flight.job_id,
        record["config_effective"].clone(),
    ))
}

/// Every run until nothing is left to admit, as (zid, selection, job, config).
fn drain(f: &Fixture, s: &mut Scheduler<'_>) -> Vec<(i32, String, String, Value)> {
    let mut out = Vec::new();
    while let Some((zid, job, config)) = next_run(f, s) {
        let selection = config["selection"].as_str().unwrap().to_owned();
        out.push((zid, selection, job, config));
        assert!(
            out.len() <= 16,
            "{:?}",
            out.iter().map(|r| (r.0, &r.1)).collect::<Vec<_>>()
        );
    }
    out
}

fn pairs(runs: &[(i32, String, String, Value)]) -> Vec<(i32, &str)> {
    runs.iter().map(|r| (r.0, r.1.as_str())).collect()
}

/// The lists add runs and replace none. Every conversation runs under what
/// participants are shown, as without them; one on both lists also runs under
/// every comment and under every comment but the moderated-out ones: three
/// jobs, three run records naming their rules with the digest and count of
/// what each lays out, three publication scopes, and no shared "unchanged":
/// a moderation reruns exactly the rules whose selection it changes.
#[test]
fn a_conversation_on_both_lists_runs_under_all_three_rules_each_its_own_job() {
    let f = Fixture::new();
    for zid in [321, 322, 323] {
        three_states(&f, zid);
    }
    let mut c = f.superuser();
    let cfg = f.config(&[
        ("DELPHI_SHADOW_ALL_COMMENTS", "z321 z322"),
        ("DELPHI_SHADOW_ALL_BUT_MODERATED_OUT", "z321"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    let runs = drain(&f, &mut s);
    assert_eq!(
        pairs(&runs),
        [
            (321, "participant_visible/1"),
            (322, "participant_visible/1"),
            (323, "participant_visible/1"),
            (321, "all_comments/1"),
            (321, "all_but_moderated_out/1"),
            (322, "all_comments/1"),
        ],
        "every conversation's own run first, then the runs the lists add"
    );
    for (zid, selection, _, config) in &runs {
        let (tids, digest) = expected_under(&mut c, *zid, selection);
        assert_eq!(config["shadow"]["selection"], selection.as_str());
        assert_eq!(
            config["shadow"]["selection_sha256"],
            digest.as_str(),
            "{zid} {selection}"
        );
        assert_eq!(
            config["shadow"]["selected"],
            tids.len() as i64,
            "{zid} {selection}"
        );
        assert_eq!(config["shadow"]["comments"], 40, "every comment embedded");
        assert_eq!(config["exclude_comment_selections"], false);
        let scope = match selection.as_str() {
            "participant_visible/1" => "delphi",
            "all_comments/1" => "delphi:all_comments",
            _ => "delphi:all_but_moderated_out",
        };
        assert_eq!(config["result_scope"], scope, "{zid} {selection}");
        if selection == "participant_visible/1" {
            assert!(
                config["shadow"].get("follows").is_none(),
                "today's run, as it was"
            );
        } else {
            assert_eq!(
                config["shadow"]["follows"],
                Value::Null,
                "the first of its rule"
            );
        }
    }
    let selected: Vec<i64> = runs
        .iter()
        .map(|r| r.3["shadow"]["selected"].as_i64().unwrap())
        .collect();
    assert_eq!(
        selected,
        [23, 23, 23, 40, 30, 40],
        "three rules, three sets of 321"
    );
    let jobs: std::collections::BTreeSet<&str> = runs.iter().map(|r| r.2.as_str()).collect();
    assert_eq!(jobs.len(), 6, "six jobs");
    // The conversation's own state entry is its run under what participants
    // are shown, whatever else ran.
    let seen = s.state.conversations.get(&321).unwrap();
    assert_eq!(seen.selection.as_deref(), Some("participant_visible/1"));
    assert_eq!(seen.job_id.as_deref(), Some(runs[0].2.as_str()));
    assert!(drain(&f, &mut s).is_empty(), "nothing changed");
    let lines = scheduler::kept_lines();
    assert!(
        lines.iter().any(|l| l.contains(r#""event":"rules""#)
            && l.contains(r#""all_comments":2"#)
            && l.contains(r#""all_comments_found":2"#)
            && l.contains(r#""all_but_moderated_out_found":1"#)),
        "{lines:?}"
    );
    f.lines.borrow_mut().extend(lines);

    // 321: a moderated-in comment moderated out. What participants are shown
    // changes, and every comment but the moderated-out ones; every comment
    // does not. 322: an unmoderated comment moderated in (strict): what
    // participants are shown changes; every comment does not.
    let lines = scheduler::kept_lines();
    f.lines.borrow_mut().extend(lines);
    c.batch_execute(&format!(
        "UPDATE comments SET mod = {REJECTED_COMMENT_MOD}, modified = now_as_millis() WHERE zid = 321 AND tid = 20;
         UPDATE comments SET mod = 1, modified = now_as_millis() WHERE zid = 322 AND tid = 35;"
    ))
    .unwrap();
    let again = drain(&f, &mut s);
    assert_eq!(
        pairs(&again),
        [
            (321, "participant_visible/1"),
            (322, "participant_visible/1"),
            (321, "all_but_moderated_out/1"),
        ]
    );
    assert_eq!(
        again[2].3["shadow"]["follows"],
        runs[4].2.as_str(),
        "it follows its rule's last run"
    );
    let lines = scheduler::kept_lines();
    let unchanged = |rule: &str| {
        lines
            .iter()
            .filter(|l| {
                l.contains(r#""event":"unchanged""#)
                    && l.contains(&format!(r#""selection":"{rule}""#))
            })
            .count()
    };
    assert_eq!(
        unchanged("all_comments/1"),
        2,
        "321 and 322 under every comment: read once each, unchanged"
    );
    assert_eq!(
        unchanged("all_but_moderated_out/1"),
        1,
        "321's new run, read once after it"
    );
    f.lines.borrow_mut().extend(lines);
}

/// A code taken off a list and put back, at a rerun interval of zero and at
/// the default, for each rule: put back with nothing changed, nothing runs
/// (its last run is its rule's current one); put back after a comment
/// changed, it runs; and a selection that changed and came back runs again,
/// as a new job, never the superseded one that the queue's binding would hand
/// back. The decision is read from the run history in Postgres: losing the
/// state file changes none of it.
#[test]
fn a_code_taken_off_and_put_back_runs_only_when_its_selection_changed() {
    for rule in ["all_comments/1", "all_but_moderated_out/1"] {
        for rerun in ["0", "86400"] {
            let f = Fixture::new();
            three_states(&f, 331);
            let mut c = f.superuser();
            let key = if rule == "all_comments/1" {
                "DELPHI_SHADOW_ALL_COMMENTS"
            } else {
                "DELPHI_SHADOW_ALL_BUT_MODERATED_OUT"
            };
            let listed = f.config(&[(key, "z331"), ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", rerun)]);
            let off = f.config(&[("DELPHI_SHADOW_RERUN_AFTER_SECONDS", rerun)]);
            // Past the rerun window, at the default: the runs made so far are
            // set two days back, as if two days had passed (the run records,
            // and the state entry of the conversation's own run).
            let wait = |c: &mut Client, s: &mut Scheduler<'_>| {
                if rerun != "0" {
                    c.batch_execute(
                        "UPDATE delphi_jobs SET created_at = created_at - interval '2 days' WHERE zid = 331",
                    )
                    .unwrap();
                    if let Some(seen) = s.state.conversations.get_mut(&331) {
                        seen.admitted_at_ms = seen.admitted_at_ms.map(|t| t - 2 * 86_400_000);
                    }
                }
            };
            fn restart<'a>(cfg: &'a config::Config, s: Scheduler<'_>) -> Scheduler<'a> {
                s.state.save(&cfg.state_path).unwrap();
                Scheduler::new(cfg).unwrap()
            }
            let rule_runs = |f: &Fixture| -> Vec<(String, Value)> {
                f.jobs()
                    .into_iter()
                    .filter(|j| j.3["selection"] == rule)
                    .map(|j| (j.2, j.3))
                    .collect()
            };
            let case = format!("{rule} rerun {rerun}");

            let mut s = Scheduler::new(&listed).unwrap();
            assert_eq!(
                pairs(&drain(&f, &mut s)),
                [(331, "participant_visible/1"), (331, rule)],
                "{case}"
            );
            let first = rule_runs(&f);
            assert_eq!(first.len(), 1);
            // Off the list, then back on, nothing changed: nothing runs.
            let mut s = restart(&off, s);
            assert!(drain(&f, &mut s).is_empty(), "{case}: off");
            wait(&mut c, &mut s);
            let mut s = restart(&listed, s);
            assert!(drain(&f, &mut s).is_empty(), "{case}: back, unchanged");
            assert_eq!(rule_runs(&f).len(), 1, "{case}");

            // Off the list, a comment's text changes, back on: it runs.
            let mut s = restart(&off, s);
            c.batch_execute(
                "UPDATE comments SET txt = txt || ' (edited)', modified = now_as_millis() WHERE zid = 331 AND tid = 20",
            )
            .unwrap();
            wait(&mut c, &mut s);
            assert_eq!(
                pairs(&drain(&f, &mut s)),
                [(331, "participant_visible/1")],
                "{case}: off, changed"
            );
            wait(&mut c, &mut s);
            let mut s = restart(&listed, s);
            assert_eq!(
                pairs(&drain(&f, &mut s)),
                [(331, rule)],
                "{case}: back, changed"
            );
            let second = rule_runs(&f);
            assert_eq!(second.len(), 2);
            assert_eq!(second[1].1["shadow"]["follows"], first[0].0.as_str());
            assert_ne!(
                second[1].1["shadow"]["selection_sha256"],
                first[0].1["shadow"]["selection_sha256"]
            );

            // The text changes back: the first run's selection again, which
            // the second has superseded. A new job, not the first one.
            c.batch_execute(
                "UPDATE comments SET txt = replace(txt, ' (edited)', ''), modified = now_as_millis() WHERE zid = 331 AND tid = 20",
            )
            .unwrap();
            wait(&mut c, &mut s);
            assert_eq!(
                pairs(&drain(&f, &mut s)),
                [(331, "participant_visible/1"), (331, rule)],
                "{case}: came back"
            );
            let third = rule_runs(&f);
            assert_eq!(third.len(), 3, "{case}: a new job");
            assert_ne!(third[2].0, first[0].0);
            assert_eq!(
                third[2].1["shadow"]["selection_sha256"], first[0].1["shadow"]["selection_sha256"],
                "{case}: the same selection as the first run"
            );
            assert_eq!(third[2].1["shadow"]["follows"], second[1].0.as_str());

            // The state file lost: the rule's decision is the same, read from
            // the run history (the conversation's own run is read again and
            // the queue hands back its last job, as today).
            wait(&mut c, &mut s);
            drop(s);
            std::fs::remove_file(&listed.state_path).unwrap();
            let mut lost = Scheduler::new(&listed).unwrap();
            let after = drain(&f, &mut lost);
            assert!(
                after.iter().all(|r| r.1 == "participant_visible/1"),
                "{case}: {:?}",
                pairs(&after)
            );
            assert_eq!(
                rule_runs(&f).len(),
                3,
                "{case}: nothing run again under the rule"
            );
            let lines = scheduler::kept_lines();
            f.lines.borrow_mut().extend(lines);
        }
    }
}

/// A run a list added whose admission committed but whose scheduler lost
/// track of it (a crash, a lost reply, a lost state file) is taken up from
/// its run record and watched, not run a second time beside it.
#[test]
fn a_rule_run_already_in_the_queue_is_taken_up_not_run_twice() {
    let f = Fixture::new();
    three_states(&f, 341);
    let cfg = f.config(&[
        ("DELPHI_SHADOW_ALL_COMMENTS", "z341"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_run(&f, &mut s).map(|r| r.0), Some(341));
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    let jobs = f.jobs().len();
    // The scheduler forgets it.
    s.state.in_flight = None;
    s.state.save(&cfg.state_path).unwrap();
    let mut again = Scheduler::new(&cfg).unwrap();
    again.cycle().unwrap();
    let taken = again.state.in_flight.clone().unwrap();
    assert_eq!(taken.job_id, flight.job_id, "the same job, taken up");
    assert_eq!(f.jobs().len(), jobs, "nothing admitted beside it");
    f.cancel(&taken.job_id);
    again.cycle().unwrap();
    assert!(again.state.in_flight.is_none());
    assert!(drain(&f, &mut again).is_empty());
    assert_eq!(f.jobs().len(), jobs);
}

/// The resolved codes only nominate. A code that names another conversation
/// by the time a run would be admitted (here moved to 352) queues nothing on
/// the old one: the admission's census snapshot finds no listed code naming
/// it, the resolution is read again, and the run goes to the conversation the
/// code names now. A code that names no conversation at first and later
/// does (an alias added) adds its rule at the next resolution; a second code
/// of a conversation already on the same list is one job, said in the log.
#[test]
fn a_stale_code_queues_nothing_and_aliases_are_one_job_per_list() {
    let f = Fixture::new();
    three_states(&f, 351);
    three_states(&f, 352);
    let mut c = f.superuser();
    c.batch_execute(
        "INSERT INTO zinvites(zid,zinvite) VALUES(351,'moved351');
         INSERT INTO zinvites(zid,zinvite) VALUES(351,'alias351');",
    )
    .unwrap();
    for code in ["moved351", "alias351", "later351"] {
        f.codes.borrow_mut().push(code.into());
    }
    let cfg = f.config(&[
        ("DELPHI_SHADOW_ALL_COMMENTS", "moved351 alias351 z351"),
        ("DELPHI_SHADOW_ALL_BUT_MODERATED_OUT", "later351"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(
        pairs(&drain(&f, &mut s)),
        [
            (351, "participant_visible/1"),
            (352, "participant_visible/1"),
            (351, "all_comments/1"),
        ],
        "three codes of 351 in one list: one job; later351 names nothing yet"
    );
    let lines = scheduler::kept_lines();
    assert!(
        lines.iter().any(|l| l.contains(r#""event":"rules""#)
            && l.contains(r#""all_comments":3"#)
            && l.contains(r#""all_comments_found":1"#)
            && l.contains(r#""all_comments_repeated":2"#)
            && l.contains(r#""all_but_moderated_out_found":0"#)),
        "{lines:?}"
    );
    f.lines.borrow_mut().extend(lines);

    // Every code of 351 but one is removed and the one left is moved to 352;
    // 351's comments change. The resolution held is a day old in nothing but
    // the codes: 351 is nominated, refused at its census, and nothing is
    // queued under the rule for it.
    c.batch_execute(
        "DELETE FROM zinvites WHERE zinvite IN ('alias351', 'z351');
         UPDATE zinvites SET zid = 352 WHERE zinvite = 'moved351';
         UPDATE comments SET txt = txt || ' (edited)', modified = now_as_millis() WHERE zid = 351 AND tid = 20;",
    )
    .unwrap();
    // The cycle that finds it stale queues nothing; the next reads the codes
    // again and runs the conversation the code names now.
    assert_eq!(pairs(&drain(&f, &mut s)), [(351, "participant_visible/1")]);
    let lines = scheduler::kept_lines();
    assert!(
        lines.iter().any(|l| l.contains(r#""event":"rules_stale""#)),
        "{lines:?}"
    );
    f.lines.borrow_mut().extend(lines);
    assert_eq!(pairs(&drain(&f, &mut s)), [(352, "all_comments/1")]);
    assert!(
        !f.jobs().iter().any(|j| j.1 == 351
            && j.3["selection"] == "all_comments/1"
            && j.3["shadow"]["follows"] != Value::Null),
        "nothing for 351 under the rule after the code moved"
    );
    let lines = scheduler::kept_lines();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains(r#""event":"rules""#))
            .count(),
        1
    );
    f.lines.borrow_mut().extend(lines);

    // An alias added later: at the next resolution it adds its rule.
    c.batch_execute("INSERT INTO zinvites(zid,zinvite) VALUES(352,'later351')")
        .unwrap();
    if let Some((day, _)) = s.rules.as_mut() {
        *day -= 1;
    }
    assert_eq!(
        pairs(&drain(&f, &mut s)),
        [(352, "all_but_moderated_out/1")]
    );
    let lines = scheduler::kept_lines();
    f.lines.borrow_mut().extend(lines);
}

/// With both lists absent or empty nothing is resolved and nothing is read
/// for them, no line names them, and every run's admission is what it was:
/// the same configuration, scope and key as the admission without them.
#[test]
fn with_no_list_every_run_is_as_before_and_nothing_is_read_for_them() {
    let mut configs = Vec::new();
    for lists in [
        &[][..],
        &[
            ("DELPHI_SHADOW_ALL_COMMENTS", ""),
            ("DELPHI_SHADOW_ALL_BUT_MODERATED_OUT", " "),
        ][..],
    ] {
        let f = Fixture::new();
        three_states(&f, 361);
        let mut extra = vec![("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0")];
        extra.extend_from_slice(lists);
        let cfg = f.config(&extra);
        let mut s = Scheduler::new(&cfg).unwrap();
        let census =
            db::read_only(&mut f.superuser(), 30_000, |tx| db::comment_set(tx, 361)).unwrap();
        let expected = plan::admission(361, &census, Some(plan::Set::Current), None);
        assert_eq!(expected.scope, config::SCOPE);
        assert_eq!(
            expected.key,
            format!("shadow:first:361:{}", &census.selection_digest[..48])
        );
        let runs = drain(&f, &mut s);
        assert_eq!(pairs(&runs), [(361, "participant_visible/1")]);
        assert!(s.rules.is_none(), "nothing resolved");
        let mut stored = runs[0].3.clone();
        let o = stored.as_object_mut().unwrap();
        assert_eq!(o.remove("result_scope"), Some(Value::from("delphi")));
        assert_eq!(o.remove("result_backend"), Some(Value::from("postgres")));
        assert_eq!(
            stored, expected.config,
            "the run record's configuration is the admission's"
        );
        let lines = scheduler::kept_lines();
        assert!(
            !lines.iter().any(|l| l.contains(r#""event":"rules"#)
                || l.contains("all_comments")
                || l.contains("all_but_moderated_out")
                || l.contains("follows")),
            "{lines:?}"
        );
        f.lines.borrow_mut().extend(lines);
        configs.push(stored);
    }
    assert_eq!(configs[0], configs[1], "absent and empty are the same");
}

// The named list (DELPHI_SHADOW_NAMED), the daily naming limit and the run's
// price bound. Every source and every stored named run below is a constructed
// row; no model is called.

const NAMED: &str = "DELPHI_SHADOW_NAMED";
const DAILY: &str = "DELPHI_NAMING_DAILY_MAX_USD";
const RUN_CAP: &str = "DELPHI_NAMING_RUN_MAX_USD";

fn namer() -> String {
    plan::namer_word(&plan::shadow_naming()).unwrap()
}

/// A constructed finished keyword run of `zid` under what participants are
/// shown, in the shadow's own scope, whose census had selection digest
/// `digest`. Returns its job id and configuration.
fn keyword_source(f: &Fixture, zid: i32, digest: &str) -> (String, Value) {
    let config = serde_json::json!({
        "selection": plan::SELECTION, "result_scope": config::SCOPE,
        "result_backend": "postgres", "exclude_comment_selections": false,
        "shadow": {"schema": "delphi-shadow/2", "comment_set_sha256": format!("{digest}-set"),
                   "comments": 3, "selection": plan::SELECTION, "selection_sha256": digest,
                   "selected": 3, "size_class": "small"}});
    store_keyword_source(f, zid, config)
}

fn store_keyword_source(f: &Fixture, zid: i32, config: Value) -> (String, Value) {
    let job = Uuid::new_v4();
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective) \
         VALUES($1,$2,$3,'full_pipeline','queued','succeeded',$4)",
        &[&job, &ENV, &zid, &config],
    )
    .unwrap();
    tx.commit().unwrap();
    (job.to_string(), config)
}

/// A constructed named run in `env` of `source` (selection digest `digest`)
/// with its frozen bound, its status, and `today` attempts started today and
/// `yesterday` started before today (UTC, by the database's clock).
#[allow(clippy::too_many_arguments)]
fn stored_named_run(
    f: &Fixture,
    env: &str,
    zid: i32,
    source: &str,
    digest: &str,
    bound: i64,
    status: &str,
    (today, yesterday): (i64, i64),
) -> String {
    let job = Uuid::new_v4();
    let config = serde_json::json!({
        "selection": plan::SELECTION, "names_of": source,
        "result_scope": plan::names_scope(plan::SELECTION, &namer()),
        "shadow": {"namer": namer(), "selection_sha256": digest,
                   "comment_set_sha256": format!("{digest}-set"), "comments": 3,
                   "names_of": source, "price_bound_micro_usd": bound}});
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective) \
         VALUES($1,$2,$3,'full_pipeline','queued',$4,$5)",
        &[&job, &env, &zid, &status, &config],
    )
    .unwrap();
    for epoch in 1..=today + yesterday {
        let started = if epoch <= yesterday {
            "date_trunc('day', clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '1 hour'"
        } else {
            "clock_timestamp()"
        };
        tx.execute(
            &format!(
                "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome,started_at) \
                 VALUES($1,$2,$3,$4,$5,'dead',{started})"
            ),
            &[&env, &Uuid::new_v4(), &job, &Uuid::new_v4(), &epoch],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    job.to_string()
}

/// One attempt of the job, started now, as the queue records a claim.
fn attempt_now(f: &Fixture, job: &str, epoch: i64) {
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome) \
         VALUES($1,$2,$3::text::uuid,$4,$5,'dead')",
        &[&ENV, &Uuid::new_v4(), &job, &Uuid::new_v4(), &epoch],
    )
    .unwrap();
    tx.commit().unwrap();
}

/// One attempt of the job started at `started`, an SQL expression over `d`,
/// the start of the current UTC day by the database's clock.
fn attempt_started(f: &Fixture, job: &str, epoch: i64, started: &str) {
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        &format!(
            "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome,started_at) \
             SELECT $1,$2,$3::text::uuid,$4,$5,'dead',{started} \
             FROM (SELECT date_trunc('day', clock_timestamp() AT TIME ZONE 'UTC') \
                          AT TIME ZONE 'UTC' AS start) d"
        ),
        &[&ENV, &Uuid::new_v4(), &job, &Uuid::new_v4(), &epoch],
    )
    .unwrap();
    tx.commit().unwrap();
}

/// An hour before the start of the current UTC day, by the database's clock.
const YESTERDAY: &str = "date_trunc('day', clock_timestamp() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '1 hour'";

/// The stdout record emitted when the pipeline's naming step completes.
fn naming_line(word: &str) -> String {
    let step = serde_json::json!({"step": "topic_names_call", "status": "ok", "outcome": word});
    format!("delphi_step/1 {step}")
}

/// The finalized output manifest of a named run whose topic model is `topic`.
fn named_manifest(topic: &str) -> String {
    serde_json::json!({
        "schema": "polis-jobs.output-manifest/2",
        "models": {"embed": "fixture-embed", "topic": topic, "narrative": null}})
    .to_string()
}

/// One attempt of `job` (lease epoch `epoch`) started at `when`, with the
/// manifest it wrote and, given `word`, the pipeline's naming line before it.
fn attempt_with_lines(
    tx: &mut postgres::Transaction<'_>,
    job: &Uuid,
    epoch: i64,
    when: &str,
    manifest: &str,
    word: Option<&str>,
) {
    let attempt = Uuid::new_v4();
    tx.execute(
        &format!(
            "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome,started_at) \
             VALUES($1,$2,$3,$4,$5,'succeeded',{when})"
        ),
        &[&ENV, &attempt, job, &Uuid::new_v4(), &epoch],
    )
    .unwrap();
    if let Some(word) = word {
        tx.execute(
            "INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2,1,'stdout',$3)",
            &[&ENV, &attempt, &naming_line(word)],
        )
        .unwrap();
    }
    tx.execute(
        "INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2,2,'manifest',$3)",
        &[&ENV, &attempt, &manifest],
    )
    .unwrap();
}

/// A constructed succeeded named run of `source` by `namer`, admitted today
/// or (with `yesterday`) an hour before today's UTC start, with one attempt,
/// the finalized output manifest that attempt wrote, whose topic model is
/// `topic` (`keywords` for a run that kept its keyword names), and the
/// pipeline's naming line (outcome `word`) in the same attempt; `None`
/// writes no such line. Returns the run's job id.
#[allow(clippy::too_many_arguments)]
fn named_outcome_by(
    f: &Fixture,
    zid: i32,
    source: &str,
    digest: &str,
    topic: &str,
    yesterday: bool,
    namer: &str,
    word: Option<&str>,
) -> String {
    let job = Uuid::new_v4();
    let config = serde_json::json!({
        "selection": plan::SELECTION, "names_of": source,
        "result_scope": plan::names_scope(plan::SELECTION, namer),
        "shadow": {"namer": namer, "selection_sha256": digest,
                   "comment_set_sha256": format!("{digest}-set"), "comments": 3,
                   "names_of": source, "price_bound_micro_usd": 500_000}});
    let manifest = named_manifest(topic);
    let when = if yesterday {
        YESTERDAY
    } else {
        "clock_timestamp()"
    };
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        &format!(
            "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective,created_at,output_manifest_digest) \
             VALUES($1,$2,$3,'full_pipeline','queued','succeeded',$4,{when},sha256(convert_to($5::text,'UTF8')))"
        ),
        &[&job, &ENV, &zid, &config, &manifest],
    )
    .unwrap();
    attempt_with_lines(&mut tx, &job, 1, when, &manifest, word);
    tx.commit().unwrap();
    job.to_string()
}

/// Ends the admitted named run `job` as the pipeline ends one that kept its
/// keyword names for `word`: succeeded, admitted an hour before today's UTC
/// start, with an attempt holding the naming line and the finalized manifest.
fn ended_on_keywords(f: &Fixture, job: &str, word: &str) {
    let job = Uuid::parse_str(job).unwrap();
    let manifest = named_manifest("keywords");
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        &format!(
            "UPDATE delphi_jobs SET status = 'succeeded', created_at = {YESTERDAY}, \
             output_manifest_digest = sha256(convert_to($3::text,'UTF8')) \
             WHERE env = $1 AND job_id = $2"
        ),
        &[&ENV, &job, &manifest],
    )
    .unwrap();
    attempt_with_lines(&mut tx, &job, 90, YESTERDAY, &manifest, Some(word));
    tx.commit().unwrap();
}

/// The queue's named-run request keys of the shadow env, in order.
fn names_requests(f: &Fixture) -> Vec<String> {
    f.superuser()
        .query(
            "SELECT request_key FROM polis_queue_requests \
             WHERE env = $1 AND request_key LIKE 'shadow:names:%' ORDER BY request_key",
            &[&ENV],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// What `db::naming_sources` reads for these conversations' runs under what
/// participants are shown, by `namer`.
fn sources_by(f: &Fixture, zids: &[i32], namer: &str) -> Vec<db::NamingSource> {
    let targets: Vec<(i32, &str)> = zids.iter().map(|z| (*z, plan::SELECTION)).collect();
    db::read_only(&mut f.superuser(), 30_000, |tx| {
        db::naming_sources(tx, ENV, &targets, namer)
    })
    .unwrap()
}

/// The named runs of the shadow env, oldest first: (zid, job, config).
fn named_jobs(f: &Fixture) -> Vec<(i32, String, Value)> {
    f.jobs()
        .into_iter()
        .filter(|(env, _, _, c)| env == ENV && !c["names_of"].is_null())
        .map(|(_, zid, job, c)| (zid, job, c))
        .collect()
}

/// The kept lines of `event`, parsed.
fn kept_events(f: &Fixture, event: &str) -> Vec<Value> {
    let lines = scheduler::kept_lines();
    let out = events(&lines, event);
    f.lines.borrow_mut().extend(lines);
    out
}

/// Every line as JSON with the parts that differ between two runs of the
/// same plan removed (job ids, which are random, and elapsed seconds).
fn plan_lines(lines: &[String]) -> Vec<Value> {
    lines
        .iter()
        .filter_map(|l| l.find('{').map(|i| &l[i..]))
        .map(|l| {
            let mut v: Value = serde_json::from_str(l).unwrap();
            if let Some(o) = v.as_object_mut() {
                o.remove("job_id");
                o.remove("seconds_since_admission");
            }
            v
        })
        .collect()
}

/// With the list absent or empty, or the daily limit absent, empty or 0 and
/// no list, the plan is what it was: the same runs in the same order with
/// the same configurations, the same log lines (job ids and elapsed seconds
/// aside), nothing named, and no line about naming. A run cap that is not a
/// number is not read without a list.
#[test]
fn with_every_naming_setting_absent_the_plan_and_its_lines_are_as_before() {
    let mut seen: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
    for settings in [
        &[][..],
        &[(NAMED, " , "), (DAILY, "")][..],
        &[(DAILY, "0")][..],
        &[(DAILY, "5"), (RUN_CAP, "garbage")][..],
    ] {
        let f = Fixture::new();
        three_states(&f, 371);
        three_states(&f, 372);
        let mut extra = vec![
            ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
            ("DELPHI_SHADOW_BENCHMARK", "z372"),
        ];
        extra.extend_from_slice(settings);
        let cfg = f.config(&extra);
        assert!(cfg.named.is_empty());
        let _ = scheduler::kept_lines();
        let mut s = Scheduler::new(&cfg).unwrap();
        let runs = drain(&f, &mut s);
        assert_eq!(
            pairs(&runs),
            [
                (372, "participant_visible/1"),
                (371, "participant_visible/1")
            ]
        );
        assert!(s.named.is_none(), "nothing resolved");
        assert!(named_jobs(&f).is_empty());
        let lines = scheduler::kept_lines();
        assert!(
            !lines
                .iter()
                .any(|l| ["\"named", "\"naming", "names_of", "namer"]
                    .iter()
                    .any(|w| l.contains(w))),
            "no line names naming: {lines:?}"
        );
        let configs = runs.iter().map(|r| r.3.clone()).collect();
        let plan = plan_lines(&lines);
        f.lines.borrow_mut().extend(lines);
        seen.push((configs, plan));
    }
    for other in &seen[1..] {
        assert_eq!(other.0, seen[0].0, "the same configurations");
        assert_eq!(other.1, seen[0].1, "the same lines");
    }
}

/// A listed conversation with a finished keyword run: no daily limit names
/// nothing and says why once; a limit names it once, with the namer fixed
/// in code and the run cap frozen into its configuration; once asked, it
/// is never asked again for the same run.
#[test]
fn a_listed_conversation_is_named_once_and_only_under_a_daily_limit() {
    let f = Fixture::new();
    f.conversation(381, 3); // under the floor: no keyword run is admitted
    let (source, _) = keyword_source(&f, 381, "digest381");
    let list = [("DELPHI_SHADOW_BENCHMARK", "z381"), (NAMED, "z381")];
    let cfg = f.config(&list);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    assert!(named_jobs(&f).is_empty());
    let held = kept_events(&f, "naming_held");
    assert_eq!(held.len(), 1, "said once: {held:?}");
    assert_eq!(held[0]["reason"], "no_daily_limit");

    let mut extra = list.to_vec();
    extra.push((DAILY, "5"));
    let cfg = f.config(&extra);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    let named = named_jobs(&f);
    assert_eq!(named.len(), 1);
    let (zid, job, config) = &named[0];
    assert_eq!((*zid, job), (381, &flight.job_id));
    assert_eq!(config["names_of"], source.as_str());
    assert_eq!(config["naming"], plan::shadow_naming());
    assert_eq!(
        config["result_scope"],
        plan::names_scope(plan::SELECTION, &namer()).as_str()
    );
    assert_eq!(config["shadow"]["namer"], namer().as_str());
    assert_eq!(config["shadow"]["price_bound_micro_usd"], 500_000);
    assert_eq!(config["shadow"]["selection_sha256"], "digest381");
    let admitted = kept_events(&f, "admitted");
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0]["names_of"], source.as_str());
    f.cancel(&flight.job_id);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    for _ in 0..2 {
        s.cycle().unwrap();
    }
    assert!(s.state.in_flight.is_none());
    assert_eq!(
        named_jobs(&f).len(),
        1,
        "its key is taken: never asked again"
    );
    let passed = kept_events(&f, "already_named");
    assert_eq!(passed.len(), 1, "{passed:?}");
    assert_eq!(passed[0]["job_id"], source.as_str());
}

/// The limit's boundary, from stored attempts alone: today's attempts count
/// at their run's frozen bound, whichever conversation (listed or not) they
/// named; an attempt before today and a named run of another env do not.
/// With the bound at 0.50 under a limit of 5, an admission reserves the
/// bound for each of the queue's three attempts (1.50): spent 3.499999 and
/// 3.5 admit (the second exactly at the limit), 3.500001 does not.
#[test]
fn the_daily_limit_admits_up_to_exactly_its_amount_and_not_past_it() {
    for (last, admitted) in [(499_999, true), (500_000, true), (500_001, false)] {
        let f = Fixture::new();
        f.conversation(391, 3);
        f.conversation(393, 3);
        keyword_source(&f, 391, "digest391");
        let (other, _) = keyword_source(&f, 393, "digest393");
        // 2 attempts today at 1.50 (3.00), 1 today at `last`, 3 before today.
        stored_named_run(&f, ENV, 393, &other, "digest393", 1_500_000, "dead", (2, 0));
        stored_named_run(&f, ENV, 393, &other, "digest393", last, "succeeded", (1, 3));
        stored_named_run(
            &f,
            "shadow-other-1",
            393,
            &other,
            "d",
            9_000_000,
            "dead",
            (1, 0),
        );
        let cfg = f.config(&[
            ("DELPHI_SHADOW_BENCHMARK", "z391"),
            (NAMED, "z391"),
            (DAILY, "5"),
            (RUN_CAP, "0.5"),
        ]);
        let mut s = Scheduler::new(&cfg).unwrap();
        s.cycle().unwrap();
        let spent = 3_000_000 + last;
        if admitted {
            assert_eq!(s.state.in_flight.as_ref().map(|i| i.zid), Some(391));
            assert!(kept_events(&f, "naming_held").is_empty());
        } else {
            assert!(s.state.in_flight.is_none());
            let held = kept_events(&f, "naming_held");
            assert_eq!(held.len(), 1);
            assert_eq!(held[0]["reason"], "daily_limit");
            assert_eq!(held[0]["spent_micro_usd"], spent);
            assert_eq!(held[0]["bound_micro_usd"], 500_000);
            assert_eq!(held[0]["reserve_micro_usd"], 1_500_000);
            assert_eq!(held[0]["limit_micro_usd"], 5_000_000);
        }
        let read = db::read_only(&mut f.superuser(), 30_000, |tx| {
            db::naming_state(tx, ENV, 500_000)
        })
        .unwrap();
        assert_eq!(
            read.spent_micro_usd,
            spent + if admitted { 500_000 } else { 0 }
        );
    }
}

/// The tally is what is stored: a scheduler that named a run whose attempts
/// reached the limit holds the next, and a new one started mid-day with its
/// state file gone reads the same spend and holds it too.
#[test]
fn a_restart_mid_day_reaches_the_same_tally_from_what_is_stored() {
    let f = Fixture::new();
    f.conversation(401, 3);
    f.conversation(402, 3);
    keyword_source(&f, 401, "digest401");
    keyword_source(&f, 402, "digest402");
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z401 z402"),
        (NAMED, "z401 z402"),
        // The least that admits a 0.50 run: room for its three attempts.
        (DAILY, "1.5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    assert_eq!(flight.zid, 401);
    // Its first attempt and a retry (a box lost while a request was out).
    f.cancel(&flight.job_id);
    attempt_now(&f, &flight.job_id, 1);
    attempt_now(&f, &flight.job_id, 2);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    s.cycle().unwrap();
    assert!(
        s.state.in_flight.is_none(),
        "1.00 spent, 1.50 to reserve: 402 waits"
    );
    let before = kept_events(&f, "naming_held");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0]["spent_micro_usd"], 1_000_000);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    let mut again = Scheduler::new(&cfg).unwrap();
    again.cycle().unwrap();
    assert!(again.state.in_flight.is_none());
    let after = kept_events(&f, "naming_held");
    assert_eq!(after, before, "the same tally, read from Postgres");
    assert_eq!(named_jobs(&f).len(), 1);
}

/// The worst case the simple controls leave, with one scheduler: the queue
/// gives a named run three attempts (read from the queue's own record), each
/// of which may send its one request, so one named run can send three; its
/// admission reserved all three, so the day's count reaches the limit and
/// never passes it, and the next conversation waits.
#[test]
fn a_named_run_sends_at_most_its_three_attempts_and_the_day_stays_within_its_limit() {
    let f = Fixture::new();
    f.conversation(421, 3);
    f.conversation(422, 3);
    keyword_source(&f, 421, "digest421");
    keyword_source(&f, 422, "digest422");
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z421 z422"),
        (NAMED, "z421 z422"),
        (DAILY, "1.5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    assert_eq!(flight.zid, 421);
    let attempts: i64 = f
        .superuser()
        .query_one(
            "SELECT max_attempts::bigint FROM polis_queue_jobs \
             WHERE env = $1 AND job_id = $2::text::uuid",
            &[&ENV, &flight.job_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        attempts,
        config::NAMING_ATTEMPTS,
        "the queue's attempts are the ones the admission reserved"
    );
    // Every attempt reaches the naming step, sends, and fails after it.
    f.cancel(&flight.job_id);
    for epoch in 1..=attempts {
        attempt_now(&f, &flight.job_id, epoch);
    }
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none(), "422 waits");
    let held = kept_events(&f, "naming_held");
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(
        held[0]["spent_micro_usd"], 1_500_000,
        "three requests at 0.50"
    );
    assert_eq!(
        held[0]["limit_micro_usd"], 1_500_000,
        "at the limit, not past it"
    );
    assert_eq!(named_jobs(&f).len(), 1);
}

/// An attempt is counted on the UTC day it started (by the database's
/// clock), whenever its request left: one started a microsecond before
/// today's start is yesterday's, one started exactly at it is today's.
#[test]
fn an_attempt_is_counted_on_the_utc_day_it_started() {
    let f = Fixture::new();
    f.conversation(431, 3);
    let (source, _) = keyword_source(&f, 431, "digest431");
    let job = stored_named_run(&f, ENV, 431, &source, "digest431", 500_000, "dead", (0, 0));
    let spent = |f: &Fixture| {
        db::read_only(&mut f.superuser(), 30_000, |tx| {
            db::naming_state(tx, ENV, 500_000)
        })
        .unwrap()
        .spent_micro_usd
    };
    attempt_started(&f, &job, 1, "d.start - interval '1 microsecond'");
    assert_eq!(spent(&f), 0, "started before midnight: yesterday's");
    attempt_started(&f, &job, 2, "d.start");
    assert_eq!(spent(&f), 500_000, "started at midnight: today's");
}

/// A named run that kept keyword names (its manifest's topic model is
/// `keywords`) because of a provider error (`http_503`) leaves its source
/// eligible for a retry. It
/// is asked again on a later UTC day, under a key of its own, counted
/// against that day's limit, and never again the same day (a timeout
/// today). One whose manifest names the model is named for good.
#[test]
fn a_named_run_that_fell_back_on_a_provider_error_is_asked_again_on_a_later_day_only() {
    let f = Fixture::new();
    for zid in [441, 442, 443] {
        f.conversation(zid, 3);
    }
    let (s441, _) = keyword_source(&f, 441, "digest441");
    let (s442, _) = keyword_source(&f, 442, "digest442");
    let (s443, _) = keyword_source(&f, 443, "digest443");
    let n = namer();
    named_outcome_by(
        &f,
        441,
        &s441,
        "digest441",
        "keywords",
        true,
        &n,
        Some("http_503"),
    );
    named_outcome_by(
        &f,
        442,
        &s442,
        "digest442",
        "keywords",
        false,
        &n,
        Some("timeout"),
    );
    named_outcome_by(
        &f,
        443,
        &s443,
        "digest443",
        "claude-sonnet-5-5",
        true,
        &n,
        Some("named"),
    );
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z441 z442 z443"),
        (NAMED, "z443 z442 z441"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    assert_eq!(
        flight.zid, 441,
        "443 has the model's names; 442 fell back today; 441 fell back yesterday"
    );
    let keys = names_requests(&f);
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(keys[0].starts_with("shadow:names:441:"), "{keys:?}");
    assert!(keys[0].ends_with(":2"), "a key of its own: {keys:?}");
    // Counted against today's limit: the fallback of today (one attempt at
    // 0.50) and the new run (queued, one bound).
    let read = db::read_only(&mut f.superuser(), 30_000, |tx| {
        db::naming_state(tx, ENV, 500_000)
    })
    .unwrap();
    assert_eq!(read.spent_micro_usd, 1_000_000);
    // Once it has ended, nothing is asked again today.
    f.cancel(&flight.job_id);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.in_flight.is_none());
    assert_eq!(named_jobs(&f).len(), 4, "the three stored and the one ask");
}

/// A named run of these comments that kept keyword names today, even for a
/// reason that can pass (a timeout), holds every keyword run of the same
/// comments until the next UTC day, not only its own source: a newer keyword
/// run of the same comments (a repeat) is not asked the same day.
#[test]
fn a_fallback_today_holds_a_newer_keyword_run_of_the_same_comments() {
    let f = Fixture::new();
    f.conversation(451, 3);
    let (first, _) = keyword_source(&f, 451, "digest451");
    named_outcome_by(
        &f,
        451,
        &first,
        "digest451",
        "keywords",
        false,
        &namer(),
        Some("timeout"),
    );
    let (_rerun, _) = keyword_source(&f, 451, "digest451");
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z451"),
        (NAMED, "z451"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert!(
        s.state.in_flight.is_none(),
        "fell back today: the repeat waits for a later day"
    );
    assert_eq!(named_jobs(&f).len(), 1, "only the fallback of today");
}

/// A large source's named run was refused by
/// the naming program before any request (`too_large`) and kept its keyword
/// names on an earlier UTC day. Today, with the comments unchanged, no named
/// run is admitted, for that source or for a newer keyword run of the same
/// comments, on any cycle: no run record, no queue request, nothing stored.
#[test]
fn a_source_refused_as_too_large_is_not_asked_again_while_its_comments_are_unchanged() {
    let f = Fixture::new();
    f.conversation(461, 3);
    let (source, _) = keyword_source(&f, 461, "digest461");
    named_outcome_by(
        &f,
        461,
        &source,
        "digest461",
        "keywords",
        true,
        &namer(),
        Some("too_large"),
    );
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z461"),
        (NAMED, "z461"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.in_flight.is_none(), "not asked again");
    assert_eq!(named_jobs(&f).len(), 1, "only the earlier fallback");
    assert!(names_requests(&f).is_empty(), "no request to the queue");
    let passed = kept_events(&f, "already_named");
    assert_eq!(passed.len(), 1, "said once: {passed:?}");
    assert_eq!(passed[0]["job_id"], source.as_str());
    let read = sources_by(&f, &[461], &namer());
    assert!(read[0].named && read[0].asked, "{read:?}");
    assert_eq!(read[0].asks, 1);

    // A newer keyword run of the same comments (the same digests) is held
    // by the same refusal.
    let (repeat, _) = keyword_source(&f, 461, "digest461");
    for _ in 0..2 {
        s.cycle().unwrap();
    }
    assert!(s.state.in_flight.is_none());
    assert_eq!(named_jobs(&f).len(), 1);
    assert!(names_requests(&f).is_empty());
    let storage = f
        .superuser()
        .query_one(
            "SELECT (SELECT count(*) FROM polis_queue_attempts WHERE env=$1),
                (SELECT count(*) FROM delphi_result_batches WHERE env=$1),
                (SELECT count(*) FROM delphi_result_rows WHERE env=$1)",
            &[&ENV],
        )
        .unwrap();
    assert_eq!(storage.get::<_, i64>(0), 1, "only the original attempt");
    assert_eq!(storage.get::<_, i64>(1), 0, "no new result batch");
    assert_eq!(storage.get::<_, i64>(2), 0, "no new result row");
    let read = sources_by(&f, &[461], &namer());
    assert_eq!(read[0].source.as_ref().unwrap().0, repeat);
    assert!(
        read[0].named && !read[0].asked,
        "named by the same comments: {read:?}"
    );
}

/// One comment added to a source refused as `too_large` makes a keyword run
/// of other comments (other digests): it is asked once, under its own key,
/// and when that run is refused in turn it is held like the first.
#[test]
fn a_comment_added_to_a_refused_source_is_asked_once_and_then_held() {
    let f = Fixture::new();
    f.conversation(462, 3);
    let snapshot = || {
        let census =
            db::read_only(&mut f.superuser(), 30_000, |tx| db::comment_set(tx, 462)).unwrap();
        let mut config = plan::admission(462, &census, None, None).config;
        config["result_scope"] = config::SCOPE.into();
        store_keyword_source(&f, 462, config)
    };
    let (old, config) = snapshot();
    let refused = stored_names_of(&f, 462, &old, &config);
    ended_on_keywords(&f, &refused, "too_large");
    assert!(sources_by(&f, &[462], &namer())[0].named);

    f.superuser().execute(
        "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(462,0,462000,'one more comment',0,true)",
        &[],
    ).unwrap();
    let (grown, config) = snapshot();
    assert_eq!(config["shadow"]["selected"], 4);
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z462"),
        (NAMED, "z462"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().expect("asked once");
    let named = named_jobs(&f);
    assert_eq!(named.len(), 2, "the earlier fallback and one ask");
    assert_eq!(named[1].2["names_of"], grown.as_str());
    let keys = names_requests(&f);
    assert_eq!(keys.len(), 1, "{keys:?}");
    assert!(!keys[0].ends_with(":2"), "its first ask: {keys:?}");
    // While it is in flight nothing else is admitted.
    s.cycle().unwrap();
    assert_eq!(named_jobs(&f).len(), 2);

    // It is refused too; on a later day it is not asked again.
    ended_on_keywords(&f, &flight.job_id, "too_large");
    let read = sources_by(&f, &[462], &namer());
    assert_eq!(read[0].source.as_ref().unwrap().0, grown);
    assert!(read[0].named && read[0].asked, "held: {read:?}");
    assert_eq!(read[0].asks, 1);
}

/// An earlier model refused this source. The current namer gets one ask,
/// even across scheduler cycles, and its own refusal holds on a later day.
#[test]
fn a_new_namer_asks_a_refused_source_once() {
    let f = Fixture::new();
    f.conversation(463, 3);
    let (source, _) = keyword_source(&f, 463, "digest463");
    let mut previous = plan::shadow_naming();
    previous["model"] = "claude-haiku-5-5".into();
    let previous = plan::namer_word(&previous).unwrap();
    assert_ne!(previous, namer());
    named_outcome_by(
        &f,
        463,
        &source,
        "digest463",
        "keywords",
        true,
        &previous,
        Some("too_large"),
    );
    assert!(sources_by(&f, &[463], &previous)[0].asked);

    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z463"),
        (NAMED, "z463"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let job = s.state.in_flight.as_ref().unwrap().job_id.clone();
    let jobs = named_jobs(&f);
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[1].2["names_of"], source.as_str());
    assert_eq!(jobs[1].2["shadow"]["namer"], namer());
    ended_on_keywords(&f, &job, "too_large");
    let read = sources_by(&f, &[463], &namer());
    assert!(read[0].named && read[0].asked);
    assert_eq!(read[0].asks, 1);
    s.cycle().unwrap();
    assert_eq!(names_requests(&f).len(), 1);
}

/// The scheduler retries yesterday's verified keyword fallback under a new
/// key, even if the call record was lost or only the start of it survived.
#[test]
fn recoverable_or_unreadable_fallbacks_get_one_next_day_request() {
    for (word, extra_line) in [
        (Some("namer_failed"), None),
        (Some("http_400"), None),
        (None, None),
        (
            None,
            Some(r#"delphi_step/1 {"step":"topic_names_call","status":"ok","outcome":"too_large""#),
        ),
        (None, Some("Topic naming by fixture: outcome too_large")),
        (
            None,
            Some(
                r#"delphi_step/1 {"step":"topic_names_call","status":"ok","outcome":"timeout","outcome":"too_large"}"#,
            ),
        ),
        (
            Some("too_large"),
            Some(r#"delphi_step/1 {"step":"topic_names_call","status":"ok","outcome":"timeout"}"#),
        ),
    ] {
        let f = Fixture::new();
        f.conversation(464, 3);
        let (source, _) = keyword_source(&f, 464, "digest464");
        let job = named_outcome_by(
            &f,
            464,
            &source,
            "digest464",
            "keywords",
            true,
            &namer(),
            word,
        );
        if let Some(line) = extra_line {
            f.superuser()
                .execute(
                    "INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) \
                 SELECT env,attempt_id,0,'stdout',$3 FROM polis_queue_attempts \
                 WHERE env=$1 AND job_id=$2::text::uuid",
                    &[&ENV, &job, &line],
                )
                .unwrap();
        }
        let cfg = f.config(&[
            ("DELPHI_SHADOW_BENCHMARK", "z464"),
            (NAMED, "z464"),
            (DAILY, "5"),
        ]);
        let mut s = Scheduler::new(&cfg).unwrap();
        s.cycle().unwrap();
        s.cycle().unwrap();
        let keys = names_requests(&f);
        assert_eq!(keys.len(), 1, "{word:?}, {extra_line:?}");
        assert!(keys[0].ends_with(":2"), "{keys:?}");
        let jobs = named_jobs(&f);
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].2["names_of"], source.as_str());
    }
}

/// Eligibility of previous-day asks by their call outcomes and final writer.
#[test]
fn every_naming_outcome_is_either_asked_again_or_held() {
    let f = Fixture::new();
    let cases: &[(Option<&str>, &str, bool)] = &[
        (Some("timeout"), "keywords", true),
        (Some("connect_error"), "keywords", true),
        (Some("http_408"), "keywords", true),
        (Some("http_429"), "keywords", true),
        (Some("http_500"), "keywords", true),
        (Some("http_503"), "keywords", true),
        (Some("http_529"), "keywords", true),
        (Some("no_key"), "keywords", true),
        (Some("no_credentials"), "keywords", true),
        (Some("no_region"), "keywords", true),
        (Some("no_price"), "keywords", true),
        (Some("http_401"), "keywords", true),
        (Some("http_403"), "keywords", true),
        (Some("too_large"), "keywords", false),
        (Some("over_run_cap"), "keywords", true),
        (Some("refused"), "keywords", true),
        (Some("truncated"), "keywords", true),
        (Some("bad_json"), "keywords", true),
        (Some("bad_cover"), "keywords", true),
        (Some("wrong_language"), "keywords", true),
        (Some("bad_length"), "keywords", true),
        (Some("repeated_names"), "keywords", true),
        (Some("http_400"), "keywords", true),
        (Some("http_404"), "keywords", true),
        (Some("http_413"), "keywords", true),
        (Some("http_5000"), "keywords", true),
        (Some("namer_failed"), "keywords", true),
        (Some("timeout_x"), "keywords", true),
        (None, "keywords", true),
        (Some("named"), "keywords", true),
        (Some("named"), "claude-sonnet-5-5", false),
    ];
    let mut zids = Vec::new();
    for (i, (word, topic, _)) in cases.iter().enumerate() {
        let zid = 600 + i as i32;
        f.conversation(zid, 3);
        let digest = format!("digest{zid}");
        let (source, _) = keyword_source(&f, zid, &digest);
        named_outcome_by(&f, zid, &source, &digest, topic, true, &namer(), *word);
        zids.push(zid);
    }
    let read = sources_by(&f, &zids, &namer());
    for ((word, _, again), s) in cases.iter().zip(&read) {
        assert_eq!(
            (s.named, s.asked),
            (!again, !again),
            "{word:?}: asked again on a later day: {again}"
        );
    }
}

/// A newer keyword run of the same comments (the same selection and
/// comment-set digests) as one this namer has already named is not named
/// again: no second record. A run of other comments is.
#[test]
fn a_conversation_already_named_for_the_same_comments_is_passed_over() {
    let f = Fixture::new();
    f.conversation(411, 3);
    let (first, _) = keyword_source(&f, 411, "digest411");
    stored_named_run(
        &f,
        ENV,
        411,
        &first,
        "digest411",
        500_000,
        "succeeded",
        (0, 1),
    );
    let (rerun, _) = keyword_source(&f, 411, "digest411");
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z411"),
        (NAMED, "z411"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    assert_eq!(named_jobs(&f).len(), 1, "no second record");
    let passed = kept_events(&f, "already_named");
    assert_eq!(passed.len(), 1, "said once: {passed:?}");
    assert_eq!(passed[0]["job_id"], rerun.as_str());
    assert_eq!(passed[0]["namer"], namer().as_str());

    let (changed, _) = keyword_source(&f, 411, "digest411b");
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_some());
    let named = named_jobs(&f);
    assert_eq!(named.len(), 2);
    assert_eq!(named[1].2["names_of"], changed.as_str());
}

/// A constructed finished keyword run of `zid` under the comment rule
/// `rule`, in the rule's scope, whose census was over the comment set `set`
/// (its digest) and kept `selected` of its 3 comments with text.
fn rule_keyword_source(
    f: &Fixture,
    zid: i32,
    rule: &str,
    set: &str,
    selected: i64,
) -> (String, Value) {
    let job = Uuid::new_v4();
    let config = serde_json::json!({
        "selection": rule, "result_scope": plan::rule_scope(rule),
        "result_backend": "postgres", "exclude_comment_selections": false,
        "shadow": {"schema": "delphi-shadow/2", "comment_set_sha256": set,
                   "comments": 3, "selection": rule, "selection_sha256": format!("{rule}-{set}"),
                   "selected": selected, "size_class": "small"}});
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective) \
         VALUES($1,$2,$3,'full_pipeline','queued','succeeded',$4)",
        &[&job, &ENV, &zid, &config],
    )
    .unwrap();
    tx.commit().unwrap();
    (job.to_string(), config)
}

/// A succeeded named run of `source` (its configuration `source_config`) by
/// the shadow's namer, as the scheduler admits it, admitted today with no
/// output manifest found (so it counts as named). Returns its job id.
fn stored_names_of(f: &Fixture, zid: i32, source: &str, source_config: &Value) -> String {
    let a = plan::names_admission(zid, source, source_config, &plan::shadow_naming()).unwrap();
    let mut config = a.config;
    config["result_scope"] = a.scope.into();
    let mut c = f.superuser();
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective) \
         VALUES($1,$2,$3,'full_pipeline','queued','succeeded',$4)",
        &[&a.job_id, &ENV, &zid, &config],
    )
    .unwrap();
    tx.commit().unwrap();
    a.job_id.to_string()
}

/// Two comment rules of one conversation that keep the same comments are
/// named once: the every-comment map of a conversation with nothing
/// moderated takes the names of its participant-shown map, said once, and
/// no named run is made for it. Where the sets differ (one comment
/// moderated out, so every comment keeps one more), each is named.
#[test]
fn identical_comment_sets_under_two_rules_are_named_once_and_differing_ones_each() {
    let f = Fixture::new();
    f.conversation(431, 3);
    f.conversation(432, 3);
    let (shown431, shown431_config) =
        rule_keyword_source(&f, 431, plan::SELECTION, &"a".repeat(64), 3);
    let named431 = stored_names_of(&f, 431, &shown431, &shown431_config);
    let (every431, _) = rule_keyword_source(&f, 431, plan::ALL_COMMENTS, &"a".repeat(64), 3);
    let (shown432, shown432_config) =
        rule_keyword_source(&f, 432, plan::SELECTION, &"b".repeat(64), 2);
    stored_names_of(&f, 432, &shown432, &shown432_config);
    let (every432, _) = rule_keyword_source(&f, 432, plan::ALL_COMMENTS, &"b".repeat(64), 3);
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z431 z432"),
        (NAMED, "z431 z432"),
        ("DELPHI_SHADOW_ALL_COMMENTS", "z431 z432"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    // Whatever the scheduler admits (a keyword run, the one named run) is
    // ended, so every step of the cycle is reached.
    for _ in 0..8 {
        s.cycle().unwrap();
        if let Some(flight) = s.state.in_flight.clone() {
            f.cancel(&flight.job_id);
            s.cycle().unwrap();
        }
    }
    let named = named_jobs(&f);
    assert_eq!(named.len(), 3, "the two stored and one new: {named:?}");
    assert_eq!(named[2].0, 432);
    assert_eq!(named[2].2["names_of"], every432.as_str());
    assert_eq!(named[2].2["selection"], plan::ALL_COMMENTS);
    assert!(
        named
            .iter()
            .all(|(_, _, c)| c["names_of"] != every431.as_str()),
        "431's every-comment map is not named again"
    );
    let shared = kept_events(&f, "names_shared");
    assert_eq!(shared.len(), 1, "said once: {shared:?}");
    assert_eq!(shared[0]["job_id"], every431.as_str());
    assert_eq!(shared[0]["selection"], plan::ALL_COMMENTS);
    assert_eq!(shared[0]["names_from"], named431.as_str());
    assert_eq!(shared[0]["names_from_selection"], plan::SELECTION);
    assert_eq!(shared[0]["namer"], namer().as_str());
}

/// A named run not yet ended is taken up from Postgres, by a scheduler that
/// forgot it or lost its state file: watched, not run beside, and no other
/// conversation is named until it ends.
#[test]
fn a_named_run_in_flight_is_taken_up_not_doubled() {
    let f = Fixture::new();
    f.conversation(421, 3);
    f.conversation(422, 3);
    keyword_source(&f, 421, "digest421");
    keyword_source(&f, 422, "digest422");
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z421 z422"),
        (NAMED, "z421 z422"),
        (DAILY, "5"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone().unwrap();
    assert_eq!(flight.zid, 421);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    for _ in 0..2 {
        let mut again = Scheduler::new(&cfg).unwrap();
        again.cycle().unwrap();
        let taken = again.state.in_flight.clone().unwrap();
        assert_eq!(taken.job_id, flight.job_id, "the same job, taken up");
        assert_eq!(taken.zid, 421);
        assert_eq!(named_jobs(&f).len(), 1, "nothing beside it");
        let up = kept_events(&f, "taken_up");
        assert_eq!(up.len(), 1);
        again.state.in_flight = None;
        again.state.save(&cfg.state_path).unwrap();
    }
    f.cancel(&flight.job_id);
    let mut again = Scheduler::new(&cfg).unwrap();
    again.cycle().unwrap();
    let next = again.state.in_flight.clone().unwrap();
    assert_eq!(next.zid, 422, "the next once it ended");
    assert_eq!(named_jobs(&f).len(), 2);
}

/// A code on the named list must be on the benchmark list: refused at start,
/// by position, without naming the code.
#[test]
fn a_named_code_off_the_benchmark_list_is_refused_at_start() {
    let f = Fixture::new();
    let m = f.environment(&[
        ("DELPHI_SHADOW_BENCHMARK", "2example00"),
        (NAMED, "2example00 2example01"),
        (DAILY, "5"),
    ]);
    let refused = match config::load(|k| m.get(k).cloned()) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("started"),
    };
    assert!(refused.contains(NAMED), "{refused}");
    assert!(!refused.contains("2example01"), "{refused}");
}

/// Admit, record and cancel the next run; the zid admitted (None: nothing).
fn next_admitted(f: &Fixture, s: &mut Scheduler<'_>) -> Option<i32> {
    s.cycle().unwrap();
    let flight = s.state.in_flight.clone()?;
    f.cancel(&flight.job_id);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    Some(flight.zid)
}

#[test]
fn the_benchmark_set_then_the_featured_set_then_the_current_set_whatever_their_activity() {
    use polis_queue_adapter::shadow::plan::Set;
    let f = Fixture::new();
    f.conversation(301, 30); // current (live), one participant
    f.quiet(302, 25, 3); // benchmark, listed second
    f.quiet(303, 40, 3); // benchmark, listed first, and open data
    f.open_data(303);
    f.quiet(304, 35, 500); // featured (open data)
    f.open_data(304);
    f.quiet(305, 50, 250); // featured, fewer participants
    f.open_data(305);
    f.quiet(306, 22, 900); // many participants, not open data: never run
    f.quiet(307, 3, 900); // featured but below the comment floor
    f.open_data(307);
    let cfg = f.config(&[
        ("DELPHI_SHADOW_BENCHMARK", "z303,c999unknown,z302,z303"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    let mut order = Vec::new();
    while let Some(zid) = next_admitted(&f, &mut s) {
        order.push(zid);
        assert!(order.len() <= 10, "{order:?}");
    }
    assert_eq!(order, [303, 302, 304, 305, 301]);
    assert_eq!(f.jobs().len(), 5);
    assert!(f.jobs().iter().all(|(env, ..)| env == ENV));
    // Each run record names its set: 303, open data too, is a benchmark.
    assert_eq!(
        f.sets(),
        [
            (303, "benchmark".into()),
            (302, "benchmark".into()),
            (304, "featured".into()),
            (305, "featured".into()),
            (301, "current".into()),
        ]
    );
    let t = &s.state.totals;
    assert_eq!(
        (
            t.benchmark_admitted,
            t.featured_admitted,
            t.current_admitted
        ),
        (2, 2, 1)
    );
    // Read once: the codes that exist in the list's order, the open-data
    // conversations most participants first (307 is listed, and too small to
    // run; 303 is listed, and runs as a benchmark).
    let roster = s.roster.clone().unwrap();
    let zids = |l: &[db::Live]| l.iter().map(|x| x.zid).collect::<Vec<_>>();
    assert_eq!(zids(&roster.benchmark), [303, 302]);
    assert_eq!(zids(&roster.featured), [307, 304, 305, 303]);

    // A benchmark conversation that changes after the roster was read is
    // seen at the next poll (through the live read) and goes first again.
    f.superuser()
        .execute(
            "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(302,0,302000,'one more generated comment',0,true)",
            &[],
        )
        .unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(302));
    assert_eq!(f.sets().last().unwrap().1, "benchmark");
    assert_eq!(next_admitted(&f, &mut s), None);

    // The open-data read is made once a UTC day: a conversation whose owner
    // opens its data now waits for the next day's read.
    f.open_data(306);
    assert_eq!(next_admitted(&f, &mut s), None);
    if let Some(r) = s.roster.as_mut() {
        r.day -= 1;
    }
    assert_eq!(next_admitted(&f, &mut s), Some(306));
    assert_eq!(f.sets().last().unwrap().1, "featured");
    assert_eq!(
        zids(&s.roster.as_ref().unwrap().featured),
        [306, 307, 304, 305, 303]
    );
    assert_eq!(s.state.totals.featured_admitted, 3);
    // Terminal and still to be measured: its bytes will be logged under its
    // set.
    assert_eq!(
        s.state
            .storage
            .pending
            .iter()
            .map(|p| p.set)
            .collect::<Vec<_>>(),
        [Some(Set::Featured)]
    );
}

#[test]
fn every_pause_reason_holds_admission() {
    let f = Fixture::new();
    f.conversation(301, 30);
    // The operator's pause file.
    let cfg = f.config(&[]);
    std::fs::write(&cfg.pause_file, b"").unwrap();
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert_eq!(s.paused, Some(plan::Pause::Operator));
    assert!(f.jobs().is_empty());
    std::fs::remove_file(&cfg.pause_file).unwrap();
    // A disk floor no filesystem meets.
    let cfg = f.config(&[("DELPHI_SHADOW_DISK_FREE_MIN_MB", "1099511627776")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert_eq!(s.paused, Some(plan::Pause::Disk));
    // The math engine trails the newest vote.
    f.superuser()
        .execute(
            "UPDATE math_main SET modified = now_as_millis() - 3600000",
            &[],
        )
        .unwrap();
    f.superuser()
        .execute("UPDATE votes SET created = now_as_millis()", &[])
        .unwrap();
    let cfg = f.config(&[]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert_eq!(s.paused, Some(plan::Pause::MathLag));
    assert!(f.jobs().is_empty());
    // Caught up again: it resumes and admits.
    f.superuser()
        .execute("UPDATE math_main SET modified = now_as_millis()", &[])
        .unwrap();
    s.cycle().unwrap();
    assert_eq!(s.paused, None);
    assert_eq!(f.jobs().len(), 1);
}

/// The participation path's statements, each under a 50 ms lock timeout, on
/// their own session: a comment, the conversation update votes and comments
/// cause, a vote (a pass), the next comment's candidate read and the
/// notification state. Returns the slowest.
fn participation(c: &mut Client, zid: i32, i: usize) -> Duration {
    c.batch_execute("SET lock_timeout = '50ms'").unwrap();
    let mut slowest = Duration::ZERO;
    let mut time = |c: &mut Client, sql: &str| {
        let start = Instant::now();
        c.batch_execute(sql)
            .unwrap_or_else(|e| panic!("participation statement waited or failed: {sql}: {e}"));
        slowest = slowest.max(start.elapsed());
    };
    time(
        c,
        &format!(
            "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES({zid},0,{},'participation comment {i}',0,true)",
            zid * 1000
        ),
    );
    time(
        c,
        &format!("UPDATE conversations SET modified = now_as_millis() WHERE zid = {zid}"),
    );
    time(
        c,
        &format!(
            "INSERT INTO votes(zid,pid,tid,vote,created) VALUES({zid},0,{},0,now_as_millis())",
            i % 20
        ),
    );
    time(
        c,
        &format!(
            "SELECT tid FROM comments WHERE zid={zid} AND active=true AND velocity>0 AND mod != {REJECTED_COMMENT_MOD} \
         AND tid NOT IN (SELECT tid FROM votes_latest_unique WHERE zid={zid} AND pid=0) ORDER BY created"
        ),
    );
    time(
        c,
        &format!(
            "UPDATE participants SET last_interaction = now_as_millis() WHERE zid = {zid} AND pid = 0"
        ),
    );
    slowest
}

#[test]
fn the_schedulers_sessions_never_make_a_vote_a_comment_or_the_next_comment_wait() {
    let f = Fixture::new();
    f.conversation(201, 30);
    // A benchmark and open data, so every cycle's roster reads find it.
    f.open_data(201);
    let cfg = f.config(&[("DELPHI_SHADOW_BENCHMARK", "z201")]);
    let mut part = f.superuser();

    // 1. The read session, held open across the participation statements: its
    // snapshot and ACCESS SHARE locks block none of them.
    let mut read = Client::connect(&cfg.read_dsn, NoTls).unwrap();
    let slow_read = db::read_only(&mut read, 30_000, |tx| {
        db::live(tx, 0)?;
        assert_eq!(db::benchmark(tx, &["z201".to_owned()])?.len(), 1);
        assert_eq!(db::featured(tx)?.len(), 1);
        db::comment_set(tx, 201)?;
        db::math_lag(tx, "python")?;
        let mut slowest = Duration::ZERO;
        for i in 0..5 {
            slowest = slowest.max(participation(&mut part, 201, i));
        }
        // And it writes nothing: the transaction is read only.
        let refused = tx.execute(
            "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(201,0,201000,'never',0,true)",
            &[],
        );
        let code = refused.unwrap_err().code().cloned();
        assert_eq!(
            code,
            Some(postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
        );
        Ok(slowest)
    });
    let slow_read = slow_read.unwrap();
    eprintln!("participation slowest while the read was open: {slow_read:?}");
    assert!(slow_read < Duration::from_secs(1));

    // 2. An admission held open (its FOR KEY SHARE on the conversation, the
    // scope lock and the job rows) across the same statements on the same
    // conversation.
    let mut queue = Client::connect(&cfg.queue_dsn, NoTls).unwrap();
    let mut tx = queue.transaction().unwrap();
    let census = db::CommentSet {
        digest: "ab".repeat(32),
        comments: 30,
        selection: plan::SELECTION,
        selection_digest: "ef".repeat(32),
        selected: 30,
    };
    let a = plan::admission(201, &census, Some(plan::Set::Current), None);
    let reply: Value = tx
        .query_one(
            "SELECT pd_writer_admit($1,$2,'delphi','delphi-shadow',$3,$4,$5::text::uuid,$6::text::uuid,\
             'delphi_full_pipeline',NULL,$7::text::jsonb,$8)",
            &[
                &ENV,
                &201i32,
                &a.key,
                &a.request_sha,
                &a.job_id.to_string(),
                &a.run_id.to_string(),
                &a.config.to_string(),
                &CODE,
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(reply["outcome"], "enqueued");
    let mut slowest = Duration::ZERO;
    for i in 5..10 {
        slowest = slowest.max(participation(&mut part, 201, i));
    }
    tx.commit().unwrap();
    f.cancel(reply["job_id"].as_str().unwrap());
    eprintln!("participation slowest while the admission was open: {slowest:?}");
    assert!(slowest < Duration::from_secs(1));

    // 3. Whole cycles, with the participation statements running beside them:
    // never more than one connection per login, none left open after. Counted
    // in this test's own database: the other tests' schedulers run beside it
    // on the same server, each in its own.
    let stop = Arc::new(AtomicBool::new(false));
    let most = Arc::new(AtomicUsize::new(0));
    let sampler = {
        let (stop, most, dsn) = (stop.clone(), most.clone(), url_for(&f.name, "postgres"));
        std::thread::spawn(move || {
            let mut c = Client::connect(&dsn, NoTls).unwrap();
            while !stop.load(Ordering::SeqCst) {
                let n: i64 = c
                    .query_one(
                        "SELECT count(*) FROM pg_stat_activity \
                         WHERE application_name = ANY($1) AND datname = current_database()",
                        &[&vec![db::READ_APPLICATION, db::QUEUE_APPLICATION]],
                    )
                    .unwrap()
                    .get(0);
                most.fetch_max(n as usize, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(2));
            }
        })
    };
    let mut s = Scheduler::new(&cfg).unwrap();
    s.state.in_flight = None;
    for i in 10..30 {
        // A new day's roster read in every cycle, beside the participation
        // statements.
        s.roster = None;
        s.cycle().unwrap();
        s.rest_until_ms = 0;
        if let Some(flight) = s.state.in_flight.clone() {
            f.cancel(&flight.job_id);
        }
        let took = participation(&mut part, 201, i);
        assert!(took < Duration::from_secs(1), "{took:?}");
    }
    stop.store(true, Ordering::SeqCst);
    sampler.join().unwrap();
    let most = most.load(Ordering::SeqCst);
    eprintln!("scheduler connections at once, at most: {most}");
    assert!(
        most <= 1,
        "one connection at a time, opened per call: {most}"
    );
    let open: i64 = f
        .superuser()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity \
                         WHERE application_name = ANY($1) AND datname = current_database()",
            &[&vec![db::READ_APPLICATION, db::QUEUE_APPLICATION]],
        )
        .unwrap()
        .get(0);
    assert_eq!(open, 0, "no connection is kept between calls");
}

#[test]
fn a_twin_is_admitted_on_the_same_set_and_named_in_its_record_or_dropped() {
    use polis_queue_adapter::shadow::state::PendingTwin;
    let f = Fixture::new();
    f.conversation(401, 30);
    f.conversation(402, 30);
    let cfg = f.config(&[("DELPHI_SHADOW_TWIN_EVERY", "1")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = s.state.in_flight.clone().unwrap();
    assert_eq!(first.zid, 401);
    assert_eq!(first.set, Some(plan::Set::Current));
    f.cancel(&first.job_id);
    s.cycle().unwrap();
    // As if the first run had succeeded and kept its clustering.
    s.state.pending_twin = Some(PendingTwin {
        zid: 401,
        first_job_id: first.job_id.clone(),
        digest: first.digest.clone(),
        comments: first.comments,
        assignments: [(0, vec![0])].into_iter().collect(),
        twin_job_id: None,
        set: first.set,
    });
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let twin = s.state.in_flight.clone().unwrap();
    assert_eq!(twin.zid, 401, "the twin goes before any new set");
    assert_eq!(twin.twin_of.as_deref(), Some(first.job_id.as_str()));
    assert_eq!(twin.digest, first.digest);
    let record: Value = f
        .superuser()
        .query_one(
            "SELECT pd_run_record($1,$2::text::uuid)",
            &[&ENV, &twin.job_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        record["config_effective"]["shadow"]["twin_of"],
        first.job_id.as_str()
    );
    // The flight's digest is the selection's, which keys it; the census
    // digest of every comment is beside it.
    assert_eq!(
        record["config_effective"]["shadow"]["selection_sha256"],
        first.digest.as_str()
    );
    assert_eq!(
        record["config_effective"]["shadow"]["comment_set_sha256"],
        first.comment_set_sha256.as_deref().unwrap()
    );
    // A twin carries its first run's set, in its record and its flight.
    assert_eq!(record["config_effective"]["shadow"]["set"], "current");
    assert_eq!(twin.set, first.set);
    assert_eq!(
        s.state
            .pending_twin
            .as_ref()
            .unwrap()
            .twin_job_id
            .as_deref(),
        Some(twin.job_id.as_str())
    );
    // A twin whose set changed before its admission is dropped.
    f.cancel(&twin.job_id);
    s.cycle().unwrap();
    assert!(
        s.state.pending_twin.is_none(),
        "a cancelled twin compares nothing"
    );
    s.state.pending_twin = Some(PendingTwin {
        zid: 401,
        first_job_id: first.job_id.clone(),
        digest: "0".repeat(64),
        comments: first.comments,
        assignments: Default::default(),
        twin_job_id: None,
        set: first.set,
    });
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.pending_twin.is_none());
    let next = s.state.in_flight.clone().unwrap();
    assert_eq!((next.zid, next.twin_of), (402, None));
}

#[test]
fn a_twin_pending_across_a_deploy_is_dropped() {
    use polis_queue_adapter::shadow::state::PendingTwin;
    let f = Fixture::new();
    f.conversation(501, 30);
    let cfg = f.config(&[("DELPHI_SHADOW_TWIN_EVERY", "1")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = s.state.in_flight.clone().unwrap();
    f.cancel(&first.job_id);
    s.cycle().unwrap();
    // As if the first run had succeeded; then a deploy: the scheduler starts
    // again from its state file under the new source commit.
    s.state.pending_twin = Some(PendingTwin {
        zid: 501,
        first_job_id: first.job_id.clone(),
        digest: first.digest.clone(),
        comments: first.comments,
        assignments: [(0, vec![0])].into_iter().collect(),
        twin_job_id: None,
        set: first.set,
    });
    s.rest_until_ms = 0;
    s.state.save(&cfg.state_path).unwrap();
    let deployed = f.config(&[
        ("DELPHI_SHADOW_TWIN_EVERY", "1"),
        (
            "DELPHI_SHADOW_CODE_VERSION",
            "fedcba9876543210fedcba9876543210fedcba98",
        ),
    ]);
    let mut again = Scheduler::new(&deployed).unwrap();
    again.cycle().unwrap();
    assert!(
        again.state.pending_twin.is_none(),
        "a twin of another build is dropped"
    );
    assert!(
        f.jobs()
            .iter()
            .all(|(_, _, _, config)| config["shadow"]["twin_of"].is_null()),
        "no twin was admitted across the deploy"
    );
}

// ---- The storage budget -----------------------------------------------------

/// The four tables a run's rows land in, with their TOAST tables and indexes.
const STORED: [&str; 4] = [
    "delphi_result_rows",
    "delphi_result_families",
    "delphi_comment_embeddings",
    "polis_queue_logs",
];

fn stored_bytes(c: &mut Client) -> [i64; 4] {
    STORED.map(|t| {
        c.query_one(&format!("SELECT pg_total_relation_size('public.{t}')"), &[])
            .unwrap()
            .get::<_, i64>(0)
    })
}

/// What one Delphi run leaves in the four tables, written directly by the
/// superuser with triggers and foreign keys off (`session_replication_role`),
/// at the shapes the pipeline writes: DynamoDB-typed rows of a few hundred
/// bytes to about 1.5 KB, families as one large wire text each, one
/// 384-float embedding per comment and the child's log lines. Two attempts
/// (a retry), each its own batch. The job's row in `delphi_jobs` names its
/// comments, as an admission's configuration does. Returns the job id.
fn stored_run(c: &mut Client, env: &str, zid: i32, comments: i32, rows: i32) -> String {
    let job = Uuid::new_v4();
    let attempts = [Uuid::new_v4(), Uuid::new_v4()];
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role = replica")
        .unwrap();
    tx.execute(
        "INSERT INTO delphi_jobs(job_id,env,zid,kind,origin,status,config_effective) \
         VALUES($1,$2,$3,'full_pipeline','queued','succeeded', \
                jsonb_build_object('shadow', jsonb_build_object('comments', $4::int)))",
        &[&job, &env, &zid, &comments],
    )
    .unwrap();
    for (epoch, attempt) in attempts.iter().enumerate() {
        tx.execute(
            "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome) \
             VALUES($1,$2,$3,$4,$5,'succeeded')",
            &[&env, attempt, &job, &Uuid::new_v4(), &(epoch as i64 + 1)],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO delphi_result_rows(env,batch_id,family,item_key,ordinal,item) \
             SELECT $1::text, $2::uuid, 'Delphi_UMAPGraph', \
                    jsonb_build_object('edge_id', jsonb_build_object('S', g::text || '-' || $2::uuid::text)), g, \
                    jsonb_build_object('conversation_id', jsonb_build_object('S', $3::int::text), \
                      'edge_id', jsonb_build_object('S', g::text), \
                      'weight', jsonb_build_object('N', (g * 0.6180339887)::text), \
                      'text', jsonb_build_object('S', repeat(md5(g::text), 1 + g % 40))) \
             FROM generate_series(1, $4::int) g",
            &[&env, attempt, &zid, &rows],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO delphi_result_families(env,batch_id,family,codec_wire,content_sha,row_count) \
             SELECT $1::text, $2::uuid, f, w, encode(sha256(convert_to(w,'UTF8')),'hex'), $3::int FROM ( \
               SELECT f, string_agg('{\"comment_id\":{\"N\":\"' || g || '\"},\"layer0_cluster_id\":{\"N\":\"' \
                 || (g % 17) || '\"},\"umap_x\":{\"N\":\"' || md5(f || g) || '\"}}', ',') AS w \
               FROM unnest(ARRAY['Delphi_UMAPGraph','Delphi_CommentHierarchicalClusterAssignments', \
                                 'Delphi_CommentClustersFeatures','Delphi_CommentClustersStructureKeywords']) f, \
                    generate_series(1, $3::int) g GROUP BY f) s",
            &[&env, attempt, &rows],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO delphi_comment_embeddings(env,zid,model_id,tid,text_sha,embedding,batch_id) \
             SELECT $1::text, $2::int, 1, t + $4::int * $5::int, sha256(convert_to('comment ' || t, 'UTF8')), \
                    (SELECT array_agg((((i * 31 + t) % 997) / 997.0)::real) FROM generate_series(1, 384) i), $3::uuid \
             FROM generate_series(0, $4::int - 1) t",
            &[&env, &zid, attempt, &comments, &(epoch as i32)],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) \
             SELECT $1::text, $2::uuid, g, 'stdout', 'delphi_step/1 ' || repeat(md5(g::text), 1 + g % 6) \
             FROM generate_series(0, $3::int - 1) g",
            &[&env, attempt, &(rows / 2)],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    job.to_string()
}

#[test]
fn a_runs_bytes_are_what_the_tables_grew_by_read_by_index_ranges_alone() {
    use polis_queue_adapter::shadow::storage;
    let f = Fixture::new();
    f.conversation(601, 25);
    f.conversation(602, 25);
    let mut c = f.superuser();
    // Rows of other runs, of the shadow env and of a served env, first: a
    // run's measure counts its own rows only.
    let other = stored_run(&mut c, ENV, 602, 300, 2000);
    stored_run(&mut c, "import-example-1", 601, 300, 2000);
    // And a small run, whose share of each table is what a run's is in
    // production: a sliver.
    let small = stored_run(&mut c, ENV, 603, 40, 100);
    let before = stored_bytes(&mut c);
    let job = stored_run(&mut c, ENV, 601, 1000, 6000);
    let after = stored_bytes(&mut c);
    let by_table: Vec<i64> = after.iter().zip(before).map(|(a, b)| a - b).collect();
    let grew: i64 = by_table.iter().sum();
    let measured =
        db::read_only(&mut c, 30_000, |tx| storage::measure(tx, ENV, &job, 601)).unwrap();
    assert_eq!(measured.attempts, 2);
    assert_eq!(measured.result_rows, 12_000);
    assert_eq!(measured.families, 8);
    assert_eq!(measured.embeddings, 2000);
    assert_eq!(measured.log_lines, 6000);
    // The indexes the measure charges are the ones the migrations create.
    let mut indexes: Vec<(String, String)> = c
        .query(
            "SELECT tablename, indexname FROM pg_indexes WHERE schemaname = 'public' \
             AND tablename = ANY($1) ORDER BY 1, 2",
            &[&STORED.to_vec()],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut modelled: Vec<(String, String)> = storage::INDEXES
        .iter()
        .map(|(t, i)| ((*t).to_owned(), (*i).to_owned()))
        .collect();
    indexes.sort();
    modelled.sort();
    assert_eq!(indexes, modelled, "an index the measure does not charge");
    let ratio = measured.stored() as f64 / grew as f64;
    println!(
        "storage measure: measured {} bytes, the four tables grew {grew} bytes ({STORED:?}: {by_table:?}), ratio {ratio:.3}; {measured:?}",
        measured.stored()
    );
    assert!(
        (0.9..=1.2).contains(&ratio),
        "the measure must be within 10% under to 20% over the tables' growth: {ratio:.3}"
    );
    // The other shadow run measures as its own.
    let o = db::read_only(&mut c, 30_000, |tx| storage::measure(tx, ENV, &other, 602)).unwrap();
    assert_eq!((o.result_rows, o.embeddings), (4000, 600));
    // A job with no attempt (refused, cancelled while queued) stored nothing.
    let none = db::read_only(&mut c, 30_000, |tx| {
        storage::measure(tx, ENV, &Uuid::new_v4().to_string(), 601)
    })
    .unwrap();
    assert_eq!(none.stored(), 0);

    // Many more runs, as production's tables hold: 400 batches of a few rows
    // each, so one run is the sliver of each table it is there.
    let mut tx = c.transaction().unwrap();
    tx.batch_execute(
        "SET LOCAL session_replication_role = replica; \
         CREATE TEMP TABLE other_batches ON COMMIT DROP AS \
           SELECT gen_random_uuid() AS b FROM generate_series(1, 400); \
         INSERT INTO delphi_result_rows(env,batch_id,family,item_key,ordinal,item) \
           SELECT 'shadow-delphi-1', b, 'Delphi_UMAPGraph', jsonb_build_object('k', g), g, \
                  jsonb_build_object('v', repeat('x', 200)) \
           FROM other_batches, generate_series(1, 40) g; \
         INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) \
           SELECT 'shadow-delphi-1', b, g, 'stdout', repeat('y', 100) \
           FROM other_batches, generate_series(0, 19) g; \
         INSERT INTO delphi_result_families(env,batch_id,family,codec_wire,content_sha,row_count) \
           SELECT 'shadow-delphi-1', b, 'Delphi_UMAPGraph', 'w', encode(sha256(convert_to('w','UTF8')),'hex'), 40 \
           FROM other_batches",
    )
    .unwrap();
    tx.commit().unwrap();
    // Cheap: every read is an index range on the run's own keys. With the
    // planner's statistics current, the small run's rows are read by index
    // in the three tables that are large here (result rows, embeddings, log
    // lines; families and attempts are a few pages, which the planner reads
    // whole); and no read needs a scan: with scans priced out, every one,
    // families' and attempts' too, is an index range.
    c.batch_execute(
        "ANALYZE delphi_result_rows, delphi_result_families, delphi_comment_embeddings, \
         polis_queue_logs, polis_queue_attempts",
    )
    .unwrap();
    fn plan_of(c: &mut impl postgres::GenericClient, job: &str, zid: i32) -> Vec<(String, String)> {
        fn walk(node: &Value, out: &mut Vec<(String, String)>) {
            if let (Some(kind), Some(rel)) = (
                node.get("Node Type").and_then(Value::as_str),
                node.get("Relation Name").and_then(Value::as_str),
            ) {
                out.push((kind.to_owned(), rel.to_owned()));
            }
            for child in node
                .get("Plans")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                walk(child, out);
            }
        }
        let plan: Value = c
            .query_one(
                &format!("EXPLAIN (FORMAT JSON) {}", storage::measure_sql()),
                &[&ENV, &job, &zid],
            )
            .unwrap()
            .get(0);
        let mut seen = Vec::new();
        walk(&plan[0]["Plan"], &mut seen);
        seen
    }
    fn by_index(seen: &[(String, String)], table: &str) -> bool {
        let of: Vec<_> = seen.iter().filter(|(_, rel)| rel == table).collect();
        !of.is_empty()
            && of
                .iter()
                .all(|(kind, _)| kind.contains("Index") || kind == "Bitmap Heap Scan")
    }
    let natural = plan_of(&mut c, &small, 603);
    println!("storage measure plan: {natural:?}");
    for table in [
        "delphi_result_rows",
        "delphi_comment_embeddings",
        "polis_queue_logs",
    ] {
        assert!(by_index(&natural, table), "{table} is scanned: {natural:?}");
    }
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL enable_seqscan = off").unwrap();
    let priced = plan_of(&mut tx, &small, 603);
    tx.rollback().unwrap();
    for table in STORED.iter().chain(["polis_queue_attempts"].iter()) {
        assert!(by_index(&priced, table), "{table} needs a scan: {priced:?}");
    }
}

#[test]
fn the_storage_budget_and_a_set_daily_limit_hold_admission_from_the_databases_own_bytes() {
    use polis_queue_adapter::shadow::storage::MIB;
    let f = Fixture::new();
    f.conversation(701, 30);
    f.conversation(702, 25);
    // A shadow run already stored, about 20 MB, before this scheduler (a new
    // state file: the first start, or a lost volume).
    let mut c = f.superuser();
    stored_run(&mut c, "shadow-twin-1", 702, 1000, 6000);
    let cfg = f.config(&[
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "8"),
        ("DELPHI_SHADOW_LIVE_RESERVE_MB", "0"),
        ("DELPHI_SHADOW_STORAGE_DAILY_MB", "8"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    // Listed from the database and measured: every shadow env counts.
    assert!(s.state.storage.reconciled);
    assert_eq!(s.state.storage.jobs, 1);
    assert!(s.state.storage.pending.is_empty());
    assert_eq!(s.state.storage.jobs, 1);
    assert_eq!(s.state.storage.comment_runs, 1000);
    let stored = s.state.storage.bytes;
    assert!(stored > 8 * MIB, "{stored}");
    assert_eq!(s.paused, Some(plan::Pause::StorageBudget));
    assert!(
        f.jobs().iter().all(|(env, ..)| env != ENV),
        "nothing admitted past the budget"
    );
    // Its state file keeps the count: a restart does not list or measure again.
    s.state.save(&cfg.state_path).unwrap();
    let mut again = Scheduler::new(&cfg).unwrap();
    again.cycle().unwrap();
    assert_eq!(again.state.storage.bytes, stored);
    assert_eq!(again.paused, Some(plan::Pause::StorageBudget));

    // A larger budget, but a daily limit is set and today's bytes reached it:
    // still nothing.
    let cfg = f.config(&[
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "1024"),
        ("DELPHI_SHADOW_STORAGE_DAILY_MB", "8"),
    ]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert!(s.state.storage.day_bytes > 8 * MIB);
    assert_eq!(s.paused, Some(plan::Pause::StorageDaily));
    assert!(f.jobs().iter().all(|(env, ..)| env != ENV));

    // The same day's bytes with the daily limit left at its default, none
    // (and with 0, which says the same): room for the next run's estimate in
    // the total (25 comments at the measured bytes a comment), so admitted;
    // then its own bytes are read once it is terminal, before anything more
    // is admitted.
    let zero = f.config(&[
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "1024"),
        ("DELPHI_SHADOW_STORAGE_DAILY_MB", "0"),
    ]);
    let cfg = f.config(&[("DELPHI_SHADOW_STORAGE_BUDGET_MB", "1024")]);
    assert_eq!(
        (cfg.storage_daily_bytes, zero.storage_daily_bytes),
        (None, None)
    );
    let mut s = Scheduler::new(&cfg).unwrap();
    assert!(
        s.state.storage.day_bytes > 8 * MIB,
        "today holds what a set limit refused"
    );
    s.cycle().unwrap();
    assert_eq!(s.paused, None, "no daily limit by default");
    let flight = s.state.in_flight.clone().unwrap();
    assert_eq!(flight.zid, 702);
    f.cancel(&flight.job_id);
    s.cycle().unwrap();
    assert_eq!(s.state.storage.pending.len(), 1, "terminal, to be measured");
    assert_eq!(s.state.storage.pending[0].set, Some(plan::Set::Current));
    // Listed again from the database (a lost state file), it keeps its set,
    // read from its run record; the run admitted before runs named one has
    // none.
    let listed = db::read_only(&mut f.superuser(), 30_000, |tx| {
        polis_queue_adapter::shadow::storage::shadow_jobs(tx)
    })
    .unwrap();
    assert_eq!(
        listed.iter().map(|p| p.set).collect::<Vec<_>>(),
        [None, Some(plan::Set::Current)]
    );
    s.cycle().unwrap();
    assert!(s.state.storage.pending.is_empty());
    assert_eq!(s.state.storage.jobs, 2);
}

#[test]
fn the_live_reserve_stops_the_benchmark_and_featured_sets_while_current_runs_go_on_to_the_total() {
    use polis_queue_adapter::shadow::storage::MIB;
    let f = Fixture::new();
    f.quiet(801, 25, 3); // benchmark
    f.quiet(802, 30, 3); // featured (open data)
    f.open_data(802);
    f.conversation(803, 30); // current
    f.conversation(804, 35); // current
    // A shadow run already stored, about 20 MB (more than 8 MiB).
    let mut c = f.superuser();
    stored_run(&mut c, "shadow-twin-1", 804, 1000, 6000);
    let sources = [("DELPHI_SHADOW_BENCHMARK", "z801")];
    // With the budget less the reserve (4 MiB) already passed, the benchmark
    // and featured sets wait and the current set runs, smallest first,
    // against the whole budget (1 GiB).
    let mut extra = sources.to_vec();
    extra.extend([
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "1024"),
        ("DELPHI_SHADOW_LIVE_RESERVE_MB", "1020"),
    ]);
    let cfg = f.config(&extra);
    assert_eq!(cfg.storage_live_reserve_bytes, 1020 * MIB);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(803));
    assert!(s.state.storage.bytes > 4 * MIB);
    assert_eq!(next_admitted(&f, &mut s), Some(804));
    // Nothing current is left to run: the benchmark and featured sets still
    // wait, on the reserve.
    assert_eq!(next_admitted(&f, &mut s), None);
    assert_eq!(s.paused, Some(plan::Pause::StorageReserve));
    let t = &s.state.totals;
    assert_eq!(
        (
            t.benchmark_admitted,
            t.featured_admitted,
            t.current_admitted
        ),
        (0, 0, 2)
    );
    let shadow_zids = || -> Vec<i32> {
        f.jobs()
            .iter()
            .filter(|(env, ..)| env == ENV)
            .map(|(_, zid, ..)| *zid)
            .collect()
    };
    assert_eq!(shadow_zids(), [803, 804]);

    // Current runs stop at the total: with the stored bytes past the whole
    // budget (8 MiB, 4 of it kept for live), nothing runs, and the pause
    // names the budget, not the reserve.
    f.superuser()
        .execute(
            "INSERT INTO comments(zid,pid,uid,txt,mod,active) VALUES(803,0,803000,'one more generated comment',0,true)",
            &[],
        )
        .unwrap();
    let mut extra = sources.to_vec();
    extra.extend([
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "8"),
        ("DELPHI_SHADOW_LIVE_RESERVE_MB", "4"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let cfg = f.config(&extra);
    s.state.save(&cfg.state_path).unwrap();
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), None);
    assert_eq!(s.paused, Some(plan::Pause::StorageBudget));
    assert_eq!(shadow_zids(), [803, 804]);

    // And with room in the budget less the reserve (512 MiB of 1 GiB), the
    // benchmark set goes first again, then the featured one.
    let mut extra = sources.to_vec();
    extra.extend([
        ("DELPHI_SHADOW_STORAGE_BUDGET_MB", "1024"),
        ("DELPHI_SHADOW_LIVE_RESERVE_MB", "512"),
        ("DELPHI_SHADOW_RERUN_AFTER_SECONDS", "0"),
    ]);
    let cfg = f.config(&extra);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(801));
    assert_eq!(next_admitted(&f, &mut s), Some(802));
    assert_eq!(
        f.sets(),
        [
            (803, "current".into()),
            (804, "current".into()),
            (801, "benchmark".into()),
            (802, "featured".into()),
        ]
    );
}

#[test]
fn graph_snapshot_keeps_moderation_and_active_status_and_refuses_oversize() {
    use polis_queue_adapter::shadow::graph;
    let f = Fixture::new();
    f.conversation(901, 6);
    let mut c = f.superuser();
    c.execute(
        "UPDATE comments SET mod=$2,active=false WHERE zid=$1 AND tid=0",
        &[&901_i32, &REJECTED_COMMENT_MOD],
    )
    .unwrap();
    let cfg = f.config(&[]);
    let db = db::Db::new(&cfg);
    let s = graph::snapshot(&db, 901).unwrap();
    assert_eq!(s.ids.len(), 6);
    assert!(s.ids.contains(&0));
    f.conversation(902, 2001);
    assert!(graph::snapshot(&db, 902).is_err());
    for zid in [901_i32, 902] {
        let rid: i64 = c
            .query_one(
                "INSERT INTO reports(zid,report_id) VALUES($1,$1::integer::text) RETURNING rid",
                &[&zid],
            )
            .unwrap()
            .get(0);
        // The same tid in another conversation must not remove this one's row.
        let tid = if zid == 901 { 1_i32 } else { 2_i32 };
        c.execute(
            "INSERT INTO report_comment_selections(zid,rid,tid,selection) VALUES($1,$2,$3,$4)",
            &[&zid, &rid, &tid, &(-1_i16)],
        )
        .unwrap();
    }
    let snapshot = graph::snapshot(&db, 901).unwrap();
    assert_eq!(snapshot.ids, vec![0, 2, 3, 4, 5]);
    let list = graph::listed(&db, &["z901".into()]).unwrap();
    assert_eq!(list[0].comments, snapshot.ids.len() as i64);
    assert_eq!(graph::snapshot(&db, 902).unwrap().ids.len(), 2000);
    c.execute(
        "UPDATE comments SET txt=E' \n\t' WHERE zid=901 AND tid=0",
        &[],
    )
    .unwrap();
    assert!(graph::snapshot(&db, 901).is_err());
    assert_eq!(graph::listed(&db, &["z901".into()]).unwrap()[0].comments, 5);
}

#[test]
fn graph_recovery_cancels_overdue_nodes_without_rewriting_terminal_results() {
    use polis_queue_adapter::shadow::graph;
    let f = Fixture::new();
    let mut cfg = f.config(&[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z911,z912")]);
    cfg.job_deadline = Duration::ZERO;
    let env = cfg.graph.as_ref().unwrap().env.clone();
    for zid in [911, 912] {
        f.conversation(zid, 20);
        let snapshot = graph::snapshot(&db::Db::new(&cfg), zid).unwrap();
        let mut admin = f.superuser();
        let data = serde_json::json!({"texts": snapshot.texts}).to_string();
        let sha: String = admin
            .query_one("SELECT public.pd_graph_hash($1::text::jsonb)", &[&data])
            .unwrap()
            .get(0);
        let mut spec = graph::spec(&snapshot, &sha, &serde_json::json!({"code": CODE,"runtime":"fixture-runtime","model_sha256":"a".repeat(64),"adapter_sha256":"b".repeat(64)})).unwrap();
        // The code-only test uses the existing catalog, without the separately
        // reviewed model admission migration or loading any numerical model.
        spec["nodes"][0]["declared"]["model"] = "sentence-transformers/all-MiniLM-L6-v2".into();
        spec["nodes"][3]["declared"]["model"] = "local-narrative-fixture/1".into();
        for n in spec["nodes"].as_array_mut().unwrap() {
            n["declared"]["config"]["shadow"]["expected_generation"] = 0.into();
        }
        let mut queue = Client::connect(&cfg.queue_dsn, NoTls).unwrap();
        let mut tx = queue.transaction().unwrap();
        let admitted: Value = tx
            .query_one(
                "SELECT pd_graph_admit($1,$2,$3,'fixture',$4::text::jsonb)",
                &[&env, &zid, &graph::scope(zid), &spec.to_string()],
            )
            .unwrap()
            .get(0);
        assert_eq!(admitted["outcome"], "enqueued");
        // The graph's held KEY SHARE and private scope locks do not block
        // the same participation statements tested for the full pipeline.
        assert!(participation(&mut admin, zid, 1) < Duration::from_secs(1));
        tx.commit().unwrap();
        let mut scheduler = Scheduler::new(&cfg).unwrap();
        let flight = scheduler.state.graph_flight.clone().unwrap();
        assert_eq!(flight.zid, zid);
        assert_eq!(flight.nodes.len(), 4);
        scheduler
            .state
            .graph_flight
            .as_mut()
            .unwrap()
            .admitted_at_ms -= 1000;
        scheduler.cycle().unwrap();
        scheduler.cycle().unwrap();
        assert!(scheduler.state.graph_flight.is_none());
        assert_eq!(scheduler.state.totals.failed, 1);
        assert!(scheduler.state.storage.bytes > 0);
        for node in flight.nodes {
            let before: Value = admin.query_one("SELECT to_jsonb(q) FROM polis_queue_jobs q WHERE env=$1 AND job_id=$2::text::uuid", &[&env,&node.job_id]).unwrap().get(0);
            let version = before["mgmt_version"].as_i64().unwrap();
            let reply: Value = queue
                .query_one(
                    "SELECT pq_cancel($1,$2::text::uuid,$3)",
                    &[&env, &node.job_id, &version],
                )
                .unwrap()
                .get(0);
            assert_eq!(reply["outcome"], "terminal");
            let after: Value = admin.query_one("SELECT to_jsonb(q) FROM polis_queue_jobs q WHERE env=$1 AND job_id=$2::text::uuid", &[&env,&node.job_id]).unwrap().get(0);
            assert_eq!(before, after);
        }
        assert_ne!(graph::scope(911), graph::scope(912));
    }
}

/// Stub local-file provenance only; scheduler SQL and queue contracts are real.
fn graph_config(f: &Fixture, extra: &[(&str, &str)]) -> config::Config {
    let model = polis_queue_adapter::shadow::graph::default_model().unwrap();
    let mut cfg = f.config(extra);
    let scripts = f.dir.join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let mut p = serde_json::json!({"model":model,"code":CODE,"runtime":"fixture-runtime","adapter_sha256":"a".repeat(64),"model_sha256":"b".repeat(64)});
    p["implementations"] = serde_json::json!(polis_queue_adapter::job_graph_contract::registry().unwrap().iter().map(|row|
        serde_json::json!({"step":row.step,"model":row.model,"adapter_sha256":"a".repeat(64)})).collect::<Vec<_>>());
    std::fs::write(
        scripts.join("graph_provenance.py"),
        format!("import json\nprint(json.dumps({}))\n", p),
    )
    .unwrap();
    let g = cfg.graph.as_mut().unwrap();
    g.app = f.dir.clone();
    g.python = std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    cfg
}

fn graph_catalog(f: &Fixture) {
    // A disposable database simulates the separately installed model catalog.
    // No migration, table, role, or production configuration is changed here.
    let mut c = f.superuser();
    let sql:String=c.query_one("SELECT pg_get_functiondef('pd_graph_admit(text,integer,text,text,jsonb,uuid)'::regprocedure)",&[]).unwrap().get(0);
    let sql = sql
        .replace(
            "'sentence-transformers/all-MiniLM-L6-v2'",
            &format!(
                "'sentence-transformers/all-MiniLM-L6-v2','{}'",
                polis_queue_adapter::shadow::graph::default_model().unwrap()
            ),
        )
        .replace(
            "'local-narrative-fixture/1'",
            "'local-narrative-fixture/1','delphi-keyword-labels/1'",
        );
    c.batch_execute(&sql).unwrap();
}

/// Make the disposable database's admission function refuse every graph,
/// with the error it gives a model it does not admit, whichever models the
/// installed function admits. Returns the function as it was, to restore it.
fn graph_catalog_refuses(f: &Fixture) -> String {
    let mut c = f.superuser();
    let sql:String=c.query_one("SELECT pg_get_functiondef('pd_graph_admit(text,integer,text,text,jsonb,uuid)'::regprocedure)",&[]).unwrap().get(0);
    let head = &sql[..sql.find("AS $function$").unwrap()];
    c.batch_execute(&format!(
        "{head}AS $function$BEGIN RAISE EXCEPTION 'invalid stage contract (incremental not supported)'; END$function$"
    ))
    .unwrap();
    sql
}

#[test]
fn graph_refusals_and_errors_allow_benchmark_admission_and_are_remembered() {
    let f = Fixture::new();
    f.quiet(921, 2001, 1);
    f.quiet(922, 25, 1);
    f.quiet(923, 25, 1);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z921"),
            ("DELPHI_SHADOW_BENCHMARK", "z922,z923"),
        ],
    );
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(922));
    assert_eq!(s.state.graph_observed[&921].comments, 2001);
    let remembered = s.state.graph_observed.clone();
    s.state.save(&cfg.state_path).unwrap();
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(923));
    assert_eq!(s.state.graph_observed, remembered);
    // The admission function's invalid-stage-contract error must also fall
    // through, with the graph retry backed off.
    let original = graph_catalog_refuses(&f);
    f.quiet(924, 25, 1);
    f.quiet(925, 25, 1);
    f.quiet(926, 25, 1);
    f.quiet(927, 25, 1);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z924"),
            ("DELPHI_SHADOW_BENCHMARK", "z925"),
        ],
    );
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(925));
    // A failed provenance helper is an admission error too. With no backoff,
    // the first cycle caches the helper's value and is refused by the
    // function. The function then admits the graph and the helper is
    // removed: the changed directory makes the retry call the helper, and its
    // failure alone keeps the graph out while the next benchmark runs.
    let mut cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z924"),
            ("DELPHI_SHADOW_BENCHMARK", "z926,z927"),
        ],
    );
    cfg.roster_retry = Duration::ZERO;
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(926));
    f.superuser().batch_execute(&original).unwrap();
    graph_catalog(&f);
    std::fs::remove_file(f.dir.join("scripts/graph_provenance.py")).unwrap();
    assert_eq!(next_admitted(&f, &mut s), Some(927));
    assert!(s.state.graph_flight.is_none());
}

#[test]
fn graph_snapshot_and_serialized_bounds_are_conversation_refusals() {
    for (count, text) in [
        (25, " \n\t".to_owned()),
        (1500, "x".repeat(200)),
        (1000, "x".repeat(250)),
    ] {
        let f = Fixture::new();
        f.quiet(931, count, 1);
        f.quiet(932, 25, 1);
        if text.trim().is_empty() {
            f.superuser()
                .execute(
                    "UPDATE comments SET txt=$1 WHERE zid=931 AND tid=0",
                    &[&text],
                )
                .unwrap();
        } else {
            f.superuser()
                .execute(
                    "UPDATE comments SET txt=$1 || tid::text WHERE zid=931",
                    &[&text],
                )
                .unwrap();
        }
        let cfg = graph_config(
            &f,
            &[
                ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z931"),
                ("DELPHI_SHADOW_BENCHMARK", "z932"),
            ],
        );
        if count == 1000 {
            use polis_queue_adapter::shadow::graph;
            let snapshot = graph::snapshot(&db::Db::new(&cfg), 931).unwrap();
            let p = serde_json::json!({"code":CODE,"runtime":"fixture-runtime","adapter_sha256":"a".repeat(64),"model_sha256":"b".repeat(64)});
            let spec = graph::spec(&snapshot, &"e".repeat(64), &p)
                .unwrap()
                .to_string();
            assert!(spec.len() <= 1_048_576, "compact JSON fits");
            let sql_bytes: i32 = f
                .superuser()
                .query_one("SELECT octet_length(($1::text::jsonb)::text)", &[&spec])
                .unwrap()
                .get(0);
            assert!(
                sql_bytes > 1_048_576,
                "jsonb representation exceeds the bound"
            );
        }
        let mut s = Scheduler::new(&cfg).unwrap();
        assert_eq!(next_admitted(&f, &mut s), Some(932));
        assert_eq!(s.state.graph_observed[&931].comments, count as i64);
        assert!(s.state.graph_flight.is_none());
    }
}

/// Complete a graph through real claim/finalize calls with small fixture
/// artifacts. No child is spawned, so confirm_exit truthfully proves exit.
fn finish_graph(f: &Fixture, flight: &polis_queue_adapter::shadow::graph::Flight) {
    let mut c = f.superuser();
    for stage in polis_queue_adapter::shadow::graph::STAGES {
        let owner = Uuid::new_v4().to_string();
        let attempt = Uuid::new_v4().to_string();
        let claim:Value=c.query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi',$4)",&[&flight.env,&owner,&attempt,&stage]).unwrap().get(0);
        assert_eq!(claim["outcome"], "owned", "{claim}");
        let job = claim["job_id"].as_str().unwrap();
        let epoch = claim["lease_epoch"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap();
        c.query_one("SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'confirm_exit',NULL,true)",&[&flight.env,&job,&owner,&attempt,&epoch]).unwrap();
        let payload = "{\"fixture\":true}";
        let manifest=serde_json::json!({"schema":"polis-job-artifact-manifest/1","job_id":job,"run_id":claim["run_id"],"attempt_id":attempt,"stage":stage,"input_sha256":claim["graph_input_sha"],"outcome":"succeeded","output":{"role":"result","schema":format!("{stage}/1"),"payload":payload,"sha256":polis_queue_adapter::jobs::sha256_hex(payload.as_bytes())}}).to_string();
        c.execute("INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2::text::uuid,0,'manifest',$3)",&[&flight.env,&attempt,&manifest]).unwrap();
        let sha = polis_queue_adapter::jobs::sha256_hex(manifest.as_bytes());
        let done:Value=c.query_one("SELECT pd_graph_finalize($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'unused',$6)",&[&flight.env,&job,&owner,&attempt,&epoch,&sha]).unwrap().get(0);
        assert_eq!(done["outcome"], "succeeded", "{done}");
    }
}

#[test]
fn graph_scheduler_admits_publishes_and_accepts_only_its_lost_reply() {
    for lost_reply in [false, true] {
        let f = Fixture::new();
        f.quiet(941, 25, 1);
        graph_catalog(&f);
        let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z941")]);
        let mut s = Scheduler::new(&cfg).unwrap();
        s.cycle().unwrap();
        let flight = s.state.graph_flight.clone().unwrap();
        assert_eq!(flight.nodes.len(), 4);
        finish_graph(&f, &flight);
        if lost_reply {
            let leaf = flight
                .nodes
                .iter()
                .find(|n| n.stage == "graph_narrative")
                .unwrap();
            let published: Value = f
                .superuser()
                .query_one(
                    "SELECT pd_graph_publish($1,$2::text::uuid,$3::text::uuid,$4)",
                    &[
                        &flight.env,
                        &flight.graph_id,
                        &leaf.job_id,
                        &flight.generation,
                    ],
                )
                .unwrap()
                .get(0);
            assert_eq!(published["outcome"], "published");
            // The original commit is durable but its reply was lost. A later
            // publish call may itself fail; the separate root read still wins.
            f.superuser().batch_execute("ALTER FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RENAME TO publish_before_lost_reply; CREATE FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN RAISE EXCEPTION 'publication reply unavailable' USING ERRCODE='40001'; END $$; GRANT EXECUTE ON FUNCTION pd_graph_publish(text,uuid,uuid,bigint) TO polis_queue_executor;").unwrap();
        }
        s.cycle().unwrap();
        assert!(s.state.graph_flight.is_none());
        assert_eq!(s.state.totals.succeeded, 1);
        assert_eq!(s.state.totals.failed, 0);
        let served: Value = f
            .superuser()
            .query_one(
                "SELECT pd_graph_served($1,$2,$3)",
                &[
                    &flight.env,
                    &flight.zid,
                    &polis_queue_adapter::shadow::graph::scope(flight.zid),
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(served["generation"], 1);
        s.rest_until_ms = 0;
        s.cycle().unwrap();
        assert!(s.state.graph_flight.is_none());
    }
}

#[test]
fn graph_publish_exception_counts_failure_once_and_allows_the_next_benchmark() {
    let f = Fixture::new();
    f.quiet(951, 25, 1);
    f.quiet(952, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z951"),
            ("DELPHI_SHADOW_BENCHMARK", "z952"),
        ],
    );
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    finish_graph(&f, &flight);
    // A newer graph supersedes the completed bundle before publication.
    let mut admin = f.superuser();
    admin
        .query_one("SELECT pd_graph_reconcile($1)", &[&flight.env])
        .unwrap();
    let newer:Value=admin.query_one("SELECT pd_graph_admit(env,zid,scope_key,'newer',request) FROM delphi_graphs WHERE env=$1 AND graph_id=$2::text::uuid",&[&flight.env,&flight.graph_id]).unwrap().get(0);
    let newer_id = newer["graph_id"].as_str().unwrap();
    let jobs=admin.query("SELECT q.job_id::text,q.mgmt_version FROM delphi_graph_nodes n JOIN polis_queue_jobs q USING(env,job_id) WHERE n.env=$1 AND n.graph_id=$2::text::uuid",&[&flight.env,&newer_id]).unwrap();
    for job in jobs {
        let id: String = job.get(0);
        let version: i64 = job.get(1);
        admin
            .query_one(
                "SELECT pq_cancel($1,$2::text::uuid,$3)",
                &[&flight.env, &id, &version],
            )
            .unwrap();
    }
    admin
        .query_one("SELECT pd_graph_reconcile($1)", &[&flight.env])
        .unwrap();
    s.cycle().unwrap();
    assert_eq!(s.state.totals.failed, 1);
    assert!(s.state.graph_flight.is_none());
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(s.state.in_flight.as_ref().unwrap().zid, 952);
    assert_eq!(s.state.totals.failed, 1);
}

#[test]
fn graph_provenance_is_cached_until_source_metadata_changes() {
    let f = Fixture::new();
    f.quiet(961, 25, 1);
    f.quiet(962, 25, 1);
    f.quiet(963, 25, 1);
    let mut cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z961"),
            ("DELPHI_SHADOW_BENCHMARK", "z962,z963"),
        ],
    );
    cfg.roster_retry = Duration::ZERO;
    graph_catalog_refuses(&f);
    let helper = f.dir.join("scripts/graph_provenance.py");
    let counter = f.dir.join("calls.txt");
    let mut script = std::fs::read_to_string(&helper).unwrap();
    script += &format!(
        "\nwith open({}, 'a') as f: f.write('called\\n')\n",
        serde_json::to_string(&counter.to_string_lossy()).unwrap()
    );
    std::fs::write(&helper, &script).unwrap();
    let mut s = Scheduler::new(&cfg).unwrap();
    // Each graph admission reaches the admission function, which refuses it.
    s.cycle().unwrap();
    let job = s.state.in_flight.clone().unwrap().job_id;
    f.cancel(&job);
    s.cycle().unwrap();
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        1
    );
    let job = s.state.in_flight.clone().unwrap().job_id;
    f.cancel(&job);
    s.cycle().unwrap();
    s.rest_until_ms = 0;
    // Metadata changes invalidate the value even within the same process.
    std::fs::write(&helper, format!("{script}\n# changed local file\n")).unwrap();
    s.cycle().unwrap();
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().lines().count(),
        2
    );
}

#[test]
fn typed_admission_resolves_external_producers_with_executor_privileges() {
    use polis_queue_adapter::{job_graph_contract::Image, jobs::admission};
    let f = Fixture::new();
    f.quiet(961, 25, 1);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z961")]);
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    let flight = scheduler.state.graph_flight.clone().unwrap();
    finish_graph(&f, &flight);
    let mut admin = f.superuser();
    let original: Value = admin
        .query_one(
            "SELECT request FROM delphi_graphs WHERE env=$1 AND graph_id=$2::text::uuid",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0);
    let view: Value = admin
        .query_one(
            "SELECT pd_graph_view($1,$2::text::uuid)",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0);
    let producer = view["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"] == "graph_cluster")
        .unwrap();
    let mut topic = original["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["stage"] == "graph_topics")
        .unwrap()
        .clone();
    topic["inputs"] = serde_json::json!([{"role":"clusters","artifact_id":producer["artifact"]["artifact_id"],"sha256":producer["artifact"]["content_sha"],"contract_sha256":producer["declared_sha"]}]);
    let spec = serde_json::json!({"schema":"polis-job-graph/1","nodes":[topic]});
    let image: Image = serde_json::from_value(serde_json::json!({"code":CODE,"runtime":"fixture-runtime","implementations":[{"step":"keywords","model":"delphi-tfidf-keywords/1","adapter_sha256":"a".repeat(64)}]})).unwrap();
    let mut executor = Client::connect(&url_for(&f.name, &f.login), NoTls).unwrap();
    let reply = admission::admit(
        &mut executor,
        &flight.env,
        961,
        "external-topics",
        "one",
        spec.clone(),
        &image,
        None,
    )
    .unwrap();
    assert!(reply["graph_id"].is_string());
    let mut wrong = spec;
    let producer = view["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"] == "graph_embed")
        .unwrap();
    wrong["nodes"][0]["inputs"][0] = serde_json::json!({"role":"clusters","artifact_id":producer["artifact"]["artifact_id"],"sha256":producer["artifact"]["content_sha"],"contract_sha256":producer["declared_sha"]});
    let error = admission::admit(
        &mut executor,
        &flight.env,
        961,
        "wrong-producer",
        "two",
        wrong,
        &image,
        None,
    )
    .unwrap_err();
    assert_eq!(error.to_string(), "graph_producer_type");
}

#[test]
fn lost_graph_attempt_does_not_hold_other_conversations_after_restart_and_list_clear() {
    let f = Fixture::new();
    f.quiet(971, 25, 1);
    f.quiet(972, 25, 1);
    graph_catalog(&f);
    let mut cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z971"),
            ("DELPHI_SHADOW_BENCHMARK", "z971,z972"),
        ],
    );
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    let flight = scheduler.state.graph_flight.clone().unwrap();
    let mut c = f.superuser();
    // A claimed attempt with no exit attestation models a lost journal. No
    // child is spawned in this database test; it must still remain unproven.
    let owner = Uuid::new_v4().to_string();
    let attempt = Uuid::new_v4().to_string();
    let claim:Value=c.query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi','graph_embed')",&[&flight.env,&owner,&attempt]).unwrap().get(0);
    assert_eq!(claim["outcome"], "owned");
    scheduler.state.save(&cfg.state_path).unwrap();
    drop(scheduler);
    cfg.graph = None;
    cfg.job_deadline = Duration::ZERO;
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    assert!(scheduler.state.graph_flight.is_none());
    assert_eq!(scheduler.state.graph_deferred.len(), 1);
    scheduler.state.save(&cfg.state_path).unwrap();
    drop(scheduler);
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    assert_eq!(scheduler.state.in_flight.as_ref().unwrap().zid, 972);
    let view: Value = c
        .query_one(
            "SELECT pd_graph_view($1,$2::text::uuid)",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(view["guard_held"], true);
    let unconfirmed:i64=c.query_one("SELECT count(*) FROM polis_queue_attempts WHERE env=$1 AND attempt_id=$2::text::uuid AND process_exit_confirmed_at IS NULL",&[&flight.env,&attempt]).unwrap().get(0);
    assert_eq!(unconfirmed, 1);
}

#[test]
fn committed_graph_admission_with_unread_reply_is_recovered_before_full_pipeline() {
    let f = Fixture::new();
    f.quiet(981, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z981"),
            ("DELPHI_SHADOW_BENCHMARK", "z981"),
        ],
    );
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    let graph_id = scheduler
        .state
        .graph_flight
        .as_ref()
        .unwrap()
        .graph_id
        .clone();
    // Discard the successful reply as a lost transport reply would do. The
    // persisted recovery domain precedes admission, even without flight state.
    scheduler.state.graph_flight = None;
    scheduler.state.graph_seen.clear();
    scheduler.cycle().unwrap();
    assert_eq!(
        scheduler.state.graph_flight.as_ref().unwrap().graph_id,
        graph_id
    );
    assert!(scheduler.state.in_flight.is_none());
}

#[test]
fn transient_publish_before_commit_retries_and_keeps_one_generation() {
    let f = Fixture::new();
    f.quiet(991, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z991")]);
    let mut scheduler = Scheduler::new(&cfg).unwrap();
    scheduler.cycle().unwrap();
    let flight = scheduler.state.graph_flight.clone().unwrap();
    finish_graph(&f, &flight);
    let mut c = f.superuser();
    // Sequences survive rollback, so the first call refuses before its commit
    // and the second exercises the original publication function.
    c.batch_execute("CREATE SEQUENCE publish_calls; ALTER FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RENAME TO publish_original;
        CREATE FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$
        BEGIN IF nextval('publish_calls')=1 THEN RAISE EXCEPTION 'retry' USING ERRCODE='40001'; END IF;
        RETURN publish_original($1,$2,$3,$4); END $$;
        GRANT EXECUTE ON FUNCTION pd_graph_publish(text,uuid,uuid,bigint) TO polis_queue_executor;").unwrap();
    // The retry is on the next poll, not within this one: the flight is
    // kept and nothing is counted until then.
    scheduler.cycle().unwrap();
    assert!(scheduler.state.graph_flight.is_some());
    assert_eq!(
        (
            scheduler.state.totals.succeeded,
            scheduler.state.totals.failed
        ),
        (0, 0)
    );
    scheduler.cycle().unwrap();
    assert_eq!(scheduler.state.totals.succeeded, 1);
    assert_eq!(scheduler.state.totals.failed, 0);
    let calls: i64 = c
        .query_one("SELECT last_value FROM publish_calls", &[])
        .unwrap()
        .get(0);
    assert_eq!(calls, 2);
    assert_eq!(served(&f, &flight)["generation"], 1, "one generation");
}

// ---------------------------------------------------------------------------
// The graph path before its list is set: an absent executor, publication
// retries and a held admission.

/// Each node's queue state, in node order.
fn graph_states(f: &Fixture, flight: &polis_queue_adapter::shadow::graph::Flight) -> Vec<String> {
    f.superuser()
        .query(
            "SELECT q.state FROM delphi_graph_nodes n JOIN polis_queue_jobs q USING(env,job_id) WHERE n.env=$1 AND n.graph_id=$2::text::uuid ORDER BY n.node_key",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

fn served(f: &Fixture, flight: &polis_queue_adapter::shadow::graph::Flight) -> Value {
    f.superuser()
        .query_one(
            "SELECT pd_graph_served($1,$2,$3)",
            &[
                &flight.env,
                &flight.zid,
                &polis_queue_adapter::shadow::graph::scope(flight.zid),
            ],
        )
        .unwrap()
        .get::<_, Option<Value>>(0)
        .unwrap_or(Value::Null)
}

#[test]
fn an_unclaimed_graph_is_let_go_after_a_short_deadline_and_the_full_pipeline_goes_on() {
    // No graph executor runs (absent, unstartable, or refused at deploy), so
    // nothing ever claims the graph's first node.
    let f = Fixture::new();
    f.quiet(1011, 25, 1);
    f.quiet(1012, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1011"),
            ("DELPHI_SHADOW_BENCHMARK", "z1012"),
        ],
    );
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    assert_eq!(flight.zid, 1011);
    // Inside the short deadline the graph is waited for, as before: two
    // seconds short of ten minutes, nothing of it is cancelled.
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 598_000;
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    assert_eq!(
        graph_states(&f, &flight),
        ["queued"; 4],
        "nothing is cancelled inside ten minutes"
    );
    assert!(s.state.in_flight.is_none());
    // Unclaimed for longer than ten minutes, far inside the job deadline.
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 3_000;
    s.cycle().unwrap();
    assert!(
        graph_states(&f, &flight).iter().all(|st| st == "cancelled"),
        "{:?}",
        graph_states(&f, &flight)
    );
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert!(s.state.graph_deferred.is_empty(), "let go, not deferred");
    assert_eq!(s.state.totals.failed, 1);
    let view: Value = f
        .superuser()
        .query_one(
            "SELECT pd_graph_view($1,$2::text::uuid)",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(view["guard_held"], false, "its scope is released");
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(s.state.in_flight.as_ref().unwrap().zid, 1012);
}

#[test]
fn a_claimed_graph_is_not_let_go_at_the_short_deadline() {
    let f = Fixture::new();
    f.quiet(1016, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1016")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    let (owner, attempt) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let claim: Value = f.superuser().query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi','graph_embed')", &[&flight.env, &owner, &attempt]).unwrap().get(0);
    assert_eq!(claim["outcome"], "owned");
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    assert_eq!(s.state.totals.failed, 0);
    assert!(!graph_states(&f, &flight).iter().any(|st| st == "cancelled"));
}

#[test]
fn a_graph_whose_claimed_node_was_put_back_in_the_queue_is_not_let_go() {
    // Every node is queued again, but one was claimed once: an executor
    // ran, so the short deadline does not apply. Only the read of the
    // attempts tells this graph from one nothing ever claimed.
    let f = Fixture::new();
    f.quiet(1017, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1017")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    let mut c = f.superuser();
    let (owner, attempt) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let claim: Value = c.query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi','graph_embed')", &[&flight.env, &owner, &attempt]).unwrap().get(0);
    assert_eq!(claim["outcome"], "owned");
    let job = claim["job_id"].as_str().unwrap().to_owned();
    let epoch: i64 = claim["lease_epoch"].as_str().unwrap().parse().unwrap();
    // Parked with its exit confirmed (its executor stopped it), then put
    // back in the queue by the reaper.
    let parked: Value = c.query_one("SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'park','fixture_parked',true,clock_timestamp())", &[&flight.env, &job, &owner, &attempt, &epoch]).unwrap().get(0);
    assert_eq!(parked["outcome"], "parked", "{parked}");
    c.query_one(
        "SELECT pq_reap_one($1,$2::text::uuid)",
        &[&flight.env, &job],
    )
    .unwrap();
    assert_eq!(graph_states(&f, &flight), ["queued"; 4]);
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    assert_eq!(
        graph_states(&f, &flight),
        ["queued"; 4],
        "nothing cancelled"
    );
    assert_eq!(s.state.totals.failed, 0);
    assert!(unclaimed(&s, &flight.env).is_null());
}

#[test]
fn a_graph_with_a_node_out_of_the_queue_is_not_let_go_whatever_the_attempts_table_holds() {
    // The short deadline is for a graph whose every node is still queued.
    // A node in any other state is not let go by it, even with no attempt
    // on record: a row only a direct update makes (the queue's functions
    // never take a job out of `queued` without an attempt), so that the
    // rule is seen to read the nodes' states and not only the attempts.
    let f = Fixture::new();
    f.quiet(1018, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1018")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    let embed = flight
        .nodes
        .iter()
        .find(|n| n.stage == "graph_embed")
        .unwrap()
        .job_id
        .clone();
    f.superuser()
        .execute(
            "UPDATE polis_queue_jobs SET state='retry_wait', eligible_at=clock_timestamp()+interval '1 day' WHERE env=$1 AND job_id=$2::text::uuid",
            &[&flight.env, &embed],
        )
        .unwrap();
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    let states = graph_states(&f, &flight);
    assert!(!states.iter().any(|st| st == "cancelled"), "{states:?}");
    assert_eq!(s.state.totals.failed, 0);
    assert!(unclaimed(&s, &flight.env).is_null());
}

/// The scheduler's record of the graphs let go as unclaimed in `env`, as
/// its state file holds it (null when there is none).
fn unclaimed(s: &Scheduler<'_>, env: &str) -> Value {
    serde_json::to_value(&s.state).unwrap()["graph_unclaimed"][env].clone()
}

/// Move the env's hold back by `ms`, as if that much more time had passed
/// since the last graph there was let go.
fn age_hold(s: &mut Scheduler<'_>, env: &str, ms: i64) {
    let mut v = serde_json::to_value(&s.state).unwrap();
    let at = v["graph_unclaimed"][env]["at_ms"]
        .as_i64()
        .expect("a graph let go as unclaimed");
    v["graph_unclaimed"][env]["at_ms"] = (at - ms).into();
    s.state = serde_json::from_value(v).unwrap();
}

/// The graph in flight, unclaimed past ten minutes: one cycle cancels its
/// nodes, the next finishes it.
fn let_go_unclaimed(
    f: &Fixture,
    s: &mut Scheduler<'_>,
) -> polis_queue_adapter::shadow::graph::Flight {
    let flight = s.state.graph_flight.clone().unwrap();
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(graph_states(f, &flight), ["cancelled"; 4]);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    flight
}

/// A conversation let go as unclaimed is neither seen nor observed, so it
/// is admitted again when its env's hold ends.
fn assert_forgotten(s: &Scheduler<'_>, zid: i32) {
    assert!(!s.state.graph_seen.contains_key(&zid), "seen: {zid}");
    assert!(
        !s.state.graph_observed.contains_key(&zid),
        "observed: {zid}"
    );
}

/// A graph's admission key and specification.
fn graph_request(
    f: &Fixture,
    flight: &polis_queue_adapter::shadow::graph::Flight,
) -> (String, Value) {
    let r = f
        .superuser()
        .query_one(
            "SELECT request_key, request FROM delphi_graphs WHERE env=$1 AND graph_id=$2::text::uuid",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap();
    (r.get(0), r.get(1))
}

#[test]
fn a_let_go_graph_is_admitted_again_as_a_new_graph_after_its_hold_across_a_restart() {
    // An unchanged listed conversation (a closed benchmark conversation)
    // whose graph nothing claimed. Its next admission is a new graph, not
    // the cancelled one its snapshot's own key would answer with, and the
    // full pipeline goes on meanwhile.
    let f = Fixture::new();
    f.quiet(1051, 25, 1);
    f.quiet(1052, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1051");
    let cfg = graph_config(&f, &[list, ("DELPHI_SHADOW_BENCHMARK", "z1052")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    assert_eq!(s.state.totals.failed, 1);
    let held = unclaimed(&s, &first.env);
    assert_eq!(held["count"], 1, "{held}");
    assert_eq!(held["graphs"]["1051"]["graph_id"], first.graph_id.as_str());
    assert_eq!(held["graphs"]["1051"]["digest"], first.digest.as_str());
    assert_eq!(held["graphs"]["1051"].as_object().map(|o| o.len()), Some(2));
    assert_forgotten(&s, 1051);
    // While the hold lasts no graph is admitted; the full pipeline goes on.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    let run = s
        .state
        .in_flight
        .clone()
        .expect("the full pipeline goes on");
    assert_eq!(run.zid, 1052);
    f.cancel(&run.job_id);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    // A restart of the scheduler keeps the hold and what was let go.
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(unclaimed(&s, &first.env), held);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "held after the restart");
    // Nor is its snapshot remembered as seen again from the database.
    assert_forgotten(&s, 1051);
    // One minute short of the hour, the hold stands.
    age_hold(&mut s, &first.env, 3_540_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "an hour, not less");
    // Past the hour the same snapshot is admitted again, as a new graph.
    age_hold(&mut s, &first.env, 61_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let second = s.state.graph_flight.clone().expect("admitted again");
    assert_ne!(second.graph_id, first.graph_id, "not the cancelled graph");
    assert_eq!(second.digest, first.digest, "of the same snapshot");
    assert_eq!(graph_states(&f, &second), ["queued"; 4]);
    let (first_key, first_request) = graph_request(&f, &first);
    let (second_key, second_request) = graph_request(&f, &second);
    assert_ne!(first_key, second_key);
    assert_eq!(first_request, second_request, "the same specification");
    assert_eq!(s.state.graph_seen.get(&1051), Some(&first.digest));
    // Claimed and finished: the executor is back, and the count is reset.
    finish_graph(&f, &second);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(served(&f, &second)["generation"], 1);
    assert_eq!(unclaimed(&s, &first.env)["count"], 0);
    // The unchanged snapshot, now published, is not admitted again.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(graphs_of(&f, &first.env, 1051), 2);
}

#[test]
fn a_let_go_graph_returns_at_the_next_build_its_hold_doubles_and_its_publication_retry_finds_it() {
    let f = Fixture::new();
    f.quiet(1061, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1061");
    let build = |code: &str| graph_config(&f, &[list, ("DELPHI_SHADOW_CODE_VERSION", code)]);
    let cfg = build(CODE);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "held under the same build");
    // The next build (a deploy, which may have fixed the executor) admits
    // it at once, as a new graph.
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    let next = build("fedcba9876543210fedcba9876543210fedcba98");
    let mut s = Scheduler::new(&next).unwrap();
    s.cycle().unwrap();
    let second = s
        .state
        .graph_flight
        .clone()
        .expect("admitted at the next build");
    assert_ne!(second.graph_id, first.graph_id);
    // Nothing claims it either: let go again, and the hold is two hours.
    let second = let_go_unclaimed(&f, &mut s);
    let held = unclaimed(&s, &second.env);
    assert_eq!(held["count"], 2, "{held}");
    assert_eq!(held["graphs"]["1061"]["graph_id"], second.graph_id.as_str());
    age_hold(&mut s, &second.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(
        s.state.graph_flight.is_none(),
        "two hours after a second in a row"
    );
    age_hold(&mut s, &second.env, 3_600_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let third = s
        .state
        .graph_flight
        .clone()
        .expect("admitted after two hours");
    assert!(third.graph_id != first.graph_id && third.graph_id != second.graph_id);
    // Claimed and finished, but its publication is given up.
    finish_graph(&f, &third);
    publication_fails_first(&f, 1_000_000);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    assert_eq!(publish_calls(&f), 3);
    assert_eq!(s.state.totals.failed, 3);
    // At the build after, the same snapshot's admission finds that finished
    // graph, and only its publication runs.
    publication_restored(&f);
    s.state.save(&next.state_path).unwrap();
    drop(s);
    let after = build("00112233445566778899aabbccddeeff00112233");
    let mut s = Scheduler::new(&after).unwrap();
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(third.graph_id.clone()),
        "the finished graph, not a new one"
    );
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(served(&f, &third)["generation"], 1);
    assert_eq!(graphs_of(&f, &third.env, 1061), 3);
}

#[test]
fn a_graph_found_cancelled_with_no_claim_or_past_its_deadline_with_none_is_let_go_as_unclaimed() {
    // A scheduler that stopped after cancelling and before saving its state,
    // a person who cancelled the graph before any claim, and a graph past the
    // whole job deadline that nothing ever claimed: each is let go as
    // unclaimed when it finishes, and admitted again later.
    for how in ["cancelled", "overdue"] {
        let f = Fixture::new();
        f.quiet(1071, 25, 1);
        graph_catalog(&f);
        let mut cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1071")]);
        if how == "overdue" {
            cfg.job_deadline = Duration::from_secs(60);
        }
        let mut s = Scheduler::new(&cfg).unwrap();
        s.cycle().unwrap();
        let flight = s.state.graph_flight.clone().unwrap();
        if how == "cancelled" {
            let mut c = f.superuser();
            for n in &flight.nodes {
                let status: Value = c
                    .query_one(
                        "SELECT pq_job_status($1,$2::text::uuid)",
                        &[&flight.env, &n.job_id],
                    )
                    .unwrap()
                    .get(0);
                let version: i64 = status["mgmt_version"].as_str().unwrap().parse().unwrap();
                c.query_one(
                    "SELECT pq_cancel($1,$2::text::uuid,$3)",
                    &[&flight.env, &n.job_id, &version],
                )
                .unwrap();
            }
        } else {
            s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
        }
        for _ in 0..4 {
            s.cycle().unwrap();
        }
        assert!(s.state.graph_flight.is_none(), "{how}");
        assert!(s.state.graph_deferred.is_empty(), "{how}");
        assert_eq!(s.state.totals.failed, 1, "{how}");
        let held = unclaimed(&s, &flight.env);
        assert_eq!(held["count"], 1, "{how}: {held}");
        assert_eq!(
            held["graphs"]["1071"]["graph_id"],
            flight.graph_id.as_str(),
            "{how}"
        );
        assert_forgotten(&s, 1071);
        age_hold(&mut s, &flight.env, 3_601_000);
        s.rest_until_ms = 0;
        s.cycle().unwrap();
        let again = s.state.graph_flight.clone().expect(how);
        assert_ne!(again.graph_id, flight.graph_id, "{how}");
    }
}

#[test]
fn a_claim_racing_the_let_go_does_not_make_it_permanent() {
    // The executor's claim can land between the read that finds no attempt
    // and the cancel (the cancel then wins): the graph was let go as
    // unclaimed, and is admitted again later, though an attempt now exists.
    // The cancel was the scheduler's own, and the claim proves an executor:
    // admitted again at once, as a new graph, with no hold; one line says so.
    let f = Fixture::new();
    f.quiet(1076, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1076")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(graph_states(&f, &flight), ["cancelled"; 4]);
    // The racing claim's attempt, ended by the cancel, as pq_cancel ends a
    // claimed job's attempt.
    let embed = flight
        .nodes
        .iter()
        .find(|n| n.stage == "graph_embed")
        .unwrap()
        .job_id
        .clone();
    f.superuser()
        .execute(
            "INSERT INTO polis_queue_attempts(env,attempt_id,job_id,owner_id,lease_epoch,outcome,ended_at,process_exit_confirmed_at) VALUES($1,gen_random_uuid(),$2::text::uuid,gen_random_uuid(),1,'cancelled',clock_timestamp(),clock_timestamp())",
            &[&flight.env, &embed],
        )
        .unwrap();
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_raced_let_go_line(&f, &flight.graph_id, 1);
    let record = unclaimed(&s, &flight.env);
    assert_eq!(record["count"], 0, "the claim resets the count: {record}");
    assert_eq!(
        record["graphs"]["1076"]["graph_id"],
        flight.graph_id.as_str()
    );
    assert_forgotten(&s, 1076);
    // No hold to wait out: the next cycle admits it again.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let again = s
        .state
        .graph_flight
        .clone()
        .expect("admitted again, at once");
    assert_ne!(again.graph_id, flight.graph_id);
    assert_eq!(again.digest, flight.digest, "the same snapshot");
    assert_eq!(graph_states(&f, &again), ["queued"; 4]);
}

#[test]
fn a_let_go_says_so_with_its_count_and_its_hold_once() {
    let f = Fixture::new();
    f.quiet(1081, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1081");
    let cfg = graph_config(&f, &[list]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    // Unclaimed for more than ten minutes when the scheduler's process starts.
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    let app = f.dir.display().to_string();
    let python = std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let polls_held = |lines: &[Value]| {
        lines
            .iter()
            .skip_while(|l| l["event"] != "graph_admission_held")
            .filter(|l| l["event"] == "idle")
            .count()
    };
    let lines = scheduler_lines(
        &f,
        &[
            list,
            ("DELPHI_SHADOW_POLL_SECONDS", "1"),
            ("DELPHI_SHADOW_JOB_POLL_SECONDS", "1"),
            ("DELPHI_APP_PATH", &app),
            ("POLIS_JOBS_PYTHON", &python),
        ],
        |lines| polls_held(lines) >= 3,
        Duration::from_secs(60),
    );
    assert!(polls_held(&lines) >= 3, "{lines:?}");
    let let_go: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "graph_unclaimed")
        .collect();
    assert_eq!(let_go.len(), 1, "{lines:?}");
    assert_eq!(let_go[0]["graph_id"], flight.graph_id.as_str());
    assert_eq!(let_go[0]["reason"], "no_executor_claim");
    assert_eq!(let_go[0]["let_go"], 1);
    assert_eq!(let_go[0]["hold_seconds"], 3600);
    let held: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "graph_admission_held")
        .collect();
    assert_eq!(held.len(), 1, "once, however many polls hold it: {lines:?}");
    assert_eq!(held[0]["reason"], "graph_unclaimed");
    assert_eq!(held[0]["let_go"], 1);
    assert_eq!(held[0]["graph_ids"], serde_json::json!([flight.graph_id]));
    assert!(
        held[0]["resume_seconds"]
            .as_i64()
            .is_some_and(|n| (3500..=3600).contains(&n)),
        "{}",
        held[0]
    );
    assert!(!lines.iter().any(|l| l["event"] == "graph_admitted"));
}

/// Replace the disposable database's publication function: its first `fail`
/// calls refuse with a serialization failure before anything commits; the
/// rest run the original. `publish_calls` counts the calls.
fn publication_fails_first(f: &Fixture, fail: i64) {
    f.superuser().batch_execute(&format!("CREATE SEQUENCE publish_calls; ALTER FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RENAME TO publish_original;
        CREATE FUNCTION pd_graph_publish(text,uuid,uuid,bigint) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$
        BEGIN IF nextval('publish_calls')<={fail} THEN RAISE EXCEPTION 'retry' USING ERRCODE='40001'; END IF;
        RETURN publish_original($1,$2,$3,$4); END $$;
        GRANT EXECUTE ON FUNCTION pd_graph_publish(text,uuid,uuid,bigint) TO polis_queue_executor;")).unwrap();
}

fn publication_restored(f: &Fixture) {
    f.superuser()
        .batch_execute(
            "DROP FUNCTION pd_graph_publish(text,uuid,uuid,bigint);
             ALTER FUNCTION publish_original(text,uuid,uuid,bigint) RENAME TO pd_graph_publish;",
        )
        .unwrap();
}

fn publish_calls(f: &Fixture) -> i64 {
    f.superuser()
        .query_one(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM publish_calls",
            &[],
        )
        .unwrap()
        .get(0)
}

#[test]
fn a_transient_publication_failure_keeps_the_flight_and_is_retried_on_later_polls() {
    let f = Fixture::new();
    f.quiet(1021, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1021")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    finish_graph(&f, &flight);
    publication_fails_first(&f, 2);
    for attempt in 1..=2i64 {
        s.cycle().unwrap();
        assert_eq!(
            publish_calls(&f),
            attempt,
            "one publication attempt per poll"
        );
        let kept = s.state.graph_flight.clone().expect("the flight is kept");
        assert_eq!(kept.graph_id, flight.graph_id);
        assert_eq!(
            serde_json::to_value(&kept).unwrap()["publish_attempts"],
            attempt,
            "the count is carried in the flight"
        );
        assert_eq!((s.state.totals.succeeded, s.state.totals.failed), (0, 0));
        // And it is carried across a restart of the scheduler.
        s.state.save(&cfg.state_path).unwrap();
        s = Scheduler::new(&cfg).unwrap();
    }
    s.cycle().unwrap();
    assert_eq!(publish_calls(&f), 3);
    assert!(s.state.graph_flight.is_none());
    assert_eq!((s.state.totals.succeeded, s.state.totals.failed), (1, 0));
    assert_eq!(served(&f, &flight)["generation"], 1);
}

#[test]
fn a_publication_that_keeps_failing_is_counted_once_and_its_snapshot_is_not_remembered_as_seen() {
    let f = Fixture::new();
    f.quiet(1031, 25, 1);
    f.quiet(1032, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1031");
    let benchmark = ("DELPHI_SHADOW_BENCHMARK", "z1032");
    let cfg = graph_config(&f, &[list, benchmark]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    finish_graph(&f, &flight);
    publication_fails_first(&f, 1_000_000);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert_eq!(publish_calls(&f), 3, "three attempts, one per poll");
    assert!(s.state.graph_flight.is_none());
    assert_eq!((s.state.totals.succeeded, s.state.totals.failed), (0, 1));
    assert!(!s.state.graph_seen.contains_key(&1031));
    // Given up, the graph is not taken up again: no further attempt, no
    // second failure, and the full pipeline goes on.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(publish_calls(&f), 3);
    assert_eq!(s.state.totals.failed, 1);
    let run = s.state.in_flight.clone().unwrap();
    assert_eq!(run.zid, 1032);
    assert!(
        !s.state.graph_seen.contains_key(&1031),
        "nor remembered again from the database"
    );
    f.cancel(&run.job_id);
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_none());
    // The next build reconsiders the conversation. Its snapshot is unchanged
    // and was never published, so the same graph is taken up again and
    // published, with nothing computed twice.
    publication_restored(&f);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    let next = graph_config(
        &f,
        &[
            list,
            benchmark,
            (
                "DELPHI_SHADOW_CODE_VERSION",
                "fedcba9876543210fedcba9876543210fedcba98",
            ),
        ],
    );
    let mut s = Scheduler::new(&next).unwrap();
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    assert!(
        !s.state.graph_unpublished.contains(&flight.graph_id),
        "taken up again, it is off the given-up list"
    );
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(served(&f, &flight)["generation"], 1);
    // Its nodes ran once: the same four jobs, one attempt each.
    let attempts: i64 = f
        .superuser()
        .query_one(
            "SELECT count(*) FROM polis_queue_attempts a JOIN delphi_graph_nodes n USING(env,job_id) WHERE n.env=$1 AND n.graph_id=$2::text::uuid",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0);
    assert_eq!(attempts, 4, "nothing computed twice");
    assert_eq!(graphs_of(&f, &flight.env, 1031), 1, "no second graph");
}

/// How many graphs a conversation has in an env.
fn graphs_of(f: &Fixture, env: &str, zid: i32) -> i64 {
    f.superuser()
        .query_one(
            "SELECT count(*) FROM delphi_graphs WHERE env=$1 AND zid=$2",
            &[&env, &zid],
        )
        .unwrap()
        .get(0)
}

/// The scheduler as its container runs it, until `done` holds of its
/// `delphi_shadow/1` lines so far (or `ceiling` passes), then stopped as a
/// deploy stops it (SIGTERM): its lines. Reading the lines as they come,
/// rather than sleeping a fixed time, keeps a loaded machine's slower polls
/// from deciding the result.
fn scheduler_lines(
    f: &Fixture,
    extra: &[(&str, &str)],
    done: impl Fn(&[Value]) -> bool,
    ceiling: Duration,
) -> Vec<Value> {
    scheduler_output(f, extra, done, ceiling).0
}

/// `scheduler_lines`, and every line the scheduler wrote on standard error.
fn scheduler_output(
    f: &Fixture,
    extra: &[(&str, &str)],
    done: impl Fn(&[Value]) -> bool,
    ceiling: Duration,
) -> (Vec<Value>, Vec<String>) {
    use std::io::BufRead;
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_polis-delphi-shadow"));
    c.env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .envs(f.environment(extra))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = c.spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let errors = std::thread::spawn(move || {
        std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
            .collect::<Vec<String>>()
    });
    let (send, recv) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut raw = Vec::new();
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let parsed = line
                .strip_prefix("delphi_shadow/1 ")
                .and_then(|l| serde_json::from_str::<Value>(l).ok());
            raw.push(line);
            if let Some(v) = parsed
                && send.send(v).is_err()
            {
                break;
            }
        }
        raw
    });
    let start = Instant::now();
    let mut lines = Vec::new();
    while !done(&lines) && start.elapsed() < ceiling {
        if let Ok(v) = recv.recv_timeout(Duration::from_millis(200)) {
            lines.push(v);
        }
    }
    // SAFETY: a signal to the child this test started.
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    child.wait().unwrap();
    let raw = reader.join().unwrap();
    lines.extend(recv.try_iter());
    let errors = errors.join().unwrap();
    f.lines
        .borrow_mut()
        .extend(raw.into_iter().chain(errors.iter().cloned()));
    (lines, errors)
}

fn polls(lines: &[Value]) -> usize {
    lines.iter().filter(|l| l["event"] == "idle").count()
}

#[test]
fn a_held_graph_admission_says_so_once_with_its_reason() {
    let f = Fixture::new();
    f.quiet(1041, 25, 1);
    f.quiet(1042, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1041,z1042");
    let mut cfg = graph_config(&f, &[list]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    assert_eq!(flight.zid, 1041);
    // An attempt with no exit proof, as a lost journal leaves it: past the
    // job deadline the graph is deferred, and graph admission is held.
    let (owner, attempt) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let claim: Value = f.superuser().query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi','graph_embed')", &[&flight.env, &owner, &attempt]).unwrap().get(0);
    assert_eq!(claim["outcome"], "owned");
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    cfg.job_deadline = Duration::ZERO;
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert_eq!(s.state.graph_deferred.len(), 1);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    let app = f.dir.display().to_string();
    let python = std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into());
    let lines = scheduler_lines(
        &f,
        &[
            list,
            ("DELPHI_SHADOW_POLL_SECONDS", "1"),
            ("DELPHI_APP_PATH", &app),
            ("POLIS_JOBS_PYTHON", &python),
        ],
        |lines| polls(lines) >= 3,
        Duration::from_secs(60),
    );
    assert!(polls(&lines) >= 3, "{lines:?}");
    let held: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "graph_admission_held")
        .collect();
    assert_eq!(held.len(), 1, "once, however many polls hold it: {lines:?}");
    assert_eq!(held[0]["reason"], "graph_deferred");
    assert_eq!(held[0]["graph_ids"], serde_json::json!([flight.graph_id]));
    assert_eq!(held[0]["deferred"], 1);
    assert!(!lines.iter().any(|l| l["event"] == "graph_admitted"));
}

// ---------------------------------------------------------------------------
// Before the graph list is ever set: a record of the let-gos that is lost, a
// let-go whose cancel raced an executor's claim, and the conditions no test
// pinned.

/// Where an executor's claim of a graph's `graph_embed` node lands against
/// the scheduler's cancel of the graph it lets go as unclaimed.
#[derive(Clone, Copy)]
enum Race {
    /// After the read that found no attempt and before the cancel, which
    /// then wins: the node is cancelled with the claim's attempt on record.
    CancelWins,
    /// Between the cancel's read of the node's management version and the
    /// cancel, which then loses (`conflict`): the node runs.
    ClaimWins,
}

/// Replace one queue function of the disposable database so that its first
/// call claims the `graph_embed` node as an executor would (the claim is
/// kept in `raced_claim`), then runs the original. With `CancelWins` it is
/// the cancel's read of a node's management version (`pq_job_status`); with
/// `ClaimWins`, the cancel of the `graph_embed` node itself (`pq_cancel`),
/// which then holds a version the claim has moved on.
fn claim_races_the_let_go(f: &Fixture, race: Race) {
    let claim = |condition: &str| {
        format!(
            "IF NOT EXISTS (SELECT 1 FROM raced_claim){condition} THEN c := pd_graph_claim(p_env,1::smallint,o,a,60,'delphi','graph_embed'); INSERT INTO raced_claim VALUES((c->>'job_id')::uuid,o,a,(c->>'lease_epoch')::bigint,c); END IF;"
        )
    };
    let sql = match race {
        Race::CancelWins => format!(
            "ALTER FUNCTION pq_job_status(text,uuid) RENAME TO status_before_race;
             CREATE FUNCTION pq_job_status(p_env text,p_job uuid) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$
             DECLARE c jsonb; o uuid := gen_random_uuid(); a uuid := gen_random_uuid();
             BEGIN {} RETURN status_before_race(p_env,p_job); END $$;
             GRANT EXECUTE ON FUNCTION pq_job_status(text,uuid) TO polis_queue_executor;",
            claim("")
        ),
        Race::ClaimWins => format!(
            "ALTER FUNCTION pq_cancel(text,uuid,bigint) RENAME TO cancel_before_race;
             CREATE FUNCTION pq_cancel(p_env text,p_job uuid,p_version bigint) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$
             DECLARE c jsonb; o uuid := gen_random_uuid(); a uuid := gen_random_uuid();
             BEGIN {} RETURN cancel_before_race(p_env,p_job,p_version); END $$;
             GRANT EXECUTE ON FUNCTION pq_cancel(text,uuid,bigint) TO polis_queue_executor;",
            claim(" AND EXISTS (SELECT 1 FROM polis_queue_jobs WHERE env=p_env AND job_id=p_job AND stage='graph_embed')")
        ),
    };
    f.superuser()
        .batch_execute(&format!(
            "CREATE TABLE raced_claim(job uuid, owner uuid, attempt uuid, epoch bigint, claim jsonb); {sql}"
        ))
        .unwrap();
}

/// The racing claim's executor confirms its process's exit, as a daemon
/// does once a cancelled node's child has drained.
fn confirm_raced_exit(f: &Fixture) {
    let mut c = f.superuser();
    let r = c
        .query_one(
            "SELECT r.job::text, r.owner::text, r.attempt::text, r.epoch, q.env FROM raced_claim r JOIN polis_queue_jobs q ON q.job_id=r.job",
            &[],
        )
        .unwrap();
    let (job, owner, attempt, epoch, env): (String, String, String, i64, String) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
    let done: Value = c
        .query_one(
            "SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'confirm_exit',NULL,true)",
            &[&env, &job, &owner, &attempt, &epoch],
        )
        .unwrap()
        .get(0);
    assert_eq!(done["outcome"], "exit_confirmed", "{done}");
}

/// Attempts on record for a graph's nodes.
fn attempts_of(f: &Fixture, flight: &polis_queue_adapter::shadow::graph::Flight) -> i64 {
    f.superuser()
        .query_one(
            "SELECT count(*) FROM polis_queue_attempts a JOIN delphi_graph_nodes n USING(env,job_id) WHERE n.env=$1 AND n.graph_id=$2::text::uuid",
            &[&flight.env, &flight.graph_id],
        )
        .unwrap()
        .get(0)
}

/// The `Error:` lines this test's scheduler wrote on its own thread since
/// the last call. The lines stay with the fixture for its check that no
/// line names a conversation code.
fn error_lines(f: &Fixture) -> Vec<String> {
    new_lines(f)
        .into_iter()
        .filter(|l| l.starts_with("Error:"))
        .collect()
}

/// Every line this test's scheduler wrote on its own thread since the last
/// call, kept with the fixture for its check that no line names a code.
fn new_lines(f: &Fixture) -> Vec<String> {
    let lines = scheduler::kept_lines();
    f.lines.borrow_mut().extend(lines.iter().cloned());
    lines
}

/// The `delphi_shadow/1` lines of one event among `lines`.
fn events(lines: &[String], event: &str) -> Vec<Value> {
    lines
        .iter()
        .filter_map(|l| l.strip_prefix("delphi_shadow/1 "))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["event"] == event)
        .collect()
}

/// The scheduler's own let-go raced an executor's claim: one line names the
/// graph and the conversation's entry in the list, and no `Error:` line is
/// written (the conversation is admitted again at once).
fn assert_raced_let_go_line(f: &Fixture, graph_id: &str, entry: i64) {
    let lines = new_lines(f);
    assert!(!lines.iter().any(|l| l.starts_with("Error:")), "{lines:?}");
    let raced = events(&lines, "graph_let_go_raced");
    assert_eq!(raced.len(), 1, "{lines:?}");
    assert_eq!(raced[0]["graph_id"], graph_id);
    assert_eq!(raced[0]["list_entry"], entry);
    assert_eq!(raced[0]["admitted_again"], "at_once");
}

/// The one `Error:` line of a graph cancelled after a claim: it names the
/// graph, the conversation's entry in the graph list and the reason.
fn assert_cancelled_after_claim_line(lines: &[String], graph_id: &str, entry: usize) {
    assert_eq!(lines.len(), 1, "{lines:?}");
    for part in [
        graph_id.to_owned(),
        format!("entry {entry} of DELPHI_SHADOW_GRAPH_CONVERSATIONS"),
        "reason cancelled_after_claim".to_owned(),
    ] {
        assert!(lines[0].contains(&part), "{part}: {}", lines[0]);
    }
}

/// A person cancels the graph while an executor runs its first node: the
/// node is claimed, every node is cancelled, and the executor confirms its
/// process's exit.
fn person_cancels_running_graph(f: &Fixture, flight: &polis_queue_adapter::shadow::graph::Flight) {
    let mut c = f.superuser();
    let (owner, attempt) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
    let claim: Value = c.query_one("SELECT pd_graph_claim($1,1::smallint,$2::text::uuid,$3::text::uuid,60,'delphi','graph_embed')", &[&flight.env, &owner, &attempt]).unwrap().get(0);
    assert_eq!(claim["outcome"], "owned");
    let job = claim["job_id"].as_str().unwrap().to_owned();
    let epoch: i64 = claim["lease_epoch"].as_str().unwrap().parse().unwrap();
    for n in &flight.nodes {
        let status: Value = c
            .query_one(
                "SELECT pq_job_status($1,$2::text::uuid)",
                &[&flight.env, &n.job_id],
            )
            .unwrap()
            .get(0);
        let version: i64 = status["mgmt_version"].as_str().unwrap().parse().unwrap();
        c.query_one(
            "SELECT pq_cancel($1,$2::text::uuid,$3)",
            &[&flight.env, &n.job_id, &version],
        )
        .unwrap();
    }
    let done: Value = c.query_one("SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'confirm_exit',NULL,true)", &[&flight.env, &job, &owner, &attempt, &epoch]).unwrap().get(0);
    assert_eq!(done["outcome"], "exit_confirmed", "{done}");
}

/// The racing claim's executor ends its attempt for good (a child that
/// refuses at once), before the scheduler's next poll: the node is dead.
fn raced_node_dies(f: &Fixture) {
    let mut c = f.superuser();
    let r = c
        .query_one(
            "SELECT r.job::text, r.owner::text, r.attempt::text, r.epoch, q.env FROM raced_claim r JOIN polis_queue_jobs q ON q.job_id=r.job",
            &[],
        )
        .unwrap();
    let (job, owner, attempt, epoch, env): (String, String, String, i64, String) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4));
    let done: Value = c
        .query_one(
            "SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'permanent','refused',true)",
            &[&env, &job, &owner, &attempt, &epoch],
        )
        .unwrap()
        .get(0);
    assert_eq!(done["outcome"], "dead", "{done}");
}

/// The racing claim's executor finishes its node, as a daemon does: the
/// exit confirmed, the artifact manifest logged, the node finalized as
/// succeeded, before the scheduler's next poll.
fn raced_node_succeeds(f: &Fixture) {
    let mut c = f.superuser();
    let r = c
        .query_one(
            "SELECT r.job::text, r.owner::text, r.attempt::text, r.epoch, q.env, r.claim FROM raced_claim r JOIN polis_queue_jobs q ON q.job_id=r.job",
            &[],
        )
        .unwrap();
    let (job, owner, attempt, epoch, env, claim): (String, String, String, i64, String, Value) =
        (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5));
    c.query_one("SELECT pq_end_attempt($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'confirm_exit',NULL,true)", &[&env, &job, &owner, &attempt, &epoch]).unwrap();
    let payload = "{\"fixture\":true}";
    let manifest = serde_json::json!({"schema":"polis-job-artifact-manifest/1","job_id":job,"run_id":claim["run_id"],"attempt_id":attempt,"stage":"graph_embed","input_sha256":claim["graph_input_sha"],"outcome":"succeeded","output":{"role":"result","schema":"graph_embed/1","payload":payload,"sha256":polis_queue_adapter::jobs::sha256_hex(payload.as_bytes())}}).to_string();
    c.execute("INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2::text::uuid,0,'manifest',$3)", &[&env, &attempt, &manifest]).unwrap();
    let sha = polis_queue_adapter::jobs::sha256_hex(manifest.as_bytes());
    let done: Value = c.query_one("SELECT pd_graph_finalize($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,'unused',$6)", &[&env, &job, &owner, &attempt, &epoch, &sha]).unwrap().get(0);
    assert_eq!(done["outcome"], "succeeded", "{done}");
}

/// The state file is lost (the Delphi box replaced, its volume removed).
fn lose_state_file(cfg: &config::Config) {
    std::fs::remove_file(&cfg.state_path).unwrap();
}

/// Change the text of a conversation's first comment, and so its snapshot.
fn edit_first_comment(f: &Fixture, zid: i32, txt: &str) {
    f.superuser()
        .execute(
            "UPDATE comments SET txt=$2, modified=modified+1 WHERE zid=$1 AND tid=0",
            &[&zid, &txt],
        )
        .unwrap();
}

/// The binary's environment for a graph run, as `graph_config` sets it up.
fn graph_binary_env<'a>(f: &Fixture, list: (&'a str, &'a str)) -> Vec<(String, String)> {
    vec![
        (list.0.to_owned(), list.1.to_owned()),
        ("DELPHI_SHADOW_POLL_SECONDS".into(), "1".into()),
        ("DELPHI_SHADOW_JOB_POLL_SECONDS".into(), "1".into()),
        ("DELPHI_APP_PATH".into(), f.dir.display().to_string()),
        (
            "POLIS_JOBS_PYTHON".into(),
            std::env::var("POLIS_JOBS_TEST_PYTHON").unwrap_or_else(|_| "python3".into()),
        ),
    ]
}

#[test]
fn a_let_go_whose_cancel_raced_a_claim_then_a_lost_state_file_is_one_error_line_and_not_retried() {
    // A graph nothing claimed for ten minutes is let go; an executor's claim
    // lands after the read that found no attempt and before the cancel,
    // which wins. The scheduler watching it knows the cancel was its own
    // (its record names the graph), so the conversation would be admitted
    // again at once. Then the state file is lost before that admission. The
    // next scheduler finds a fully cancelled graph with a claim on record and
    // no record of a let-go: that cannot be told from a person's cancel of a
    // running graph, so the one rule applies: one `Error:` line, counted
    // failed, not admitted again until its snapshot changes, and no hold.
    let f = Fixture::new();
    f.quiet(1101, 25, 1);
    f.quiet(1102, 25, 1);
    graph_catalog(&f);
    let list = ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1101,z1102");
    let cfg = graph_config(&f, &[list]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    assert_eq!(flight.zid, 1101);
    claim_races_the_let_go(&f, Race::CancelWins);
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(graph_states(&f, &flight), ["cancelled"; 4]);
    assert_eq!(attempts_of(&f, &flight), 1, "the racing claim's attempt");
    assert_eq!(unclaimed(&s, &flight.env)["count"], 1, "let go, then");
    confirm_raced_exit(&f);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_raced_let_go_line(&f, &flight.graph_id, 1);
    let record = unclaimed(&s, &flight.env);
    assert_eq!(record["count"], 0, "the claim resets the count: {record}");
    assert_eq!(
        record["graphs"]["1101"]["graph_id"],
        flight.graph_id.as_str()
    );
    assert_forgotten(&s, 1101);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    // The scheduler as its container runs it, from no state file.
    let env = graph_binary_env(&f, list);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (lines, errors) = scheduler_output(
        &f,
        &env,
        |lines| lines.iter().any(|l| l["event"] == "graph_admitted"),
        Duration::from_secs(60),
    );
    for event in [
        "graph_unclaimed",
        "graph_admission_held",
        "graph_let_go_raced",
    ] {
        assert!(
            !lines.iter().any(|l| l["event"] == event),
            "{event}: {lines:?}"
        );
    }
    let found: Vec<String> = errors
        .iter()
        .filter(|l| l.starts_with("Error:"))
        .cloned()
        .collect();
    assert_cancelled_after_claim_line(&found, &flight.graph_id, 1);
    // No hold: the other listed conversation is admitted in that cycle; this
    // one is not admitted again.
    let admitted: Vec<&Value> = lines
        .iter()
        .filter(|l| l["event"] == "graph_admitted")
        .collect();
    assert_eq!(admitted.len(), 1, "{lines:?}");
    assert_eq!(graphs_of(&f, &flight.env, 1102), 1);
    assert_eq!(graphs_of(&f, &flight.env, 1101), 1);
    // The state file that scheduler wrote: counted failed, seen, no hold.
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(s.state.totals.failed, 1);
    assert_eq!(s.state.graph_seen.get(&1101), Some(&flight.digest));
    assert!(
        unclaimed(&s, &flight.env).is_null(),
        "{}",
        unclaimed(&s, &flight.env)
    );
    let other = s.state.graph_flight.clone().expect("the other's graph");
    assert_eq!(other.zid, 1102);
    finish_graph(&f, &other);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "not retried");
    assert!(error_lines(&f).is_empty(), "said once");
    // Until its snapshot changes.
    edit_first_comment(&f, 1101, "generated comment 0 of conversation 1101, edited");
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let again = s
        .state
        .graph_flight
        .clone()
        .expect("a changed snapshot is admitted");
    assert_eq!(again.zid, 1101);
    assert_ne!(again.digest, flight.digest);
    assert_eq!(graphs_of(&f, &flight.env, 1101), 2);
}

#[test]
fn a_let_go_chain_is_learned_from_the_database_when_the_state_file_is_lost() {
    // Two let-gos in a row of one unchanged snapshot, then the state file is
    // lost. The first admission after it must be a new graph at once, named
    // after the chain's last link, not each cancelled graph of the chain
    // answered again and let go again with one hold per link; and the hold
    // after the next let-go must follow the true count of let-gos in a row:
    // since the last claim in the env, not counting a let-go before it.
    let f = Fixture::new();
    f.quiet(1111, 25, 1);
    f.quiet(1112, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1111,z1112")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    // The first conversation is let go once, then claimed and published.
    s.cycle().unwrap();
    let before = let_go_unclaimed(&f, &mut s);
    assert_eq!(before.zid, 1111);
    age_hold(&mut s, &before.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let claimed = s.state.graph_flight.clone().unwrap();
    assert_eq!(claimed.zid, 1111);
    finish_graph(&f, &claimed);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(unclaimed(&s, &before.env)["count"], 0);
    // Then the second is let go twice in a row.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    assert_eq!(first.zid, 1112);
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let second = let_go_unclaimed(&f, &mut s);
    assert_eq!(second.zid, 1112);
    assert_ne!(second.graph_id, first.graph_id);
    assert_eq!(unclaimed(&s, &first.env)["count"], 2);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let third = s.state.graph_flight.clone().expect("admitted at once");
    assert_eq!(
        third.zid, 1112,
        "the published conversation is seen, not admitted"
    );
    assert!(
        third.graph_id != first.graph_id && third.graph_id != second.graph_id,
        "a new graph, not a cancelled one of the chain"
    );
    assert_eq!(third.digest, first.digest, "of the same snapshot");
    assert_eq!(graph_states(&f, &third), ["queued"; 4]);
    let learned = unclaimed(&s, &first.env);
    assert_eq!(
        learned["count"], 2,
        "the chain's count, from the database: {learned}"
    );
    assert_eq!(
        learned["graphs"]["1112"]["graph_id"],
        second.graph_id.as_str()
    );
    let keys = [&first, &second, &third].map(|g| graph_request(&f, g).0);
    assert!(keys[2] != keys[0] && keys[2] != keys[1]);
    // Nothing claims it either: the third let-go in a row holds four hours.
    let third = let_go_unclaimed(&f, &mut s);
    assert_eq!(unclaimed(&s, &first.env)["count"], 3);
    age_hold(&mut s, &first.env, 4 * 3_600_000 - 60_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "four hours, not one");
    age_hold(&mut s, &first.env, 61_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let fourth = s
        .state
        .graph_flight
        .clone()
        .expect("admitted after the hold");
    assert_eq!(fourth.zid, 1112);
    assert_ne!(fourth.graph_id, third.graph_id);
    assert_eq!(graphs_of(&f, &first.env, 1112), 4);
}

#[test]
fn a_claim_on_record_ends_the_run_of_let_gos_the_database_counts_after_a_lost_state_file() {
    // One conversation's graph is cancelled by a person while it runs (a
    // claim); then the other's graph is let go as unclaimed: one let-go in a
    // row since the claim, in the state. When the state file is lost, the
    // count read from the database must stop at the claimed graph, as the
    // state's count did, and the hold after the next let-go follow it.
    let f = Fixture::new();
    f.quiet(1221, 25, 1);
    f.quiet(1222, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1221,z1222")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let claimed = s.state.graph_flight.clone().unwrap();
    assert_eq!(claimed.zid, 1221);
    person_cancels_running_graph(&f, &claimed);
    for _ in 0..5 {
        if s.state.graph_flight.as_ref().map(|g| g.zid) == Some(1222) {
            break;
        }
        s.rest_until_ms = 0;
        s.cycle().unwrap();
    }
    let first = let_go_unclaimed(&f, &mut s);
    assert_eq!(first.zid, 1222);
    assert_eq!(unclaimed(&s, &first.env)["count"], 1);
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let second = s.state.graph_flight.clone().expect("a new graph at once");
    assert_eq!(second.zid, 1222);
    assert_ne!(second.graph_id, first.graph_id);
    let learned = unclaimed(&s, &first.env);
    assert_eq!(
        learned["count"], 1,
        "one let-go since the claim, from the database: {learned}"
    );
    // Nothing claims it either: the second let-go in a row holds two hours.
    let_go_unclaimed(&f, &mut s);
    assert_eq!(unclaimed(&s, &first.env)["count"], 2);
    age_hold(&mut s, &first.env, 2 * 3_600_000 - 60_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "two hours, not one");
    age_hold(&mut s, &first.env, 61_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let third = s
        .state
        .graph_flight
        .clone()
        .expect("admitted after the hold");
    assert_eq!(third.zid, 1222);
}

#[test]
fn a_let_go_dropped_from_the_bounded_record_is_learned_from_the_database() {
    // The record keeps at most 256 conversations per env; one dropped from
    // it (here: its entry removed from the state file, as the bound removes
    // it) must not walk its chain again when its hold ends.
    let f = Fixture::new();
    f.quiet(1121, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1121")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let second = let_go_unclaimed(&f, &mut s);
    let mut v = serde_json::to_value(&s.state).unwrap();
    v["graph_unclaimed"][&first.env]["graphs"]
        .as_object_mut()
        .unwrap()
        .remove("1121");
    s.state = serde_json::from_value(v).unwrap();
    // The env's hold stands (the record itself is kept): two hours.
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(
        s.state.graph_flight.is_none(),
        "two hours after a second in a row"
    );
    age_hold(&mut s, &first.env, 3_600_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let third = s
        .state
        .graph_flight
        .clone()
        .expect("admitted when the hold ends");
    assert!(
        third.graph_id != first.graph_id && third.graph_id != second.graph_id,
        "a new graph, not a cancelled one of the chain"
    );
    let learned = unclaimed(&s, &first.env);
    assert_eq!(learned["count"], 2, "the record's count stands: {learned}");
    assert_eq!(
        learned["graphs"]["1121"]["graph_id"],
        second.graph_id.as_str()
    );
    finish_graph(&f, &third);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(served(&f, &third)["generation"], 1);
    assert_eq!(graphs_of(&f, &first.env, 1121), 3);
}

#[test]
fn a_snapshot_let_go_that_changes_is_let_go_again_and_comes_back_is_a_new_graph_at_once() {
    // The record holds one let-go graph per conversation, so the later
    // snapshot's let-go replaces the earlier one's. When the earlier
    // snapshot comes back, its chain's end is read from the database.
    let f = Fixture::new();
    f.quiet(1131, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1131")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    edit_first_comment(&f, 1131, "generated comment 0 of conversation 1131, edited");
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let changed = let_go_unclaimed(&f, &mut s);
    assert_ne!(changed.digest, first.digest, "another snapshot");
    let held = unclaimed(&s, &first.env);
    assert_eq!(
        held["graphs"]["1131"]["graph_id"],
        changed.graph_id.as_str()
    );
    // The earlier snapshot comes back.
    edit_first_comment(&f, 1131, "generated comment 0 of conversation 1131");
    age_hold(&mut s, &first.env, 7_201_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let back = s
        .state
        .graph_flight
        .clone()
        .expect("admitted when the hold ends");
    assert_eq!(back.digest, first.digest, "the earlier snapshot");
    assert!(
        back.graph_id != first.graph_id && back.graph_id != changed.graph_id,
        "a new graph, not the earlier snapshot's cancelled one"
    );
    assert_eq!(graph_states(&f, &back), ["queued"; 4]);
    assert_eq!(
        unclaimed(&s, &first.env)["graphs"]["1131"]["graph_id"],
        first.graph_id.as_str()
    );
    assert_eq!(graphs_of(&f, &first.env, 1131), 3);
}

#[test]
fn a_claim_that_beats_the_cancel_of_the_let_go_graph_resets_the_count_and_holds_nothing() {
    // The executor's claim lands between the cancel's read of the node's
    // version and the cancel, which loses: the let-go graph's node runs.
    // That is a claim seen in the env: the count goes to zero at once, and a
    // count of zero holds nothing, though the let-go was a moment ago. The
    // cancel was the scheduler's own, so the conversation is admitted again
    // at once as a new graph; one line says so.
    let f = Fixture::new();
    f.quiet(1141, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1141")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    claim_races_the_let_go(&f, Race::ClaimWins);
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(unclaimed(&s, &flight.env)["count"], 1, "let go");
    let states = graph_states(&f, &flight);
    assert_eq!(
        states.iter().filter(|st| *st == "running").count(),
        1,
        "{states:?}"
    );
    assert_eq!(
        states.iter().filter(|st| *st == "cancelled").count(),
        3,
        "{states:?}"
    );
    s.cycle().unwrap();
    assert_eq!(
        unclaimed(&s, &flight.env)["count"],
        0,
        "the claim resets the count"
    );
    assert_eq!(graph_states(&f, &flight), ["cancelled"; 4]);
    confirm_raced_exit(&f);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_raced_let_go_line(&f, &flight.graph_id, 1);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let next = s
        .state
        .graph_flight
        .clone()
        .expect("no hold at a count of zero");
    assert_ne!(next.graph_id, flight.graph_id);
    assert_eq!(next.digest, flight.digest);
}

#[test]
fn a_let_go_whose_claim_beat_its_cancel_and_whose_node_then_died_is_an_ordinary_failure_and_holds_nothing()
 {
    // The review's forced case: G0 is let go as unclaimed; G1, admitted
    // after it, is let go too, but an executor's claim beats G1's cancel and
    // the node it claimed dies before the next poll. G1 does not end fully
    // cancelled, so it is not the snapshot's chain end. The executor ran it
    // and it died: an ordinary failure, counted failed, its snapshot not
    // admitted again until it changes, no hold, no record naming it, and no
    // `Error:` line (the node's own line says it died).
    let f = Fixture::new();
    f.quiet(1191, 25, 1);
    f.quiet(1192, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1191,z1192")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let g0 = let_go_unclaimed(&f, &mut s);
    assert_eq!(g0.zid, 1191);
    age_hold(&mut s, &g0.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let g1 = s.state.graph_flight.clone().expect("G1 admitted after G0");
    assert_eq!((g1.zid, g1.digest.as_str()), (1191, g0.digest.as_str()));
    assert_ne!(g1.graph_id, g0.graph_id);
    claim_races_the_let_go(&f, Race::ClaimWins);
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(unclaimed(&s, &g1.env)["count"], 2, "let go, then");
    raced_node_dies(&f);
    for _ in 0..5 {
        if s.state.graph_flight.is_none() {
            break;
        }
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    let mut states = graph_states(&f, &g1);
    states.sort();
    assert_eq!(states, ["cancelled", "cancelled", "cancelled", "dead"]);
    let lines = new_lines(&f);
    assert!(!lines.iter().any(|l| l.starts_with("Error:")), "{lines:?}");
    assert!(events(&lines, "graph_let_go_raced").is_empty(), "{lines:?}");
    assert_eq!(s.state.totals.failed, 2, "G0 and G1");
    assert_eq!(s.state.graph_seen.get(&1191), Some(&g1.digest));
    let record = unclaimed(&s, &g1.env);
    assert_eq!(record["count"], 0, "{record}");
    assert!(record["graphs"]["1191"].is_null(), "{record}");
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let next = s.state.graph_flight.clone().expect("no hold");
    assert_eq!(next.zid, 1192, "the other conversation, at once");
    finish_graph(&f, &next);
    s.cycle().unwrap();
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(
        s.state.graph_flight.is_none(),
        "G1's snapshot is not retried"
    );
    assert_eq!(graphs_of(&f, &g1.env, 1191), 2);
    assert!(error_lines(&f).is_empty());
}

#[test]
fn a_let_go_whose_claim_beat_its_cancel_and_whose_node_then_succeeded_is_admitted_again_at_once() {
    // As above, but the node the executor claimed succeeds before the next
    // poll. The cancel was the scheduler's own and the executor exists: the
    // conversation is admitted again at once as a new graph, with no hold.
    // G1 is not fully cancelled, so the snapshot's newest fully cancelled
    // graph is the older G0; the key must still name G1, the record's, or
    // the admission would be answered with G1 itself. And G1 has a node that
    // ran, so recovery's read of the snapshots that ran must not remember
    // the snapshot as seen while the record names it as let go.
    let f = Fixture::new();
    f.quiet(1231, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1231")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let g0 = let_go_unclaimed(&f, &mut s);
    age_hold(&mut s, &g0.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let g1 = s.state.graph_flight.clone().expect("G1 admitted after G0");
    assert_eq!(g1.digest, g0.digest);
    claim_races_the_let_go(&f, Race::ClaimWins);
    s.state.graph_flight.as_mut().unwrap().admitted_at_ms -= 601_000;
    s.cycle().unwrap();
    assert_eq!(unclaimed(&s, &g1.env)["count"], 2, "let go, then");
    raced_node_succeeds(&f);
    for _ in 0..5 {
        if s.state.graph_flight.is_none() {
            break;
        }
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    let mut states = graph_states(&f, &g1);
    states.sort();
    assert_eq!(states, ["cancelled", "cancelled", "cancelled", "succeeded"]);
    assert_raced_let_go_line(&f, &g1.graph_id, 1);
    let record = unclaimed(&s, &g1.env);
    assert_eq!(record["count"], 0, "{record}");
    assert_eq!(record["graphs"]["1231"]["graph_id"], g1.graph_id.as_str());
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let g2 = s
        .state
        .graph_flight
        .clone()
        .expect("admitted again, at once");
    assert!(
        g2.graph_id != g0.graph_id && g2.graph_id != g1.graph_id,
        "a new graph, not G1 answered again"
    );
    assert_eq!(g2.digest, g1.digest);
    assert_eq!(graph_states(&f, &g2), ["queued"; 4]);
    assert_eq!(graphs_of(&f, &g1.env, 1231), 3);
}

#[test]
fn a_returning_snapshot_names_only_its_own_let_go_graph_in_its_key() {
    // Snapshot one is let go; snapshot two runs and its publication is given
    // up; snapshot three is let go, so the record names snapshot three's
    // graph. When snapshot two comes back, its admission key must be its
    // own (it is answered with its finished graph, and nothing is computed
    // again), whatever graph the record names for another snapshot of the
    // conversation. (That graph cannot be published now: snapshot three's
    // newer graph supersedes it, as `pd_graph_publish` requires.)
    let f = Fixture::new();
    f.quiet(1151, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1151")]);
    let two = "generated comment 0 of conversation 1151, two";
    let three = "generated comment 0 of conversation 1151, three";
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let first = let_go_unclaimed(&f, &mut s);
    edit_first_comment(&f, 1151, two);
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let ran = s.state.graph_flight.clone().unwrap();
    assert_ne!(ran.digest, first.digest);
    finish_graph(&f, &ran);
    publication_fails_first(&f, 1_000_000);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    assert_eq!(publish_calls(&f), 3, "given up");
    edit_first_comment(&f, 1151, three);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let third = let_go_unclaimed(&f, &mut s);
    assert!(third.digest != ran.digest && third.digest != first.digest);
    assert_eq!(
        unclaimed(&s, &first.env)["graphs"]["1151"]["graph_id"],
        third.graph_id.as_str()
    );
    publication_restored(&f);
    edit_first_comment(&f, 1151, two);
    age_hold(&mut s, &first.env, 3_601_000);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(ran.graph_id.clone()),
        "its own finished graph, not a new one"
    );
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(attempts_of(&f, &ran), 4, "nothing computed twice");
    assert_eq!(graphs_of(&f, &first.env, 1151), 3);
}

#[test]
fn a_graph_cancelled_after_a_claim_while_watched_is_counted_failed_and_not_let_go() {
    // Claimed, then cancelled by a person while its first node runs: the
    // scheduler watching it has the whole story. It is a failure, not a
    // graph nothing claimed: not let go, its snapshot remembered as seen.
    let f = Fixture::new();
    f.quiet(1161, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1161")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    person_cancels_running_graph(&f, &flight);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    assert_eq!(s.state.totals.failed, 1);
    assert!(unclaimed(&s, &flight.env).is_null(), "not let go");
    assert_eq!(s.state.graph_seen.get(&1161), Some(&flight.digest), "seen");
    assert_cancelled_after_claim_line(&error_lines(&f), &flight.graph_id, 1);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(graphs_of(&f, &flight.env, 1161), 1);
    assert!(error_lines(&f).is_empty(), "said once");
}

#[test]
fn a_person_cancelling_a_running_graph_then_a_lost_state_file_holds_up_no_other_conversation() {
    // The review's scenario: a person cancels a running graph, the state
    // file is lost, and the next scheduler finds the graph in the database.
    // It must say so, count it failed and leave it (the person's cancel
    // stands), and must not hold the graph env: the unrelated conversation,
    // listed by then, is admitted in that same cycle. The first entry of the
    // list names no conversation, so the cancelled one is entry 2.
    let f = Fixture::new();
    f.quiet(1201, 25, 1);
    f.quiet(1202, 25, 1);
    graph_catalog(&f);
    let before = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1200,z1201")]);
    let cfg = graph_config(
        &f,
        &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1200,z1201,z1202")],
    );
    assert_eq!(before.state_path, cfg.state_path);
    let mut s = Scheduler::new(&before).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    assert_eq!(flight.zid, 1201);
    person_cancels_running_graph(&f, &flight);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    assert_cancelled_after_claim_line(&error_lines(&f), &flight.graph_id, 2);
    s.state.save(&before.state_path).unwrap();
    drop(s);
    lose_state_file(&cfg);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert_cancelled_after_claim_line(&error_lines(&f), &flight.graph_id, 2);
    assert_eq!(s.state.totals.failed, 1, "counted failed");
    assert_eq!(s.state.graph_seen.get(&1201), Some(&flight.digest));
    assert!(unclaimed(&s, &flight.env).is_null(), "no hold");
    let other = s
        .state
        .graph_flight
        .clone()
        .expect("the unrelated conversation, in the same cycle");
    assert_eq!(other.zid, 1202);
    finish_graph(&f, &other);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    // Nor later: no clock is waiting to admit it again; the cancel stands.
    for _ in 0..2 {
        s.rest_until_ms = 0;
        s.cycle().unwrap();
        assert!(s.state.graph_flight.is_none(), "not retried");
    }
    assert!(error_lines(&f).is_empty(), "said once per finding");
    assert_eq!(graphs_of(&f, &flight.env, 1201), 1);
}

#[test]
fn a_graph_cancelled_after_a_claim_is_said_once_though_an_older_snapshot_of_it_ran() {
    // The conversation's older snapshot ran and was published; its newer
    // snapshot's graph is cancelled by a person while it runs. Recovery's
    // read of the snapshots that ran finds only the older one, so the state's
    // record that the newer one was seen must stand: a new code version
    // reconsiders the conversation and must neither retry the cancelled
    // snapshot nor say it again.
    let f = Fixture::new();
    f.quiet(1211, 25, 1);
    graph_catalog(&f);
    let mut cfg = graph_config(&f, &[("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1211")]);
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let older = s.state.graph_flight.clone().unwrap();
    finish_graph(&f, &older);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    edit_first_comment(&f, 1211, "generated comment 0 of conversation 1211, edited");
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    assert_ne!(flight.digest, older.digest);
    person_cancels_running_graph(&f, &flight);
    for _ in 0..3 {
        s.cycle().unwrap();
    }
    assert!(s.state.graph_flight.is_none());
    assert_cancelled_after_claim_line(&error_lines(&f), &flight.graph_id, 1);
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    s.state.save(&cfg.state_path).unwrap();
    drop(s);
    cfg.code_version = "fedcba9876543210fedcba9876543210fedcba98".into();
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none(), "not retried");
    assert!(error_lines(&f).is_empty(), "said once");
    assert_eq!(s.state.totals.failed, 1);
    assert_eq!(graphs_of(&f, &flight.env, 1211), 2);
}

#[test]
fn an_admission_error_after_the_admission_committed_admits_no_full_pipeline_run_and_recovers_the_graph()
 {
    // The graph admission commits and the scheduler's next read of it fails:
    // the cycle's admission is an error, but the graph exists. The full
    // pipeline must not be admitted in that cycle (one run at a time), and
    // the graph must be taken up as the flight.
    let f = Fixture::new();
    f.quiet(1171, 25, 1);
    f.quiet(1172, 25, 1);
    graph_catalog(&f);
    let cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1171"),
            ("DELPHI_SHADOW_BENCHMARK", "z1172"),
        ],
    );
    f.superuser().batch_execute("CREATE SEQUENCE view_calls; ALTER FUNCTION pd_graph_view(text,uuid) RENAME TO view_before_failure;
        CREATE FUNCTION pd_graph_view(text,uuid) RETURNS jsonb LANGUAGE plpgsql SECURITY DEFINER AS $$
        BEGIN IF nextval('view_calls')=1 THEN RAISE EXCEPTION 'view unavailable' USING ERRCODE='40001'; END IF;
        RETURN view_before_failure($1,$2); END $$;
        GRANT EXECUTE ON FUNCTION pd_graph_view(text,uuid) TO polis_queue_executor;").unwrap();
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let env = cfg.graph.as_ref().unwrap().env.clone();
    assert_eq!(graphs_of(&f, &env, 1171), 1, "the admission committed");
    let views: i64 = f
        .superuser()
        .query_one("SELECT last_value FROM view_calls", &[])
        .unwrap()
        .get(0);
    assert_eq!(views, 1, "the read after it failed");
    assert!(
        s.state.in_flight.is_none(),
        "no full-pipeline run that cycle"
    );
    let flight = s.state.graph_flight.clone().expect("the graph recovered");
    assert_eq!(flight.zid, 1171);
    assert_eq!(flight.nodes.len(), 4);
    // It is watched to its end like any graph.
    finish_graph(&f, &flight);
    s.cycle().unwrap();
    assert_eq!(s.state.totals.succeeded, 1);
    assert_eq!(served(&f, &flight)["generation"], 1);
}

#[test]
fn a_restart_from_a_state_file_with_only_the_recovery_env_and_the_list_empty_finds_the_graph() {
    // The scheduler writes the graph env to its state file before its first
    // admission; then the admission commits and the process stops before
    // the cycle's state is written. Restarted with the list emptied (as a
    // deploy that refused the executor composes it), it must still find the
    // graph, and keep the full pipeline off its conversation.
    let f = Fixture::new();
    f.quiet(1181, 25, 1);
    f.quiet(1182, 25, 1);
    graph_catalog(&f);
    let mut cfg = graph_config(
        &f,
        &[
            ("DELPHI_SHADOW_GRAPH_CONVERSATIONS", "z1181"),
            ("DELPHI_SHADOW_BENCHMARK", "z1181,z1182"),
        ],
    );
    let env = cfg.graph.as_ref().unwrap().env.clone();
    let mut s = Scheduler::new(&cfg).unwrap();
    s.cycle().unwrap();
    let flight = s.state.graph_flight.clone().unwrap();
    drop(s);
    let saved: Value = serde_json::from_slice(&std::fs::read(&cfg.state_path).unwrap()).unwrap();
    assert_eq!(saved["graph_recovery_envs"], serde_json::json!([env]));
    assert!(saved.get("graph_flight").is_none(), "{saved}");
    cfg.graph = None;
    let mut s = Scheduler::new(&cfg).unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone()),
        "found from the recovery env alone"
    );
    s.cycle().unwrap();
    assert_eq!(
        s.state.graph_flight.as_ref().map(|g| g.graph_id.clone()),
        Some(flight.graph_id.clone())
    );
    assert!(s.state.in_flight.is_none());
    finish_graph(&f, &flight);
    s.cycle().unwrap();
    assert!(s.state.graph_flight.is_none());
    assert_eq!(s.state.totals.succeeded, 1);
    // Then the full pipeline goes on, the graph's scope released.
    s.rest_until_ms = 0;
    s.cycle().unwrap();
    assert!(s.state.in_flight.is_some());
}

#[test]
fn fixture_releases_its_database_and_login() {
    let f = Fixture::new();
    let (database, login) = (f.name.clone(), f.login.clone());
    drop(f);
    let row = Client::connect(&admin_url(), NoTls)
        .unwrap()
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_database WHERE datname=$1),
                    EXISTS (SELECT FROM pg_roles WHERE rolname=$2)",
            &[&database, &login],
        )
        .unwrap();
    assert_eq!(
        (row.get::<_, bool>(0), row.get::<_, bool>(1)),
        (false, false)
    );
}
