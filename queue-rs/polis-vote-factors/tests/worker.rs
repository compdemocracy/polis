//! PostgreSQL 17 with the complete migration chain and trust for local test logins.
//! POLIS_JOBS_TEST_DATABASE_URL must name a disposable server on 127.0.0.1.
//! The test owns a fresh database and a restricted login on that server.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_learning_draw::{
    Active, Answer, Candidate, Expected, MAX_AGE_MS, Mode, Refusal, Response, Snapshot, Variant,
    pair::{Decision, challenge},
};
use polis_pca_kmeans::{
    Pid, Tid, Vote,
    votes::{SOURCE_AGREE_EXPORT, StorageConvention},
};
use polis_queue_adapter::jobs::{
    config::{self, Load},
    math::{
        self, MathKind, Outcome, Pass,
        due::MathSettings,
        store::{self, JobContext, Lease, ResultRow},
    },
};
use polis_vote_factors::{admit, expected, steps};
use postgres::{Client, NoTls};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};
use uuid::Uuid;

// The release creates cluster-wide roles on its first migration.
static CLUSTER: std::sync::Mutex<()> = std::sync::Mutex::new(());
const ZID: i32 = 1;
const ENV: &str = "factors_test";
const LABEL: &str = "prod";
const VW: &str = include_str!("../../polis-pca-kmeans/tests/fixtures/vw/votes.csv");

struct Fixture {
    admin: Client,
    database: String,
    login: String,
    port: u16,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.admin.batch_execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.database
        ));
        let _ = self
            .admin
            .batch_execute(&format!("DROP ROLE IF EXISTS {}", self.login));
    }
}

impl Fixture {
    fn new() -> Self {
        let url = std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
            .expect("set POLIS_JOBS_TEST_DATABASE_URL for the integration tests");
        let host = url.split_once('@').unwrap().1.split('/').next().unwrap();
        let port: u16 = host.strip_prefix("127.0.0.1:").unwrap().parse().unwrap();
        let suffix = Uuid::new_v4().simple();
        let mut f = Self {
            admin: Client::connect(
                &format!("postgresql://postgres@127.0.0.1:{port}/postgres"),
                NoTls,
            )
            .unwrap(),
            database: format!("vf_{suffix}"),
            login: format!("vf_user_{suffix}"),
            port,
        };
        f.admin
            .batch_execute(&format!("CREATE DATABASE {}", f.database))
            .unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/postgres/migrations");
        let release = polis_migrate::load(&path).unwrap();
        let mut db =
            polis_migrate::connect(&format!("{}?sslmode=disable", f.url("postgres"))).unwrap();
        polis_migrate::apply(&mut db, &release).unwrap();
        db.batch_execute(&format!(
            "CREATE ROLE {user} LOGIN;
             GRANT polis_queue_executor, polis_math_worker TO {user};
             INSERT INTO users DEFAULT VALUES;
             INSERT INTO conversations(zid, owner, topic) SELECT {ZID}, max(uid), 'fixture' FROM users;",
            user = f.login
        )).unwrap();
        f
    }

    fn url(&self, user: &str) -> String {
        format!(
            "postgresql://{user}@127.0.0.1:{}/{}",
            self.port, self.database
        )
    }

    fn worker(&self, settings: &MathSettings) -> math::Worker {
        let url = self.url(&self.login);
        let config = config::load(|key| {
            Some(
                match key {
                    "POLIS_JOBS_ENABLED" | "POLIS_JOBS_MATH_WORKER" | "POLIS_JOBS_POLL_SECONDS" => {
                        "1"
                    }
                    "QUEUE_DATABASE_URL" => &url,
                    "QUEUE_ENV" => &settings.env,
                    "POLIS_JOBS_TRANSPORT" => "loopback",
                    "POLIS_JOBS_WORKER_CLASS" => "math_compute",
                    "POLIS_JOBS_MATH_KINDS" => "vote_factors",
                    "POLIS_JOBS_LEASE_SECONDS" => "30",
                    "POLIS_JOBS_HEARTBEAT_SECONDS" => "5",
                    _ => return None,
                }
                .to_string(),
            )
        })
        .unwrap();
        let Load::Ready(cfg) = config else {
            panic!("disabled")
        };
        math::start(&cfg, steps(settings)).unwrap_or_else(|e| panic!("{e:?}"))
    }
}

/// Public VW responses, sorted stably, with distinct timestamps for an exact cutoff.
/// Decode using the declared export convention before encoding through storage.
fn insert_vw(db: &mut Client) -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = VW.lines();
    let header: Vec<_> = lines.next().unwrap().split(',').collect();
    let col = |name| header.iter().position(|h| *h == name).unwrap();
    let mut votes: Vec<_> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<_> = line.split(',').collect();
            Vote {
                created: cells[col("timestamp")].parse().unwrap(),
                pid: Pid(cells[col("voter-id")].parse().unwrap()),
                tid: Tid(cells[col("comment-id")].parse().unwrap()),
                choice: export
                    .decode(Some(cells[col("vote")].parse().unwrap()))
                    .unwrap(),
            }
        })
        .collect();
    votes.sort_by_key(|v| v.created);
    let mut tx = db.transaction().unwrap();
    let insert = tx
        .prepare("INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,$3,$4,$5)")
        .unwrap();
    for (i, v) in votes.iter_mut().enumerate() {
        v.created = 1_700_000_000_000 + i as i64;
        let stored = StorageConvention::CURRENT.encode(v.choice) as i16;
        tx.execute(&insert, &[&ZID, &v.pid.0, &v.tid.0, &stored, &v.created])
            .unwrap();
    }
    tx.commit().unwrap();
    votes
}

fn update(db: &mut Client, tick: i64, votes: &[Vote], held: &[i32], metadata: &[i32]) -> i64 {
    let cutoff = votes.last().unwrap().created;
    let doc = json!({
        "zid": ZID, "math_tick": tick, "n": votes.len(),
        "tids": votes.iter().map(|v| v.tid.0).collect::<BTreeSet<_>>(),
        "in-conv": votes.iter().map(|v| v.pid.0).collect::<BTreeSet<_>>(),
        "mod-out": held, "meta-tids": metadata,
        "pca": {"center": [], "comps": []}, "base-clusters": {}, "group-clusters": [],
    });
    db.execute(
        "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
         VALUES($1,$2,$3,$4,$5,1,$6)
         ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
          last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
          modified=EXCLUDED.modified",
        &[&ZID, &LABEL, &doc, &cutoff, &tick, &(cutoff + 1)],
    ).unwrap();
    cutoff
}

/// Reconstruct the verified context from the run's actual input and config digests.
fn context(superuser: &mut Client, reader: &mut Client, job_id: Uuid) -> JobContext {
    let row = superuser
        .query_one(
            "SELECT r.run_id, r.input_sha256, r.config_sha256 FROM polis_queue_runs r
         JOIN polis_queue_jobs q ON q.env=r.env AND q.run_id=r.run_id
         WHERE q.env=$1 AND q.job_id=$2",
            &[&ENV, &job_id],
        )
        .unwrap();
    let lease = Lease {
        env: ENV.into(),
        job_id,
        run_id: row.get(0),
        owner_id: Uuid::new_v4(),
        attempt_id: Uuid::new_v4(),
        lease_epoch: "1".into(),
        input_sha256: row.get(1),
        config_sha256: row.get(2),
    };
    store::job_context(reader, &lease).unwrap().unwrap()
}

fn drive(worker: &mut math::Worker, reader: &mut Client, s: &MathSettings) -> ResultRow {
    let job = admit(reader, s, ZID).unwrap().unwrap();
    assert_eq!(admit(reader, s, ZID).unwrap(), Some(job));
    assert_eq!(store::result(reader, ENV, job).unwrap(), None);
    assert_eq!(
        worker.pass().unwrap(),
        Pass::Ran {
            job_id: job,
            outcome: Outcome::Succeeded
        }
    );
    let row = store::result(reader, ENV, job).unwrap().unwrap();
    assert_eq!(admit(reader, s, ZID).unwrap(), Some(job));
    assert_eq!(worker.pass().unwrap(), Pass::Idle);
    row
}

/// Verify the first row of the v2 comment snapshot independently of the fitter.
/// Tallies below are latest votes per pair after scope filtering, in the order
/// agree, disagree, pass. A pass is observed for only one of the two fits.
fn check_rates(body: &[u8], totals: [u32; 3], zero: [u32; 3]) {
    assert_eq!(&body[..8], b"PLSDRW02");
    let header = 8 + 4 + 4 + 8 + 8 + 96 + 4 + 80 + 32 * 4;
    let row = &body[header..];
    assert_eq!(i32::from_be_bytes(row[..4].try_into().unwrap()), 0);
    let pass = f64::from_be_bytes(row[4..12].try_into().unwrap());
    let agree = f64::from_be_bytes(row[12..20].try_into().unwrap());
    let [a, d, p] = totals.map(f64::from);
    let [x, y, z] = zero.map(f64::from);
    let expected_pass = (z + 4. * (p + 1.) / (a + d + p + 2.)) / (x + y + z + 4.);
    let expected_agree = (x + 4. * (a + 1.) / (a + d + 2.)) / (x + y + 4.);
    assert!((pass - expected_pass).abs() < 1e-12);
    assert!((agree - expected_agree).abs() < 1e-12);
}

fn compare(snapshot: &Snapshot, id: &Expected, now_ms: i64) -> Decision {
    let candidate = |tid| Candidate {
        tid,
        base_weight: 1.0,
        protected: false,
    };
    let history = [
        Answer::Agree,
        Answer::Pass,
        Answer::Disagree,
        Answer::Agree,
        Answer::Agree,
    ]
    .into_iter()
    .enumerate()
    .map(|(tid, answer)| Response {
        tid: tid as i32,
        answer,
    })
    .collect::<Vec<_>>();
    let active = Active {
        snapshot,
        expected: id,
        now_ms,
    };
    challenge(Mode::Shadow, Variant::Votes, candidate(14), 0.75)
        .unwrap()
        .finish(Some(active), &history, Some(candidate(16)))
        .decision
}

#[test]
fn two_committed_updates_are_distinct_bound_reusable_and_readable_by_the_shadow_draw() {
    let _exclusive = CLUSTER.lock().unwrap();
    let f = Fixture::new();
    let mut db = Client::connect(&f.url("postgres"), NoTls).unwrap();
    let mut reader = Client::connect(&f.url(&f.login), NoTls).unwrap();
    let mut s = MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    };
    let mut worker = f.worker(&s);
    assert_eq!(admit(&mut reader, &s, ZID).unwrap(), None);

    // Even though all rows are already stored, only the first half is in scope.
    let votes = insert_vw(&mut db);
    let t1 = update(&mut db, 1, &votes[..votes.len() / 2], &[], &[]);
    s.conversations.clear();
    assert_eq!(admit(&mut reader, &s, ZID).unwrap(), None);
    s.conversations.insert(ZID);
    let first = drive(&mut worker, &mut reader, &s);
    let ctx1 = context(&mut db, &mut reader, first.job_id);
    assert_eq!(ctx1.kind(), MathKind::VoteFactors);
    let id1 = expected(&first, &ctx1).unwrap();
    assert_eq!((id1.zid, id1.tick, id1.last_vote_ms), (ZID, 1, t1));
    let snap1 = Snapshot::load(&first.output, id1, t1).unwrap();
    check_rates(&first.output, [1754, 390, 191], [20, 3, 0]);
    assert!(snap1.contains(26) && snap1.contains(57) && !snap1.contains(124));
    assert!(matches!(
        compare(&snap1, &id1, t1),
        Decision::FirstBetter | Decision::SecondBetter | Decision::Tie
    ));

    let t2 = update(&mut db, 2, &votes, &[26], &[57]);
    let second = drive(&mut worker, &mut reader, &s);
    let ctx2 = context(&mut db, &mut reader, second.job_id);
    let id2 = expected(&second, &ctx2).unwrap();
    assert_eq!((id2.zid, id2.tick, id2.last_vote_ms), (ZID, 2, t2));
    let snap2 = Snapshot::load(&second.output, id2, t2).unwrap();
    check_rates(&second.output, [3288, 798, 370], [33, 3, 1]);
    assert!(!snap2.contains(26) && !snap2.contains(57) && snap2.contains(124));
    assert!(matches!(
        compare(&snap2, &id2, t2),
        Decision::FirstBetter | Decision::SecondBetter | Decision::Tie
    ));

    assert_ne!(first.job_id, second.job_id);
    assert_ne!(first.output_sha256, second.output_sha256);
    assert!(expected(&second, &ctx1).is_err());
    assert!(Snapshot::load(&first.output, id2, t2).is_none());
    assert_eq!(
        compare(&snap1, &id2, t2),
        Decision::Refused(Refusal::Generation)
    );
    assert_eq!(
        compare(&snap2, &id2, t2 + MAX_AGE_MS + 1),
        Decision::Refused(Refusal::Generation)
    );
    assert_eq!(
        store::result(&mut reader, ENV, first.job_id)
            .unwrap()
            .unwrap(),
        first
    );
    for table in [
        "math_job_admissions",
        "math_job_results",
        "polis_queue_jobs",
    ] {
        let count: i64 = db
            .query_one(
                &format!("SELECT count(*) FROM {table} WHERE env=$1"),
                &[&ENV],
            )
            .unwrap()
            .get(0);
        assert_eq!(count, 2, "{table}");
    }
    let served: i64 = db
        .query_one(
            "SELECT count(*) FROM math_routing_weights WHERE env=$1",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    assert_eq!(served, 0);
    let inputs = reader
        .query("SELECT body FROM math_job_inputs WHERE env=$1", &[&ENV])
        .unwrap();
    // Each job stores one queue admission frame and one factor manifest.
    assert_eq!(inputs.len(), 4);
    let mut manifests = 0;
    for row in inputs {
        let input: Vec<u8> = row.get(0);
        let v: serde_json::Value = serde_json::from_slice(&input).unwrap();
        assert!(v.get("in-conv").is_none() && v.get("pca").is_none());
        if v["schema"] == store::ADMISSION_SCHEMA {
            assert!(v["manifest_sha256"].is_string());
            continue;
        }
        manifests += 1;
        assert_eq!(v["schema"], "polis-math.vote-factors/1");
        assert!(v["excluded"].is_array());
        assert!(v["votes"].as_str().is_some_and(|hash| hash.len() == 64));
    }
    assert_eq!(manifests, 2);
    assert_eq!(second.facts["calibrated"], json!([true, true]));
    let mut corrupt = second.clone();
    corrupt.output[0] ^= 1;
    assert!(expected(&corrupt, &ctx2).is_err());

    // A full row read refuses overflow instead of training on a prefix.
    use polis_queue_adapter::math::votes::{ReadLimits, VotesError, read_votes_bounded};
    assert!(matches!(
        read_votes_bounded(&mut reader, ZID, t2, &ReadLimits::default(), 1),
        Err(VotesError::TooManyRows)
    ));

    // Never join a pending job to a changed vote prefix, even when the
    // cutoff, row count and the entire math capture have stayed constant.
    update(&mut db, 3, &votes, &[26], &[57]);
    let pending = admit(&mut reader, &s, ZID).unwrap().unwrap();
    let first_vote = votes[0];
    let changed = match first_vote.choice {
        polis_pca_kmeans::VoteChoice::Agree => polis_pca_kmeans::VoteChoice::Disagree,
        _ => polis_pca_kmeans::VoteChoice::Agree,
    };
    let wire = StorageConvention::CURRENT.encode(changed) as i16;
    assert_eq!(
        db.execute(
            "UPDATE votes SET vote=$1 WHERE zid=$2 AND created=$3",
            &[&wire, &ZID, &first_vote.created]
        )
        .unwrap(),
        1
    );
    assert_eq!(
        worker.pass().unwrap(),
        Pass::Ran {
            job_id: pending,
            outcome: Outcome::Failed {
                code: "factor_votes_changed".into(),
                state: "dead".into()
            }
        }
    );
    assert!(store::result(&mut reader, ENV, pending).unwrap().is_none());
    assert_eq!(
        store::result(&mut reader, ENV, second.job_id).unwrap(),
        Some(second)
    );
    // No retries at this tick, even with another admission pass.
    assert_eq!(admit(&mut reader, &s, ZID).unwrap(), None);
    assert_eq!(admit(&mut reader, &s, ZID).unwrap(), None);
    update(&mut db, 4, &votes, &[26], &[57]);
    let recovered = drive(&mut worker, &mut reader, &s);
    assert_ne!(recovered.root_job_id, first.root_job_id);
    assert_eq!(recovered.order_key, 4);
    update(&mut db, 3, &votes, &[], &[]);
    assert!(admit(&mut reader, &s, ZID).is_err());
    assert_eq!(worker.pass().unwrap(), Pass::Idle);
}

#[test]
fn opt_in_process_runs_the_worker_loop_in_an_isolated_namespace() {
    use std::{
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };
    struct Stop(Child);
    impl Drop for Stop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let exe = env!("CARGO_BIN_EXE_polis-vote-factors");
    assert!(Command::new(exe).env_clear().status().unwrap().success());
    let _exclusive = CLUSTER.lock().unwrap();
    let f = Fixture::new();
    let mut db = Client::connect(&f.url("postgres"), NoTls).unwrap();
    let votes = insert_vw(&mut db);
    update(&mut db, 1, &votes, &[], &[]);
    let mut child = Stop(
        Command::new(exe)
            .env_clear()
            .env("POLIS_JOBS_VOTE_FACTORS", "1")
            .env("POLIS_FACTORS_QUEUE_ENV", ENV)
            .env("POLIS_FACTORS_CONVERSATIONS", ZID.to_string())
            .env("POLIS_FACTORS_MATH_ENV", LABEL)
            .env("POLIS_FACTORS_TEST_DATABASE_URL", f.url(&f.login))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    loop {
        assert!(child.0.try_wait().unwrap().is_none(), "worker exited");
        let count:i64=db.query_one("SELECT count(*) FROM math_job_results r JOIN math_job_chains c USING(env,root_job_id) WHERE r.env=$1 AND c.kind='vote_factors' AND r.zid=$2",&[&ENV,&ZID]).unwrap().get(0);
        if count == 1 {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(40), "no result");
        std::thread::sleep(Duration::from_millis(80));
    }
}
