//! Recorded marks attached only to verified, completed factor jobs.
//! Use the same disposable PostgreSQL 17 setup as the worker tests.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]
use polis_learning_draw::{
    Active, Answer, Candidate, MAX_AGE_MS, Mode as DrawMode, Response, ShadowInput, Snapshot,
    importance::{Counts, Profile, Weighting},
};
use polis_pca_kmeans::{Tid, VoteChoice, votes::StorageConvention};
use polis_queue_adapter::jobs::{
    config::{self, Load},
    math::{
        self, Outcome, Pass,
        due::MathSettings,
        store::{self, JobContext, Lease, ResultRow},
    },
};
use polis_vote_factors::{
    admit, expected,
    importance::{Mark, Target, train},
    marks::{Mode, Readout, read, read_with},
    steps,
};
use postgres::{Client, NoTls};
use serde_json::json;
use std::path::Path;
use uuid::Uuid;

const ZID: i32 = 1;
const ENV: &str = "factors_marks_test";
const LABEL: &str = "prod";
const T: i64 = 1_700_000_000_000;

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
    fn new(through_migration_61: bool) -> Self {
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
        let mut release = polis_migrate::load(&path).unwrap();
        if through_migration_61 {
            // Test a fresh DB with the real historical migration prefix.
            let end = release
                .migrations
                .iter()
                .position(|m| m.name == "000061_add_math_routing_latest.sql")
                .unwrap();
            release.migrations.truncate(end + 1);
        }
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

// Made-up data. All voting participants are distinct from the comment
// authors by construction. Production rows cannot establish that fact.
fn seed(db: &mut Client) {
    use VoteChoice::{Agree, Disagree, Pass};
    let mut tx = db.transaction().unwrap();
    let insert = tx
        .prepare(
            "INSERT INTO votes(zid,tid,pid,created,vote,high_priority)
      VALUES($1,$2,$3,$4,$5,$6)",
        )
        .unwrap();
    let mut add = |tid: i32, pid: i32, time: i64, choice: VoteChoice, flag: bool| {
        let stored = StorageConvention::CURRENT.encode(choice) as i16;
        tx.execute(&insert, &[&ZID, &tid, &pid, &time, &stored, &flag])
            .unwrap();
    };
    for tid in 0..10 {
        for pid in 1..=500 {
            let choice = [Agree, Disagree, Pass][((pid + tid) % 3) as usize];
            add(tid, pid, T - 1, choice, pid % (tid + 3) == 0);
        }
    }
    // Last event of page one and first event of page two disagree on the flag.
    add(9, 500, T - 1, Pass, true);
    add(10, 1, T - 3, Agree, true);
    add(10, 1, T, Disagree, false);
    add(10, 2, T - 2, Pass, false);
    add(10, 2, T, Agree, true);
    for _ in 0..2 {
        add(10, 3, T, Pass, true);
    }
    // Same-time conflicting votes cannot identify one event, even with identical flags.
    add(10, 4, T, Agree, false);
    add(10, 4, T, Disagree, false);
    add(11, 1, T, Pass, true);
    add(11, 1, T, Pass, false);
    add(12, 1, T, Agree, true);
    add(13, 1, T, Disagree, true);
    add(14, 1, T + 1, Pass, true);
    tx.commit().unwrap();
}

fn publish(db: &mut Client, tick: i64) {
    let doc = json!({
        "zid": ZID, "math_tick":tick, "n":500, "tids":(0..=13).collect::<Vec<_>>(),
        "in-conv":[], "mod-out":[12],"meta-tids":[13],
        "pca":{"center":[],"comps":[]},"base-clusters":{},"group-clusters":[],
    });
    db.execute("INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
        VALUES($1,$2,$3,$4,$5,1,$6)
        ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data, math_tick=EXCLUDED.math_tick,
         modified=EXCLUDED.modified", &[&ZID,&LABEL,&doc,&T,&tick,&(T+tick)]).unwrap();
}

#[test]
fn stored_flags_bound_to_a_verified_factor_prefix() {
    exercise(false);
}

#[test]
fn factors_and_marks_work_through_migration_61() {
    exercise(true);
}

fn exercise(through_migration_61: bool) {
    let f = Fixture::new(through_migration_61);
    let mut db = Client::connect(&f.url("postgres"), NoTls).unwrap();
    let mut reader = Client::connect(&f.url(&f.login), NoTls).unwrap();
    if through_migration_61 {
        let check=reader.query_one("SELECT has_column_privilege(current_user,'public.comments','velocity','SELECT'),has_column_privilege(current_user,'public.conversations','strict_moderation','SELECT')",&[]).unwrap();
        assert!(!check.get::<_, bool>(0));
        assert!(!check.get::<_, bool>(1));
    }
    let s = MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        max_capture_bytes: 4 * 1024 * 1024,
    };
    let mut worker = f.worker(&s);
    seed(&mut db);
    publish(&mut db, 1);
    let first = drive(&mut worker, &mut reader, &s);
    let job = context(&mut db, &mut reader, first.job_id);
    let id = expected(&first, &job).unwrap();
    let mut wrong = id;
    wrong.capture[0] ^= 1;
    for (mode, want) in [
        (Mode::default(), Readout::Disabled),
        (Mode::Unknown, Readout::Unknown),
    ] {
        let out = read_with(
            &mut reader,
            &first,
            &job,
            &wrong,
            T,
            mode,
            |_| -> anyhow::Result<()> { panic!("disabled callback") },
        )
        .unwrap();
        assert_eq!(out, (want, None));
    }
    assert!(read(&mut reader, &first, &job, &wrong, T, Mode::Observed).is_err());
    assert!(
        read(
            &mut reader,
            &first,
            &job,
            &id,
            T + MAX_AGE_MS + 1,
            Mode::Observed
        )
        .is_err()
    );
    let (Readout::Observed(summary), Some(model)) = read_with(
        &mut reader,
        &first,
        &job,
        &id,
        T + 1,
        Mode::Observed,
        |rows| {
            assert_eq!(rows.len(), 5005);
            assert!(
                rows.iter()
                    .all(|x| matches!(x.mark, Mark::Unavailable | Mark::ExportOnly(_)))
            );
            let row = |pid| {
                rows.iter()
                    .find(|x| x.vote.tid == Tid(10) && x.vote.pid.0 == pid)
                    .unwrap()
            };
            assert_eq!(row(1).vote.choice, VoteChoice::Disagree);
            assert!(row(1).mark == Mark::ExportOnly(false));
            assert_eq!(row(2).vote.choice, VoteChoice::Agree);
            assert!(row(2).mark == Mark::ExportOnly(true));
            assert_eq!(row(3).vote.choice, VoteChoice::Pass);
            assert!(row(3).mark == Mark::ExportOnly(true));
            assert!(row(4).mark == Mark::Unavailable);
            let cutoff = id.last_vote_ms.checked_add(1).unwrap();
            assert!(train(rows, Target::Offered, cutoff).is_err());
            Ok(train(rows, Target::RecordedFlag, cutoff).unwrap())
        },
    )
    .unwrap() else {
        panic!("no recorded flags")
    };
    assert_eq!(summary.ambiguous, 3);
    let counts = summary.counts();
    assert_eq!(counts.len(), 12);
    for tid in 0..10 {
        assert_eq!(
            counts[tid as usize],
            Counts {
                tid,
                responses: 500 - u32::from(tid == 9),
                marked: 500 / (tid as u32 + 3)
            }
        );
    }
    assert_eq!(
        counts[10],
        Counts {
            tid: 10,
            responses: 3,
            marked: 2
        }
    );
    assert_eq!(
        counts[11],
        Counts {
            tid: 11,
            responses: 0,
            marked: 0
        }
    );
    let seen: u32 = counts.iter().map(|x| x.responses).sum();
    let yes: u32 = counts.iter().map(|x| x.marked).sum();
    let pred = model.predict(&[], Tid(10), T + 2).unwrap();
    assert_eq!(
        pred.overall,
        (f64::from(yes) + 1.) / (f64::from(seen) + 20.)
    );

    // Feed the measured counts into all four variants. Only the protected
    // comment's original mass is invariant under every variant.
    let snap = Snapshot::load(&first.output, id, T + 1).unwrap();
    let profile = Profile::new(&snap, &id, &counts).unwrap();
    let history = [0, 1, 2, 3, 4].map(|tid| Response {
        tid,
        answer: Answer::Agree,
    });
    let candidates = [5, 6, 7, 10].map(|tid| Candidate {
        tid,
        base_weight: 1.,
        protected: tid == 10,
    });
    let request = ShadowInput {
        mode: DrawMode::Shadow,
        active: Some(Active {
            snapshot: &snap,
            expected: &id,
            now_ms: T + 1,
        }),
        history: &history,
        candidates: &candidates,
    };
    for weighting in Weighting::ALL {
        let plan = request.important(&profile, weighting).unwrap();
        assert_eq!(plan.probabilities()[3], 0.25);
        assert!((plan.probabilities().iter().sum::<f64>() - 1.).abs() < 1e-12);
    }

    // Start each read as a role that cannot read votes. The reader must
    // assume the math role and give it back on both commit and rollback.
    reader
        .batch_execute("SET ROLE polis_queue_executor")
        .unwrap();
    let check_executor = |reader: &mut Client| {
        let row = reader.query_one(
            "SELECT current_user::text, has_table_privilege(current_user, 'public.votes', 'SELECT')",
            &[],
        ).unwrap();
        assert_eq!(row.get::<_, String>(0), "polis_queue_executor");
        assert!(!row.get::<_, bool>(1));
    };
    check_executor(&mut reader);
    let current = |reader: &mut Client| read(reader, &first, &job, &id, T + 1, Mode::Observed);
    let Readout::Observed(same) = current(&mut reader).unwrap() else {
        panic!()
    };
    assert_eq!(same, summary);
    check_executor(&mut reader);

    // A change to a superseded flag leaves every count and vote unchanged
    // but must still be distinguishable at the source.
    db.execute(
        "UPDATE votes SET high_priority=false WHERE zid=$1 AND tid=10 AND pid=1 AND created=$2",
        &[&ZID, &(T - 3)],
    )
    .unwrap();
    let Readout::Observed(changed) = current(&mut reader).unwrap() else {
        panic!()
    };
    assert_ne!(changed.marks_sha256, summary.marks_sha256);
    assert_eq!(changed.counts(), counts);
    // A change to the choice invalidates the admitted vote hash. This also
    // applies to a moderated-out row, even though its flag is never counted.
    let change = |db: &mut Client, choice| {
        let stored = StorageConvention::CURRENT.encode(choice) as i16;
        assert_eq!(
            db.execute(
                "UPDATE votes SET vote=$1 WHERE zid=$2 AND tid=12",
                &[&stored, &ZID]
            )
            .unwrap(),
            1
        );
    };
    change(&mut db, VoteChoice::Disagree);
    assert!(current(&mut reader).is_err());
    change(&mut db, VoteChoice::Agree);
    assert_eq!(current(&mut reader).unwrap(), Readout::Observed(changed));

    // A newer math update supersedes the active capture even before its
    // factors are ready. It becomes the only admissible tail once committed.
    publish(&mut db, 2);
    assert!(current(&mut reader).is_err());
    check_executor(&mut reader);
    reader.batch_execute("RESET ROLE").unwrap();
    let second = drive(&mut worker, &mut reader, &s);
    assert!(current(&mut reader).is_err());
    let new_job = context(&mut db, &mut reader, second.job_id);
    let new_id = expected(&second, &new_job).unwrap();
    assert!(
        read(
            &mut reader,
            &second,
            &new_job,
            &new_id,
            T + 2,
            Mode::Observed
        )
        .is_ok()
    );
    assert!(read(&mut reader, &second, &job, &id, T + 2, Mode::Observed).is_err());
}
