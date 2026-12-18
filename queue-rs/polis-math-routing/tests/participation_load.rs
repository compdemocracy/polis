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

// Admission and cold input load, independent of the scoring implementation.
// Use the real routing program's admission, queue, lease and pace. The test
// step completes only after rebuilding the pinned lists without a cache.
mod paired {
    use super::*;
    use anyhow::{Result, anyhow, ensure};
    use polis_math_routing::{
        capture, decode,
        embeddings::{self, GRANITE},
        settings,
    };
    use polis_pca_kmeans::votes::{StorageConvention, VoteChoice};
    use polis_queue_adapter::{
        job_graph_contract::{Capability, Image, registry},
        jobs::{
            admission,
            math::{
                self, Program as _, Step, StepFailure, Steps,
                store::{JobContext, Output},
            },
        },
        math::sha256_hex,
        shadow::graph,
    };
    use polis_routing_plan::{DivisiveGicParams, SourceLimits};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use uuid::Uuid;

    const SHADOW: &str = "shadow-test";
    const SCORES: &str = "paired-test";
    const ZID: i32 = 7;
    const LABEL: &str = "paired";
    const N: i32 = 128;

    // Publish the narrative at the end of the shadow graph. Its own batch
    // has no vectors. The receipt must follow the sealed input edges.
    fn publish(db: &mut Client) -> Result<()> {
        let snap = graph::Snapshot {
            ids: (0..i64::from(N)).collect(),
            texts: (0..N).map(|i| i.to_string()).collect(),
            digest: "d".repeat(64),
        };
        let hash: String = db
            .query_one(
                "SELECT public.pd_graph_hash($1)",
                &[&json!({"texts":snap.texts})],
            )?
            .try_get(0)?;
        let image = Image {
            code: "a".repeat(40),
            runtime: "test".into(),
            implementations: registry()
                .map_err(anyhow::Error::msg)?
                .iter()
                .map(|r| Capability {
                    step: r.step,
                    model: r.model.clone(),
                    adapter_sha256: "b".repeat(64),
                })
                .collect(),
        };
        let spec = graph::spec(
            &snap,
            &hash,
            &json!({"model":GRANITE,"code":image.code,"runtime":image.runtime,
            "adapter_sha256":"b".repeat(64),"model_sha256":"c".repeat(64)}),
        )?;
        let graph = admission::admit(
            db,
            SHADOW,
            ZID,
            &graph::scope(ZID),
            "test",
            spec,
            &image,
            None,
        )?;
        let id = Uuid::parse_str(graph["graph_id"].as_str().ok_or_else(|| anyhow!("graph"))?)?;
        for stage in graph::STAGES {
            let owner = Uuid::new_v4();
            let attempt = Uuid::new_v4();
            let claim: Value = db
                .query_one(
                    "SELECT public.pd_graph_claim($1,1::smallint,$2,$3,900,'delphi',$4)",
                    &[&SHADOW, &owner, &attempt, &stage],
                )?
                .try_get(0)?;
            ensure!(claim["outcome"] == "owned", "claim {stage}");
            let job = Uuid::parse_str(claim["job_id"].as_str().ok_or_else(|| anyhow!("job"))?)?;
            let epoch = claim["lease_epoch"]
                .as_str()
                .ok_or_else(|| anyhow!("lease"))?
                .parse::<i64>()?;
            let token: &[&(dyn postgres::types::ToSql + Sync)] =
                &[&SHADOW, &job, &owner, &attempt, &epoch];
            let payload = if stage == "graph_embed" {
                db.query_one("SELECT public.pd_embedding_put($1,$2,$3,$4,$5,$6,
                    ARRAY(SELECT generate_series(0,$7::int-1)),
                    ARRAY(SELECT sha256(convert_to(i::text,'UTF8')) FROM generate_series(0,$7::int-1) i),
                    array_fill(1::real,ARRAY[$7::int,384]))",
                    &[&SHADOW,&job,&owner,&attempt,&epoch,&GRANITE,&N])?;
                db.query_one(
                    "SELECT public.pd_embedding_close($1,$2,$3,$4,$5,$6)",
                    &[&SHADOW, &job, &owner, &attempt, &epoch, &GRANITE],
                )?;
                let results: Value = db
                    .query_one("SELECT public.pd_result_seal($1,$2,$3,$4,$5)", token)?
                    .try_get(0)?;
                json!({"results":results}).to_string()
            } else {
                "{}".into()
            };
            let line=json!({"schema":"polis-job-artifact-manifest/1","job_id":job.to_string(),"run_id":claim["run_id"],
                "attempt_id":attempt.to_string(),"stage":stage,"input_sha256":claim["graph_input_sha"],"outcome":"succeeded",
                "output":{"role":"result","schema":format!("{stage}/1"),"payload":payload,
                "sha256":sha256_hex(payload.as_bytes())}}).to_string();
            db.execute(
                "INSERT INTO public.polis_queue_logs(env,attempt_id,seq,stream,line)
                VALUES($1,$2,0,'manifest',$3)",
                &[&SHADOW, &attempt, &line],
            )?;
            db.query_one(
                "SELECT public.pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL,true)",
                token,
            )?;
            let done: Value = db
                .query_one(
                    "SELECT public.pd_graph_finalize($1,$2,$3,$4,$5,'test',$6)",
                    &[
                        &SHADOW,
                        &job,
                        &owner,
                        &attempt,
                        &epoch,
                        &sha256_hex(line.as_bytes()),
                    ],
                )?
                .try_get(0)?;
            ensure!(done["outcome"] == "succeeded", "finish {stage}");
            if stage == "graph_narrative" {
                let served: Value = db
                    .query_one(
                        "SELECT public.pd_graph_publish($1,$2,$3,0)",
                        &[&SHADOW, &id, &job],
                    )?
                    .try_get(0)?;
                ensure!(served["outcome"] == "published", "publish");
            }
        }
        Ok(())
    }

    // Fill both component rows and the cell budget. Of the fitted ids,
    // only the 128 currently visible ones need neighbours. Stored group
    // counts still include hidden comments, including their zero cells.
    fn document(large: bool) -> Value {
        let (width, cells, size) = if large {
            (40_000, 20_000, 19_995)
        } else {
            (N as usize, 100, 50)
        };
        let votes = (0..cells)
            .map(|tid| {
                let n = if tid < 100 { 50 } else { 0 };
                (tid.to_string(), json!({"A":n,"D":0,"S":n}))
            })
            .collect::<serde_json::Map<_, _>>();
        let first = (0..50).chain(100..size + 50).collect::<Vec<_>>();
        let second = (50..100).chain(size + 50..2 * size).collect::<Vec<_>>();
        json!({
            "base-clusters":{"id":[10,11],"members":[first,second]},
            "group-clusters":[{"id":7,"members":[10]},{"id":8,"members":[11]}],
            "group-votes":{"7":{"n-members":size,"votes":votes},"8":{"n-members":size,"votes":votes}},
            "tids":(0..width).rev().collect::<Vec<_>>(),
            "pca":{"comps":[vec![0.1234567890123456;width],vec![-0.1234567890123456;width]]}
        })
    }

    fn seed(db: &mut Client, large: bool) -> Result<()> {
        db.execute(
            "INSERT INTO conversations(zid,owner,topic) SELECT $1,max(uid),'fixture' FROM users
                    ON CONFLICT (zid) DO NOTHING",
            &[&ZID],
        )?;
        db.execute(
            "INSERT INTO participants(zid,uid) SELECT $1,max(uid) FROM users",
            &[&ZID],
        )?;
        db.execute("INSERT INTO comments(zid,pid,uid,txt,mod,velocity,active,is_meta)
            SELECT $1,0,(SELECT max(uid) FROM users),i::text,1,1,true,false FROM generate_series(0,$2::int-1) i",&[&ZID,&N])?;
        db.execute("INSERT INTO votes(zid,pid,tid,vote,created,high_priority)
            SELECT $1,p,t,$2,100,t=0 FROM generate_series(0,99) p CROSS JOIN generate_series(0,99) t",
            &[&ZID,&(StorageConvention::CURRENT.encode(VoteChoice::Agree) as i16)])?;
        let data = document(large);
        db.execute(
            "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,modified)
            VALUES($1,$2,$3,100,1,1)",
            &[&ZID, &LABEL, &data],
        )?;
        publish(db)
    }

    struct Cold;
    impl Step for Cold {
        fn kind(&self) -> math::MathKind {
            KIND
        }
        fn read(&self, db: &mut Client, job: &JobContext) -> Result<math::Read, StepFailure> {
            let mut read = || -> Result<math::Read> {
                let m: Value = serde_json::from_slice(job.manifest())?;
                let digest = m["capture"]["sha256"]
                    .as_str()
                    .ok_or_else(|| anyhow!("digest"))?;
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut tx = db.build_transaction().read_only(true).start()?;
                tx.set_deadline(Some(deadline));
                tx.batch_execute("SET LOCAL ROLE polis_math_worker; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")?;
                let b: Vec<u8> = tx
                    .query_one(
                        "SELECT body FROM math_job_inputs WHERE env=$1 AND zid=$2 AND digest=$3
                    AND octet_length(body)<=$4",
                        &[
                            &job.env(),
                            &job.zid(),
                            &digest,
                            &capture::DEFAULT_MAX_CAPTURE_BYTES,
                        ],
                    )?
                    .try_get(0)?;
                ensure!(sha256_hex(&b) == digest, "digest");
                let frames = decode::pair_frames(
                    &b,
                    &DivisiveGicParams::default(),
                    &SourceLimits::default(),
                )?;
                let scope = graph::scope(job.zid());
                let req = frames.request(Some((SHADOW, &scope)));
                let pending = req.read(
                    &mut tx,
                    deadline.min(Instant::now() + capture::EMBEDDING_DEADLINE),
                    &frames.embedding,
                    None,
                )?;
                tx.set_deadline(Some(deadline));
                tx.commit()?;
                Ok(math::Read::of((pending, frames.math_tick)))
            };
            let result = read();
            db.set_deadline(None);
            result.map_err(|_| StepFailure::permanent("test_cold_read"))
        }
        fn run(&self, job: &JobContext, read: math::Read) -> Result<Output, StepFailure> {
            let (pending, tick) = read.take::<(embeddings::Pending, i64)>().unwrap();
            let lists = pending
                .build()
                .ok()
                .flatten()
                .ok_or_else(|| StepFailure::permanent("test_missing_lists"))?;
            assert_eq!(lists.lists().ids.len(), N as usize);
            Ok(Output {
                output: vec![0],
                input: Some(job.manifest().to_vec()),
                facts: json!({"math_tick":tick}),
                code_digest: polis_math_routing::CODE_DIGEST.into(),
            })
        }
    }

    fn config(
        login: &str,
    ) -> (
        Box<polis_queue_adapter::jobs::config::Config>,
        settings::ScoreSettings,
    ) {
        let program::Load::Ready(cfg, s) = program::load(|key| match key {
            program::ENV_SWITCH => Some("1".into()),
            "QUEUE_ENV" => Some(SCORES.into()),
            "QUEUE_DATABASE_URL" => Some(login.into()),
            "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
            settings::ENV_CONVERSATIONS => Some(ZID.to_string()),
            settings::ENV_MATH_ENV => Some(LABEL.into()),
            settings::ENV_SHADOW => Some(SHADOW.into()),
            settings::ENV_RULES => Some(format!(
                "{}\tbase-counts:lag-0",
                DivisiveGicParams::default().to_plain()
            )),
            _ => None,
        })
        .unwrap() else {
            panic!("disabled")
        };
        (cfg, s)
    }

    fn cycle(login: &str, db: &mut Client, running: &AtomicBool) -> u64 {
        let (cfg, s) = config(login);
        let mut program = program::Routing::connected(&cfg, s).unwrap();
        let mut worker =
            math::start(&cfg, Steps::routing(Box::new(Cold))).unwrap_or_else(|e| panic!("{e:?}"));
        let mut pace = math::pace::Pace::new(
            cfg.math_pace,
            Box::new(|d| {
                thread::sleep(d);
                true
            }),
        );
        let mut jobs = 0;
        loop {
            db.execute("UPDATE math_main SET math_tick=math_tick+1,modified=modified+1 WHERE zid=$1 AND math_env=$2",&[&ZID,&LABEL]).unwrap();
            program.admit(&mut worker, &mut pace).unwrap();
            let (start, computing) = (Instant::now(), worker.computing());
            assert!(matches!(
                worker.pass().unwrap(),
                math::Pass::Ran {
                    outcome: math::Outcome::Succeeded,
                    ..
                }
            ));
            pace.after(
                start
                    .elapsed()
                    .saturating_sub(worker.computing() - computing),
            );
            jobs += 1;
            if !running.load(Ordering::Relaxed) {
                return jobs;
            }
        }
    }

    fn beside(site: &Site, phase: &str, running: &AtomicBool) -> Vec<String> {
        let mut db = Client::connect(&site.superuser, NoTls).unwrap();
        if db
            .query_opt(
                "SELECT 1 FROM math_main WHERE zid=$1 AND math_env=$2",
                &[&ZID, &LABEL],
            )
            .unwrap()
            .is_none()
        {
            seed(&mut db, true).unwrap();
        }
        let jobs = cycle(&site.login, &mut db, running);
        report(format!(
            "{phase} paired scores listed=1 jobs={jobs} cold_rows={N} history=10000"
        ));
        assert!(jobs > 1);
        vec![]
    }

    #[test]
    #[ignore = "quiet box with the pinned public export and PostgreSQL on disk"]
    fn paired_capture_and_cold_vectors_while_participating() {
        load::series(None);
        load::series(Some(&beside));
    }

    struct Fixture {
        admin: Client,
        name: String,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self
                .admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name));
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS {}", self.name));
        }
    }
    fn fixture(large: bool) -> Result<(Fixture, Client, String)> {
        let url = std::env::var("POLIS_JOBS_TEST_DATABASE_URL")?;
        let mut cfg: postgres::Config = url.parse()?;
        ensure!(
            matches!(cfg.get_hosts(),[postgres::config::Host::Tcp(host)] if host=="localhost" ||
            host.parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback()))
                && cfg.get_hostaddrs().is_empty(),
            "loopback database"
        );
        let mut fixture = Fixture {
            admin: cfg.connect(NoTls)?,
            name: format!("paired_{}", Uuid::new_v4().simple()),
        };
        let name = &fixture.name;
        fixture
            .admin
            .batch_execute(&format!("CREATE DATABASE {name}"))?;
        let mut db = cfg.dbname(name).connect(NoTls)?;
        let migrations = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../server/postgres/migrations");
        polis_migrate::apply(&mut db, &polis_migrate::load(&migrations)?)?;
        db.batch_execute(&format!(
            "CREATE ROLE {name} LOGIN;
            GRANT polis_math_worker,polis_queue_executor TO {name};
            ALTER TABLE math_main ALTER COLUMN data TYPE json USING data::json;
            INSERT INTO users DEFAULT VALUES;"
        ))?;
        seed(&mut db, large)?;
        let host = url
            .split_once('@')
            .and_then(|(_, r)| r.split('/').next())
            .ok_or_else(|| anyhow!("loopback URI"))?;
        let login = format!("postgresql://{name}@{host}/{name}");
        Ok((fixture, db, login))
    }

    #[test]
    fn downstream_shadow_artifact_pins_the_batch_and_restarts_cold() -> Result<()> {
        let (_fixture, mut db, login) = fixture(false)?;
        for _ in 0..2 {
            assert_eq!(cycle(&login, &mut db, &AtomicBool::new(false)), 1);
        }
        Ok(())
    }

    // A separate startup case mirrors the small database test's 51 math
    // chains. A fixed stream of comments, votes and exclusions runs beside
    // both workers on the same two-CPU primary. The export series above
    // supplies the route statement and sustained throughput checks.
    fn startup(scores: bool) -> Result<Vec<Vec<Duration>>> {
        use polis_queue_adapter::jobs::config;
        let (fixture, mut db, login) = fixture(true)?;
        let cpu: String = db
            .query_one("SELECT pg_read_file('/sys/fs/cgroup/cpu.max')", &[])?
            .try_get(0)?;
        let quota = cpu
            .split_whitespace()
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(
            quota.len() == 2 && quota[0] == 2 * quota[1],
            "two CPUs required"
        );
        db.batch_execute("INSERT INTO conversations(zid,owner,topic) SELECT i,(SELECT max(uid) FROM users),'fixture'
            FROM generate_series(1,51) i WHERE i<>7;
            INSERT INTO participants(zid,uid) SELECT 1,max(uid) FROM users;
            INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
            SELECT i,'example',json_build_object('zid',i,'math_tick',1,'n',0,'tids','[]'::json,'in-conv','[]'::json,
                'mod-out','[]'::json,'meta-tids','[]'::json,'pca','{\"center\":[],\"comps\":[]}'::json,
                'base-clusters','{}'::json,'group-clusters','[]'::json),100,1,1,i
            FROM generate_series(1,51) i;")?;
        db.execute("INSERT INTO votes(zid,pid,tid,vote,created)
            SELECT z,p,t,CASE WHEN (p+t)%3=0 THEN $1::smallint ELSE $2::smallint END,100
            FROM generate_series(1,51) z CROSS JOIN generate_series(0,49) p CROSS JOIN generate_series(0,39) t
            WHERE z<>7",&[&(StorageConvention::CURRENT.encode(VoteChoice::Agree) as i16),
                &(StorageConvention::CURRENT.encode(VoteChoice::Disagree) as i16)])?;
        db.batch_execute("VACUUM ANALYZE")?;
        let config::Load::Ready(cfg) = config::load(|key| match key {
            "POLIS_JOBS_ENABLED" | "POLIS_JOBS_MATH_WORKER" => Some("1".into()),
            "QUEUE_ENV" => Some("test".into()),
            "QUEUE_DATABASE_URL" => Some(login.clone()),
            "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
            "POLIS_JOBS_WORKER_CLASS" => Some("math_compute".into()),
            "POLIS_JOBS_MATH_KINDS" => Some("math_pca,math_kmeans,math_repness".into()),
            "POLIS_JOBS_LEASE_SECONDS" => Some("120".into()),
            "POLIS_JOBS_HEARTBEAT_SECONDS" => Some("5".into()),
            _ => None,
        })
        .unwrap() else {
            panic!("disabled")
        };
        let settings = math::due::MathSettings {
            env: cfg.env.clone(),
            math_env: "example".into(),
            conversations: (1..=51).collect(),
            max_capture_bytes: polis_queue_adapter::math::capture::DEFAULT_PROJECTION_LIMIT,
        };
        let running = Arc::new(AtomicBool::new(true));
        let stop = running.clone();
        let mut requests = std::env::var("POLIS_JOBS_TEST_DATABASE_URL")?
            .parse::<postgres::Config>()?
            .dbname(&fixture.name)
            .connect(NoTls)?;
        requests.batch_execute("SET statement_timeout='1s'")?;
        let mut samples = vec![vec![], vec![], vec![]];
        thread::scope(|scope| {
            let scores = scores.then(|| scope.spawn(|| cycle(&login, &mut db, &running)));
            let math = scope.spawn(move || {
                let mut program = math::Built::with(Steps::built, Some(settings));
                let mut worker =
                    math::start(&cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
                let stop: math::Stop = Arc::new(move || !stop.load(Ordering::Relaxed));
                math::drive(&cfg, &mut worker, &mut program, &stop)
            });
            let result = (|| -> Result<()> {
                let start = Instant::now();
                for i in 0..400 {
                    let sent = start + Duration::from_millis(50 * i);
                    thread::sleep(sent.saturating_duration_since(Instant::now()));
                    let before = Instant::now();
                    let tid: i32 = requests
                        .query_one(
                            "INSERT INTO comments(zid,pid,uid,txt,mod,velocity,active)
                        SELECT 1,0,max(uid),$1,1,1,true FROM users RETURNING tid",
                            &[&format!("comment {i}")],
                        )?
                        .try_get(0)?;
                    samples[0].push(before.elapsed());
                    let before = Instant::now();
                    requests.execute(
                        "INSERT INTO votes(zid,pid,tid,vote,high_priority)
                        VALUES(1,100,$1,$2,false)",
                        &[
                            &tid,
                            &(StorageConvention::CURRENT.encode(VoteChoice::Agree) as i16),
                        ],
                    )?;
                    samples[1].push(before.elapsed());
                    let before = Instant::now();
                    let next=requests.query("SELECT tid FROM comments WHERE zid=1 AND active AND velocity>0 AND mod=1
                        AND tid NOT IN (SELECT tid FROM votes_latest_unique WHERE zid=1 AND pid=100) LIMIT 1",&[])?;
                    samples[2].push(before.elapsed());
                    ensure!(next.is_empty(), "previously voted comment");
                    ensure!(
                        sent.elapsed() < Duration::from_millis(50),
                        "participation overrun"
                    );
                }
                Ok(())
            })();
            running.store(false, Ordering::Relaxed);
            assert_eq!(math.join().unwrap(), 0);
            if let Some(scores) = scores {
                assert!(scores.join().unwrap() > 1);
            }
            result
        })?;
        let counts = db.query_one(
            "SELECT (SELECT count(*) FROM comments WHERE zid=1),
            (SELECT count(*) FROM votes WHERE zid=1 AND pid=100),
            (SELECT count(DISTINCT zid) FROM math_job_admissions WHERE env='test')",
            &[],
        )?;
        ensure!(
            (
                counts.get::<_, i64>(0),
                counts.get::<_, i64>(1),
                counts.get::<_, i64>(2)
            ) == (400, 400, 51),
            "missing work"
        );
        for (kind, times) in ["comment", "vote", "next"].into_iter().zip(&mut samples) {
            times.sort_unstable();
            report(format!(
                "math=51 scores={} {kind} count=400 p50={:?} p95={:?} p99={:?}",
                u8::from(scores),
                times[199],
                times[379],
                times[395]
            ));
        }
        Ok(samples)
    }

    #[test]
    #[ignore = "quiet box with PostgreSQL 17 on disk and two CPUs"]
    fn paired_cold_start_with_fifty_one_math_updates() -> Result<()> {
        let off = startup(false)?;
        let on = startup(true)?;
        for (before, after) in off.iter().zip(on) {
            ensure!(
                after[379] <= before[379] + Duration::from_millis(20),
                "participation p95"
            );
        }
        Ok(())
    }
}
