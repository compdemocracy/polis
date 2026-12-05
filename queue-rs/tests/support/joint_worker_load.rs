//! Manual SQL contention test with the released worker processes. This does
//! not exercise HTTP, identity/admission, report queries or shadow jobs.
//! Existing vote/next-comment pacing and bounds are reused unchanged.
use super::*;
use std::{
    io::Read,
    process::{Child, Command, Stdio},
};

const COMMENT_INSERT: &str = "insert into comments
         (pid, zid, txt, velocity, active, mod, uid, anon, is_seed, created, tid, lang, lang_confidence)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, default, null, null, null)
         returning tid";
const COMMENT_BOUNDS: &str = "SET LOCAL lock_timeout='100ms';
     SET LOCAL statement_timeout FROM CURRENT;
     SET LOCAL idle_in_transaction_session_timeout='1s'";

#[test]
fn comment_statements_match_the_live_writer() {
    let source = include_str!("../../polis-api/src/post_comments.rs");
    let compact = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    for sql in [COMMENT_INSERT, COMMENT_BOUNDS] {
        assert!(compact(source).contains(&compact(sql)));
    }
}

fn comment(c: &mut Client, pid: i32, text: &str) -> Result<i32, postgres::Error> {
    let mut tx = c
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(COMMENT_BOUNDS)?;
    // The export loader gives every participant this synthetic user id.
    let tid = tx
        .query_one(
            COMMENT_INSERT,
            &[
                &pid,
                &ZID,
                &text,
                &1.0_f32,
                &true,
                &0_i32,
                &(1000 + pid),
                &false,
                &false,
            ],
        )?
        .get(0);
    tx.commit()?;
    Ok(tid)
}

#[test]
fn submitted_comments_are_numbered_and_kept() {
    let mut db = Db::new();
    assert_eq!(overlapping_attempts(&mut db, "2000-01-01", "2100-01-01"), 0);
    assert!(completed_in_window(&mut db, "2000-01-01", "2100-01-01").is_empty());
    db.su
        .batch_execute(
            "INSERT INTO users(uid) VALUES(1000);
        INSERT INTO participants(zid,pid,uid) VALUES(1,0,1000)",
        )
        .unwrap();
    let threads: Vec<_> = (0..4)
        .map(|i| {
            let url = db.url("postgres");
            thread::spawn(move || {
                let mut client = Client::connect(&url, NoTls).unwrap();
                let text = format!("concurrent comment {i}");
                (comment(&mut client, 0, &text).unwrap(), text)
            })
        })
        .collect();
    let mut tids = BTreeSet::new();
    for thread in threads {
        let (tid, text) = thread.join().unwrap();
        assert!(tids.insert(tid), "comment numbers must be unique");
        let stored: String = db
            .su
            .query_one(
                "SELECT txt FROM comments WHERE zid=$1 AND tid=$2",
                &[&ZID, &tid],
            )
            .unwrap()
            .get(0);
        assert_eq!(stored, text);
    }
}

#[derive(Default)]
struct Comments {
    elapsed: Vec<Duration>,
    stored: Vec<(i32, String)>,
    errors: Vec<String>,
    overruns: usize,
}

fn comments(
    db: &Db,
    loaded: &Loaded,
    shape: Shape,
    stop: &Arc<AtomicBool>,
) -> Vec<thread::JoinHandle<Comments>> {
    // Four connections, the released comment writer's pool size. Paced
    // comments use a separate one-second period; this does not alter votes.
    (0..4)
        .map(|i| {
            let (url, stop, pid) = (db.url("postgres"), stop.clone(), loaded.pids[i]);
            thread::spawn(move || {
                let mut c = Client::connect(&url, NoTls).unwrap();
                c.batch_execute("SET statement_timeout='1s'").unwrap();
                let mut out = Comments::default();
                let prefix = Uuid::new_v4();
                let mut due = Instant::now() + Duration::from_millis(i as u64 * 250);
                let mut n = 0;
                while !stop.load(Ordering::Relaxed) {
                    if shape.paced {
                        let now = Instant::now();
                        if now < due {
                            thread::sleep(due - now);
                        } else if now - due > Duration::from_secs(1) {
                            out.overruns += 1;
                        }
                        due += Duration::from_secs(1);
                    }
                    let text = format!("joint load comment {prefix} {n}");
                    n += 1;
                    let began = Instant::now();
                    match comment(&mut c, pid, &text) {
                        Ok(tid) => out.stored.push((tid, text)),
                        Err(e) => out.errors.push(e.to_string()),
                    }
                    out.elapsed.push(began.elapsed());
                }
                out
            })
        })
        .collect()
}

struct Process {
    child: Child,
    log: Option<thread::JoinHandle<String>>,
}
impl Process {
    fn start(db: &Db, executable: &str, scores: Option<&str>) -> Self {
        let mut command = Command::new(executable);
        command
            .env_clear()
            .env("QUEUE_DATABASE_URL", db.url(LOGIN))
            .env("QUEUE_ENV", ENV)
            .env("POLIS_JOBS_TRANSPORT", "loopback");
        if let Some(rule) = scores {
            command
                .env("POLIS_JOBS_ROUTING_WORKER", "1")
                .env("POLIS_JOBS_ROUTING_CONVERSATIONS", ZID.to_string())
                .env("POLIS_JOBS_ROUTING_RULES", rule)
                .env("POLIS_JOBS_ROUTING_MATH_ENV", LABEL);
        } else {
            command
                .env("POLIS_JOBS_ENABLED", "1")
                .env("POLIS_JOBS_WORKER_CLASS", "math_compute")
                .env("POLIS_JOBS_MATH_WORKER", "1")
                .env("POLIS_JOBS_MATH_CONVERSATIONS", ZID.to_string())
                .env("POLIS_JOBS_MATH_ENV", LABEL)
                .env("POLIS_JOBS_MATH_KINDS", "math_pca,math_kmeans,math_repness");
        }
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let log = thread::spawn(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text).unwrap();
            text
        });
        Self {
            child,
            log: Some(log),
        }
    }
    fn finish(mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "worker exited before its window ended"
        );
        assert!(
            Command::new("kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(120);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "worker did not finish on SIGTERM"
            );
            thread::sleep(Duration::from_millis(100));
        };
        let text = self.log.take().unwrap().join().unwrap();
        report(format!(
            "worker pid={} exit={status}\n{text}",
            self.child.id()
        ));
        assert!(status.success());
        for line in text.lines() {
            assert!(
                !["refused", "failed", "notice not", "stopped:", "error"]
                    .iter()
                    .any(|bad| line.contains(bad)),
                "{line}"
            );
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(log) = self.log.take() {
            let _ = log.join();
        }
    }
}

struct Measurement {
    participation: Window,
    comments: Comments,
    cpu: f64,
    start: String,
    end: String,
}

fn completed_in_window(db: &mut Db, start: &str, end: &str) -> BTreeMap<String, i64> {
    db.su
        .query(
            "SELECT c.kind,count(*) FROM math_job_results r
        JOIN math_job_chains c ON c.env=r.env AND c.root_job_id=r.root_job_id
        WHERE r.env=$1 AND r.created_at >= $2::text::timestamptz
          AND r.created_at < $3::text::timestamptz GROUP BY c.kind",
            &[&ENV, &start, &end],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

fn database_time(db: &mut Db) -> String {
    db.su
        .query_one("SELECT clock_timestamp()::text", &[])
        .unwrap()
        .get(0)
}

fn overlapping_attempts(db: &mut Db, start: &str, end: &str) -> i64 {
    db.su
        .query_one(
            "SELECT count(*) FROM polis_queue_attempts a
      JOIN math_job_admissions ma ON ma.env=a.env AND ma.job_id=a.job_id
      JOIN math_job_chains ca ON ca.env=ma.env AND ca.root_job_id=ma.root_job_id
      JOIN polis_queue_attempts b ON b.env=a.env AND b.job_id<>a.job_id
      JOIN math_job_admissions mb ON mb.env=b.env AND mb.job_id=b.job_id
      JOIN math_job_chains cb ON cb.env=mb.env AND cb.root_job_id=mb.root_job_id
      WHERE a.env=$1 AND ca.kind IN ('math_pca','math_kmeans','math_repness')
        AND cb.kind='routing_weights' AND a.outcome='succeeded' AND b.outcome='succeeded'
        AND greatest(a.started_at,b.started_at,$2::text::timestamptz)
          < least(a.ended_at,b.ended_at,$3::text::timestamptz)",
            &[&ENV, &start, &end],
        )
        .unwrap()
        .get(0)
}

struct StopTraffic(Vec<Arc<AtomicBool>>);
impl Drop for StopTraffic {
    fn drop(&mut self) {
        for stop in &self.0 {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

fn storage(db: &mut Db) -> (i64, i64, i64) {
    let row = db
        .su
        .query_one(
            "SELECT
        (SELECT count(*) FROM polis_queue_attempts),
        (SELECT sum(pg_total_relation_size(t::regclass))::bigint FROM unnest(ARRAY[
          'math_job_chains','math_job_admissions','math_job_inputs','math_job_results',
          'polis_queue_jobs','polis_queue_runs','polis_queue_attempts','polis_queue_logs',
          'polis_queue_heads','polis_queue_requests','delphi_jobs','delphi_job_guards']) t),
        (SELECT wal_bytes::bigint FROM pg_stat_wal)",
            &[],
        )
        .unwrap();
    (row.get(0), row.get(1), row.get(2))
}

fn window(
    db: &mut Db,
    loaded: &Loaded,
    shape: Shape,
    seconds: Duration,
    name: &str,
) -> Measurement {
    let traffic = start_participation(db, loaded, shape, 0x5eed, name, Monitor::default());
    let stopping = Arc::new(AtomicBool::new(false));
    let _stop_on_error = StopTraffic(vec![traffic.stop.clone(), stopping.clone()]);
    let writers = comments(db, loaded, shape, &stopping);
    let before = storage(db);
    let cpu = cpu_seconds(&mut db.su);
    let start = database_time(db);
    let started = Instant::now();
    let mut peak = 0.0_f64;
    let mut previous_cpu = cpu;
    let mut previous_time = started;
    while started.elapsed() < seconds {
        thread::sleep(Duration::from_secs(1));
        // The same source updates happen in the control and loaded windows.
        db.su
            .execute(
                "UPDATE math_main SET math_tick=math_tick+1, modified=modified+1,
            last_vote_timestamp=GREATEST(last_vote_timestamp,
              (SELECT coalesce(max(created),0) FROM votes WHERE zid=$1))
            WHERE zid=$1 AND math_env=$2",
                &[&ZID, &LABEL],
            )
            .unwrap();
        let now = Instant::now();
        let next_cpu = cpu_seconds(&mut db.su);
        peak = peak.max((next_cpu - previous_cpu) / (now - previous_time).as_secs_f64());
        (previous_cpu, previous_time) = (next_cpu, now);
    }
    let elapsed = started.elapsed();
    let cpu = (cpu_seconds(&mut db.su) - cpu) / elapsed.as_secs_f64();
    let end = database_time(db);
    stopping.store(true, Ordering::Relaxed);
    let (samples, committed, overruns) = traffic.finish();
    let mut comments = Comments::default();
    for thread in writers {
        let c = thread.join().unwrap();
        comments.elapsed.extend(c.elapsed);
        comments.stored.extend(c.stored);
        comments.errors.extend(c.errors);
        comments.overruns += c.overruns;
    }
    report(format!(
        "{name} {}: db_cpu={cpu:.4}; peak_one_second_cpu={peak:.4}; storage_before={before:?}; storage_after={:?}; tuple=attempts,all_worker_relation_bytes,cluster_wal_bytes; WAL includes participation; load_average={}",
        shape.name,
        storage(db),
        load_average()
    ));
    Measurement {
        participation: Window {
            samples,
            committed,
            overruns,
            elapsed,
        },
        comments,
        cpu,
        start,
        end,
    }
}

fn verify(db: &mut Db, measurement: &Measurement) {
    assert_none_lost(db, &measurement.participation.committed);
    // Unlike the older comparison, require zero failed votes in the control too.
    assert!(
        measurement
            .participation
            .samples
            .iter()
            .filter(|s| s.kind == Kind::Vote)
            .all(|s| s.miss.is_none())
    );
    assert!(
        measurement.comments.errors.is_empty(),
        "{:?}",
        measurement.comments.errors
    );
    assert_eq!(measurement.comments.overruns, 0);
    assert!(!measurement.comments.stored.is_empty());
    for chunk in measurement.comments.stored.chunks(500) {
        let ids: Vec<i32> = chunk.iter().map(|(id, _)| *id).collect();
        let texts: Vec<&str> = chunk.iter().map(|(_, text)| text.as_str()).collect();
        let found: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM unnest($2::int[], $3::text[]) x(tid,txt)
          JOIN comments c ON c.zid=$1 AND c.tid=x.tid AND c.txt=x.txt",
                &[&ZID, &ids, &texts],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            found as usize,
            chunk.len(),
            "a committed comment was lost or changed"
        );
    }
}

/// Run only on an otherwise quiet host. The caller supplies the released
/// scores binary; POLIS_JOINT_MATH_BIN names the released math binary.
pub fn series(scores_bin: &str, rule: &str) {
    let math_bin = std::env::var("POLIS_JOINT_MATH_BIN").expect("POLIS_JOINT_MATH_BIN");
    let export_dir = std::env::var("POLIS_MATH_LOAD_EXPORT").expect("POLIS_MATH_LOAD_EXPORT");
    let seconds: u64 = std::env::var("POLIS_MATH_LOAD_SECONDS")
        .unwrap_or_else(|_| "120".into())
        .parse()
        .unwrap();
    assert!(
        seconds >= 120,
        "short runs cannot establish joint load evidence"
    );
    check_export(&export_dir);
    let export = read_export(&export_dir);
    for mode in ["math", "scores", "joint"] {
        // Each mode starts with the identical export, not a growing database
        // left by a different mode's comment/vote workload.
        let mut db = Db::new();
        let loaded = load(&mut db, &export);
        self_check(&mut db, &export);
        db.python_document(LABEL, 1, loaded.t, &cold_document(1, &loaded.moderated_out));
        let settings = MathSettings {
            env: ENV.into(),
            math_env: LABEL.into(),
            conversations: [ZID].into_iter().collect(),
            max_capture_bytes: DEFAULT_PROJECTION_LIMIT,
        };
        let mut worker = db.worker();
        while let Some(run) = measured_pass(&mut db, &mut worker, &settings) {
            assert_eq!(run.outcome, Outcome::Succeeded);
        }
        drop(worker);
        let mut results = BTreeMap::new();
        for kind in [MathKind::Pca, MathKind::Kmeans, MathKind::Repness] {
            let bytes: Vec<u8> = db.su.query_one("SELECT r.output FROM math_job_results r JOIN math_job_chains c USING(env,root_job_id)
                WHERE r.env=$1 AND c.kind=$2 ORDER BY r.order_key DESC LIMIT 1", &[&ENV, &kind.name()]).unwrap().get(0);
            results.insert(kind, bytes);
        }
        let data = python_sized_document(&mut db, &loaded, &results);
        db.python_document(LABEL, 2, loaded.t, &data);
        for shape in [PACED, SURGE] {
            warm_up(&db, &loaded, shape);
            let control = window(
                &mut db,
                &loaded,
                shape,
                Duration::from_secs(seconds),
                "control",
            );
            let before = stored_results(&mut db.su);
            let mut processes = Vec::new();
            if mode != "scores" {
                processes.push(Process::start(&db, &math_bin, None));
            }
            if mode != "math" {
                processes.push(Process::start(&db, scores_bin, Some(rule)));
            }
            let busy = window(&mut db, &loaded, shape, Duration::from_secs(seconds), mode);
            // Count before stopping: shutdown completion cannot fabricate
            // progress inside a measured window.
            let after = stored_results(&mut db.su);
            for process in processes {
                process.finish();
            }
            let failed: i64 = db
                .su
                .query_one(
                    "SELECT count(*) FROM polis_queue_attempts
                WHERE env=$1 AND outcome NOT IN ('running','succeeded')",
                    &[&ENV],
                )
                .unwrap()
                .get(0);
            assert_eq!(failed, 0, "a worker attempt failed or was deferred");
            if mode == "joint" {
                let overlaps = overlapping_attempts(&mut db, &busy.start, &busy.end);
                report(format!(
                    "joint successful attempt overlaps within the measured window: {overlaps}"
                ));
                assert!(
                    overlaps > 0,
                    "workers never executed overlapping successful attempts"
                );
            }
            report(format!(
                "{mode} {}: results_before={before:?}; results_after={after:?}; incremental_db_cpu={:.4}",
                shape.name,
                busy.cpu - control.cpu
            ));
            let during = completed_in_window(&mut db, &busy.start, &busy.end);
            report(format!(
                "{mode} results strictly inside the measured window: {during:?}"
            ));
            for kind in ["math_pca", "math_kmeans", "math_repness", "routing_weights"] {
                let expected = if kind == "routing_weights" {
                    mode != "math"
                } else {
                    mode != "scores"
                };
                let delta = after.get(kind).unwrap_or(&0) - before.get(kind).unwrap_or(&0);
                if expected {
                    assert!(
                        *during.get(kind).unwrap_or(&0) > 0,
                        "{mode}: {kind} made no progress in the window"
                    );
                } else {
                    assert_eq!(delta, 0, "disabled worker made progress");
                }
            }
            for measurement in [&control, &busy] {
                verify(&mut db, measurement);
            }
            assert!(compare(shape, &control.participation, &busy.participation).is_empty());
            let control_p95 = percentile(control.comments.elapsed, 95);
            let busy_p95 = percentile(busy.comments.elapsed, 95);
            report(format!(
                "{mode} {} comments: control_p95_ms={:.3}; loaded_p95_ms={:.3}; control_count={}; loaded_count={}",
                shape.name,
                ms(control_p95),
                ms(busy_p95),
                control.comments.stored.len(),
                busy.comments.stored.len()
            ));
            assert!(
                busy_p95 <= control_p95 + CONTROL_SLACK,
                "comment latency exceeded control plus slack"
            );
            assert!(
                busy.cpu - control.cpu <= MAX_SHARE,
                "joint worker database CPU exceeds the existing worker budget"
            );
        }
    }
}
