//! The participation path while the comment scores program and the math worker
//! run at their caps together: the loaded series of the math worker's own test
//! (`../../tests/math_participation_load.rs`, included here whole: its data,
//! statements, windows and bounds), with the real program
//! `polis-routing-jobs` running as a process through each loaded window.
//!
//! It is at its cap: it runs one job at a time, and its label's update number
//! moves every `EVERY`, faster than a job runs, so a job is always due and the
//! program never waits for its poll. Its jobs follow its pace: after each piece
//! of its database work it waits three times as long as that took (the default
//! of `POLIS_JOBS_DATABASE_PACE`), so how many it runs depends on how fast the
//! database answers it. The document it reads is the one the
//! series builds at the conversation's full size (a score per comment, the
//! groups), under a label of its own, so the math worker's updates and the
//! next-comment reads are the same as without it. Each job stores its capture,
//! its record and its result, and each result sends a `NOTIFY` that a session
//! here listens for, as a web server would.
//!
//! Asserted beside the series' own bounds, for each phase: the program ran more
//! jobs than one that waited for its poll after each of them could; every job it took succeeded; one notice was received for each stored result; it logged no
//! refusal, no failed admission and no notice it could not send; it ended by
//! itself on SIGTERM with exit code 0. Printed: the jobs, and the largest of
//! samples taken about once a second of the program's resident size and of the
//! connections the two programs hold. A job is shorter than a second, so a
//! sample can miss its peak.
//!
//! Ignored by default. The export, the database and the box are those of the
//! included file's header; then, from queue-rs: `ulimit -n 10240;
//! POLIS_JOBS_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:5499/queue_acceptance
//! POLIS_MATH_LOAD_EXPORT=<the folder> POLIS_MATH_LOAD_SECONDS=120 cargo test --locked --release
//! -p polis-math-routing --features jobs-integration --test participation_load -- --ignored --exact
//! participation_is_answered_as_when_idle_while_both_workers_run_at_their_caps --nocapture`.
//! (Without `--exact` and the name, the included file's own series runs too.)
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../tests/math_participation_load.rs"]
mod load;

use load::{Site, report};
use polis_math_routing::{KIND, program};
use polis_routing_draw::chain::NOTIFY_CHANNEL;
use polis_routing_plan::RuleConfig;
use postgres::{Client, NoTls, fallible_iterator::FallibleIterator};
use std::{
    io::Read as _,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// How often the label's update number moves: more often than a job runs.
const EVERY: Duration = Duration::from_millis(10);
/// How long the program waits when nothing is due. At its cap it never does.
const POLL_SECONDS: u32 = 10;

/// The program as a process, killed however the test ends.
struct Program(Child);

impl Program {
    fn start(site: &Site) -> Self {
        Self(
            Command::new(env!("CARGO_BIN_EXE_polis-routing-jobs"))
                .env_clear()
                .env(program::ENV_SWITCH, "1")
                .env("QUEUE_DATABASE_URL", &site.login)
                .env("QUEUE_ENV", site.env)
                .env("POLIS_JOBS_TRANSPORT", "loopback")
                .env("POLIS_JOBS_POLL_SECONDS", POLL_SECONDS.to_string())
                .env("POLIS_JOBS_ROUTING_CONVERSATIONS", site.zid.to_string())
                .env(
                    "POLIS_JOBS_ROUTING_RULES",
                    RuleConfig::StoredWeights1.to_plain(),
                )
                .env("POLIS_JOBS_ROUTING_MATH_ENV", site.label)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }

    fn pid(&self) -> String {
        self.0.id().to_string()
    }

    /// Its resident size now, in KiB; 0 when it cannot be read.
    fn rss_kib(&self) -> u64 {
        Command::new("ps")
            .args(["-o", "rss=", "-p", &self.pid()])
            .output()
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .unwrap_or(0)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How many stored results the program has, and how many of its jobs are in
/// any state but succeeded, queued or running.
fn stored(su: &mut Client, site: &Site) -> (i64, i64) {
    let row = su
        .query_one(
            "SELECT (SELECT count(*) FROM math_job_results r JOIN math_job_chains c
                       ON c.env=r.env AND c.root_job_id=r.root_job_id
                      WHERE r.env=$1 AND c.kind=$2),
                    (SELECT count(*) FROM math_job_admissions a JOIN math_job_chains c
                       ON c.env=a.env AND c.root_job_id=a.root_job_id
                       JOIN polis_queue_jobs q ON q.env=a.env AND q.job_id=a.job_id
                      WHERE a.env=$1 AND c.kind=$2
                        AND q.state NOT IN ('succeeded','queued','running'))",
            &[&site.env, &KIND.name()],
        )
        .unwrap();
    (row.get(0), row.get(1))
}

/// Runs the program through one loaded window, at its cap.
fn scores_at_their_cap(site: &Site, phase: &str, running: &AtomicBool) -> Vec<String> {
    let mut su = Client::connect(&site.superuser, NoTls).unwrap();
    let mut listener = Client::connect(&site.superuser, NoTls).unwrap();
    listener
        .batch_execute(&format!("LISTEN {NOTIFY_CHANNEL}"))
        .unwrap();
    let (before, _) = stored(&mut su, site);
    let mut program = Program::start(site);
    let mut err = program.0.stderr.take().unwrap();
    let log = thread::spawn(move || {
        let mut log = String::new();
        err.read_to_string(&mut log).unwrap();
        log
    });
    let started = Instant::now();
    let (mut updates, mut notices, mut rss, mut connections) = (0u64, 0i64, 0u64, 0i64);
    let mut looked = Instant::now();
    while running.load(Ordering::Relaxed) {
        su.execute(
            "UPDATE math_main SET math_tick=math_tick+1, modified=modified+1
             WHERE zid=$1 AND math_env=$2",
            &[&site.zid, &site.label],
        )
        .unwrap();
        updates += 1;
        while let Some(n) = listener.notifications().iter().next().unwrap() {
            notices += i64::from(n.channel() == NOTIFY_CHANNEL);
        }
        if looked.elapsed() > Duration::from_secs(1) {
            looked = Instant::now();
            rss = rss.max(program.rss_kib());
            let now: i64 = su
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity
                      WHERE datname=current_database() AND application_name='polis-jobs/1'",
                    &[],
                )
                .unwrap()
                .get(0);
            connections = connections.max(now);
        }
        thread::sleep(EVERY);
    }
    let elapsed = started.elapsed().as_secs_f64();
    // SIGTERM: it finishes the job it is in and exits 0.
    let _ = Command::new("kill")
        .args(["-TERM", &program.pid()])
        .status();
    let code = program.0.wait().unwrap().code();
    let log = log.join().unwrap();
    let (after, failed) = stored(&mut su, site);
    let jobs = after - before;
    let patience = Instant::now();
    while notices < jobs && patience.elapsed() < Duration::from_secs(5) {
        let next = listener
            .notifications()
            .timeout_iter(Duration::from_secs(1))
            .next()
            .unwrap();
        notices += i64::from(next.is_some());
    }
    report(format!(
        "{phase} scores: window_s={elapsed:.1}; updates={updates}; jobs={jobs}; jobs_per_s={:.1}; notices={notices}; failed={failed}; sampled_rss_mib={:.0}; sampled_connections={connections}; exit={code:?}",
        jobs as f64 / elapsed,
        rss as f64 / 1024.0,
    ));
    let mut wrong = vec![];
    // One job at the start and one after each poll is what a program that
    // waited for its poll would run. The paced one waits less than that.
    if jobs as f64 <= 1.0 + elapsed / f64::from(POLL_SECONDS) {
        wrong.push(format!(
            "{phase}: the scores program ran {jobs} jobs in {elapsed:.0} s: it was not at its cap"
        ));
    }
    if failed != 0 || notices != jobs || code != Some(0) {
        wrong.push(format!(
            "{phase}: of the scores program's {jobs} jobs, {failed} failed and {notices} sent a notice; exit {code:?}"
        ));
    }
    for line in log.lines() {
        if ["refused", "failed", "notice not", "stopped:", "error"]
            .iter()
            .any(|bad| line.contains(bad))
        {
            wrong.push(format!("{phase}: the scores program logged: {line}"));
        }
    }
    wrong
}

#[test]
#[ignore = "the loaded series with the scores program: needs POLIS_MATH_LOAD_EXPORT (the pinned public export), PostgreSQL on disk and a quiet box; run by hand with --ignored (see the header)"]
fn participation_is_answered_as_when_idle_while_both_workers_run_at_their_caps() {
    load::series(Some(&scores_at_their_cap));
}

#[test]
#[ignore = "released workers with vote, comment and next-comment SQL: disk-backed PostgreSQL and a quiet host; ci/math-joint-load.sh"]
fn participation_is_answered_with_released_workers_separately_and_together() {
    load::joint::series(
        env!("CARGO_BIN_EXE_polis-routing-jobs"),
        &RuleConfig::StoredWeights1.to_plain(),
    );
}
