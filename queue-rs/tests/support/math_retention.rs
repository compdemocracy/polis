//! The existing retention boundary, not a retention policy. All deletion is
//! explicit, in this disposable database, using the worker's actual grants.
use super::*;

struct WithInput;
impl Step for WithInput {
    fn kind(&self) -> MathKind {
        MathKind::Pca
    }
    fn read(&self, db: &mut Client, job: &JobContext) -> Result<math::Read, StepFailure> {
        bind_previous(db, job)
    }
    fn run(&self, job: &JobContext, _read: math::Read) -> Result<Output, StepFailure> {
        Ok(Output {
            output: job.job_id.to_string().into_bytes(),
            input: Some(b"shared step input".to_vec()),
            facts: json!({}),
            code_digest: CODE.into(),
        })
    }
}

fn admit(db: &mut Db, tick: i64) -> Admitted {
    db.tick(1, tick);
    let s = settings(&[1]);
    let d = due::due(&mut db.login(), &s)
        .unwrap()
        .due
        .into_iter()
        .find(|d| d.view.kind == MathKind::Pca)
        .unwrap();
    match admission::act(&mut db.login(), &s, &d).unwrap().outcome {
        Outcome::Admitted(a) => a,
        other => panic!("{other:?}"),
    }
}

fn complete(db: &Db) {
    // A new worker each time: no process-local history is needed.
    let cfg = db.config(&[("POLIS_JOBS_MATH_KINDS", "math_pca")]);
    let mut worker = math::start(&cfg, Steps::new().with(Box::new(WithInput))).unwrap();
    assert!(matches!(
        worker.pass().unwrap(),
        Pass::Ran {
            outcome: math::Outcome::Succeeded,
            ..
        }
    ));
}

fn counts(db: &mut Db) -> Vec<i64> {
    [
        "math_job_chains",
        "math_job_admissions",
        "math_job_inputs",
        "math_job_results",
        "polis_queue_jobs",
        "polis_queue_runs",
        "polis_queue_attempts",
        "polis_queue_logs",
        "delphi_jobs",
        "polis_queue_requests",
        "polis_queue_heads",
        "delphi_job_guards",
    ]
    .into_iter()
    .map(|table| {
        db.scalar(
            &format!("SELECT count(*) FROM {table} WHERE env=$1"),
            &[&ENV],
        )
    })
    .collect()
}

#[test]
fn history_is_not_expired_by_restart_or_removal_from_the_list() {
    let mut db = Db::new();
    for tick in 1..=8 {
        admit(&mut db, tick);
        complete(&db);
        let n = counts(&mut db);
        assert_eq!(n[0], 1);
        assert_eq!(n[1], tick);
        assert!(
            n[2] > tick,
            "captures and the shared step input remain stored"
        );
        assert_eq!(n[3], tick);
        assert_eq!(n[4], tick);
        assert_eq!(n[5], tick);
        assert_eq!(n[6], tick);
        assert!(n[7] >= tick, "completion manifests remain stored");
    }
    let before = counts(&mut db);
    for _ in 0..3 {
        // A different conversation is listed; a fresh connection reads it.
        assert!(pass(&db, &settings(&[2])).admitted().is_empty());
    }
    assert_eq!(counts(&mut db), before, "unlisting is not reclamation");
}

fn delete(c: &mut impl postgres::GenericClient, env: &str, job: Uuid) -> String {
    c.query_one("SELECT math_job_delete($1,$2)", &[&env, &job])
        .unwrap()
        .get(0)
}

fn without_result(c: &mut Client, job: Uuid, expected: &str, commit: bool) {
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL lock_timeout='100ms'; SET LOCAL statement_timeout='2s'")
        .unwrap();
    assert_eq!(
        tx.execute(
            "DELETE FROM math_job_results WHERE env=$1 AND job_id=$2",
            &[&ENV, &job]
        )
        .unwrap(),
        1
    );
    assert_eq!(delete(&mut tx, ENV, job), expected);
    if commit {
        tx.commit().unwrap();
    } else {
        tx.rollback().unwrap();
    }
}

#[test]
fn explicit_reclamation_splices_finished_history_and_removes_queue_records() {
    let mut db = Db::new();
    let a = admit(&mut db, 1);
    complete(&db);
    let b = admit(&mut db, 2);
    complete(&db);
    let c = admit(&mut db, 3);
    let mut worker = db.login();
    assert_eq!(
        delete(&mut worker, "another-environment", b.job_id),
        "missing"
    );
    assert_eq!(delete(&mut worker, ENV, c.job_id), "not_finished");
    assert_eq!(delete(&mut worker, ENV, b.job_id), "has_result");
    without_result(&mut worker, a.job_id, "named", false);
    without_result(&mut worker, b.job_id, "successor_unfinished", false);
    complete(&db);

    // The shared input cannot go while any stored result names it.
    let digest = polis_queue_adapter::jobs::sha256_hex(b"shared step input");
    let err = worker
        .execute(
            "DELETE FROM math_job_inputs WHERE env=$1 AND zid=1 AND digest=$2",
            &[&ENV, &digest],
        )
        .unwrap_err();
    assert_eq!(
        err.code(),
        Some(&postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
    );
    without_result(&mut worker, b.job_id, "deleted", true);
    let previous: Uuid = db.scalar(
        "SELECT previous_job_id FROM math_job_admissions WHERE env=$1 AND job_id=$2",
        &[&ENV, &c.job_id],
    );
    assert_eq!(previous, a.job_id);
    for table in [
        "math_job_admissions",
        "math_job_results",
        "polis_queue_jobs",
        "polis_queue_attempts",
        "delphi_jobs",
    ] {
        let n: i64 = db.scalar(
            &format!("SELECT count(*) FROM {table} WHERE env=$1 AND job_id=$2"),
            &[&ENV, &b.job_id],
        );
        assert_eq!(n, 0, "{table}");
    }
    assert_eq!(
        delete(&mut worker, ENV, b.job_id),
        "missing",
        "repeat is harmless"
    );

    // Restart still continues from the retained tail, not the deleted middle.
    let d = admit(&mut db, 4);
    assert_eq!(d.previous_job_id, Some(c.job_id));
    complete(&db);
    let retained_inputs = counts(&mut db)[2];
    for job in [d.job_id, c.job_id] {
        without_result(&mut worker, job, "deleted", true);
    }
    without_result(&mut worker, a.job_id, "named", false);
    // Explicitly retire the chain before removing its final result/root.
    worker.execute("UPDATE math_job_chains SET state='stopped', state_reason='test retirement' WHERE env=$1 AND root_job_id=$2", &[&ENV, &a.job_id]).unwrap();
    without_result(&mut worker, a.job_id, "deleted", true);
    let after = counts(&mut db);
    let mut expected = vec![0; after.len()];
    expected[2] = retained_inputs;
    assert_eq!(
        after, expected,
        "inputs are deliberately not collected by math_job_delete"
    );
    assert_eq!(
        worker
            .execute(
                "DELETE FROM math_job_inputs WHERE env=$1 AND zid=1",
                &[&ENV]
            )
            .unwrap(),
        retained_inputs as u64
    );
    assert_eq!(counts(&mut db), vec![0; expected.len()]);
}

#[test]
fn pending_captures_are_not_protected_by_the_result_input_foreign_key() {
    let mut db = Db::new();
    let job = admit(&mut db, 1);
    let mut worker = db.login();
    let mut tx = worker.transaction().unwrap();
    // This is deliberately rolled back. An input with no result reference
    // can still be needed by a queued job through its stored manifest.
    assert_eq!(
        tx.execute(
            "DELETE FROM math_job_inputs i WHERE i.env=$1 AND i.zid=1 AND i.digest=$2
         AND NOT EXISTS(SELECT 1 FROM math_job_results r
           WHERE r.env=i.env AND r.zid=i.zid AND r.input_digest=i.digest)",
            &[&ENV, &job.capture_digest],
        )
        .unwrap(),
        1
    );
    tx.rollback().unwrap();
    assert!(
        store::input(&mut worker, ENV, 1, &job.capture_digest)
            .unwrap()
            .is_some()
    );
    complete(&db);
}
