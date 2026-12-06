//! Selection happens before either lease or recovery touches a queue row.
use super::derived_worker::{admitted, expire, worker_with_scope};
use super::report_numbers_job::{admission_spec, admit};
use super::*;
use polis_topic_map::worker::{self, CrashAt, Pass, Scope};

const CLAIM: &str = "public.pq_claim_derived_by_operation(text,smallint,uuid,uuid,integer,text[])";
const REAP: &str = "public.pq_reap_derived_by_operation(text,uuid,integer,text[])";

// Use the existing admission contract to represent other operations, including
// older specifications without an operation. Their inputs are never executed.
fn other_job(db: &Db, source: &Value, operation: Option<&str>) -> String {
    let key = hex(&Sha256::digest(Uuid::new_v4().as_bytes()));
    let mut spec = json!({"key": key, "source": source});
    if let Some(name) = operation {
        spec["operation"] = json!(name);
    }
    let result = db.call(
        "SELECT pd_derived_admit($1,$2,$3::text::uuid,1424,$4,repeat('b',40))",
        &[&ENV, &key, &source["job_id"].as_str().unwrap(), &spec],
    );
    assert_eq!(result["outcome"], "enqueued");
    result["job_id"].as_str().unwrap().to_owned()
}

fn claim_and_expire(db: &Db, job: &str) {
    let claim = db.call(
        "SELECT pq_claim($1,1::smallint,$2,$3,60,'derived')",
        &[&ENV, &Uuid::new_v4(), &Uuid::new_v4()],
    );
    assert_eq!(claim["job_id"], job);
    expire(db, job);
}

fn make_eligible(db: &Db, job: &str) {
    db.admin()
        .execute(
            "UPDATE polis_queue_jobs SET eligible_at=clock_timestamp() WHERE job_id=$1::text::uuid",
            &[&job],
        )
        .unwrap();
}

fn snapshot(db: &Db, job: &str) -> Value {
    db.admin()
        .query_one(
            "SELECT jsonb_build_object('job', to_jsonb(q), 'attempts', (
          SELECT jsonb_agg(to_jsonb(a) ORDER BY a.attempt_id) FROM polis_queue_attempts a
          WHERE a.env=q.env AND a.job_id=q.job_id))
          FROM polis_queue_jobs q WHERE q.env=$1 AND q.job_id=$2::text::uuid",
            &[&ENV, &job],
        )
        .unwrap()
        .get(0)
}

#[test]
fn report_scope_selects_before_claim_and_recovery_while_the_default_handles_all_operations() {
    for setting in [None, Some("0"), Some("1")] {
        let db = Db::new();
        let spec = admission_spec(&db);
        let source = &spec["source"];
        let expired = other_job(&db, source, Some("topic_map"));
        claim_and_expire(&db, &expired);
        let unknown_due = other_job(&db, source, Some("future_operation"));
        claim_and_expire(&db, &unknown_due);
        let missing_due = other_job(&db, source, None);
        claim_and_expire(&db, &missing_due);
        let (_, map, _) = admitted(&db, Some(3));
        let report = admit(&db, &spec);
        assert_eq!(report["outcome"], "enqueued", "{report}");
        let numbers = report["job_id"].as_str().unwrap().to_owned();
        let missing = other_job(&db, source, None);
        let unknown = other_job(&db, source, Some("future_operation"));
        // All queued exclusions precede the report in the eligibility ordering.
        make_eligible(&db, &numbers);
        let excluded = [
            &expired,
            &unknown_due,
            &missing_due,
            &map,
            &missing,
            &unknown,
        ];
        let before = excluded.map(|id| snapshot(&db, id));

        let scope = Scope::load(&|key| {
            assert_eq!(key, worker::REPORT_ONLY);
            setting.map(str::to_owned)
        })
        .unwrap();
        let mut worker = worker_with_scope(&db, scope).unwrap();
        if setting == Some("1") {
            assert_eq!(worker.reap().unwrap(), 0);
            assert!(
                matches!(worker.pass_until(Some(CrashAt::AfterPut)).unwrap(),
                Pass::Crashed { job_id } if job_id == numbers)
            );
            let old = snapshot(&db, &numbers)["job"].clone();
            drop(worker);
            expire(&db, &numbers);
            let mut replacement = worker_with_scope(&db, scope).unwrap();
            assert_eq!(replacement.reap().unwrap(), 1);
            let retry = snapshot(&db, &numbers);
            assert_eq!(retry["job"]["state"], "retry_wait");
            assert_eq!(retry["attempts"][0]["outcome"], "expired");
            let renewed = db.call(
                "SELECT pq_heartbeat($1,$2::text::uuid,$3::text::uuid,$4::text::uuid,$5,60)",
                &[
                    &ENV,
                    &numbers,
                    &old["owner_id"].as_str().unwrap(),
                    &old["attempt_id"].as_str().unwrap(),
                    &old["lease_epoch"].as_i64().unwrap(),
                ],
            );
            assert_eq!(renewed["outcome"], "fenced");
            make_eligible(&db, &numbers);
            assert!(
                matches!(replacement.pass().unwrap(), Pass::Stored { job_id, outcome, .. }
                if job_id == numbers && outcome == "numbers")
            );
            assert_eq!(snapshot(&db, &numbers)["job"]["attempt_count"], 2);
            assert_eq!(replacement.pass().unwrap(), Pass::Idle);
            assert_eq!(replacement.reap().unwrap(), 0);
            assert_eq!(excluded.map(|id| snapshot(&db, id)), before);
        } else {
            assert_eq!(worker.reap().unwrap(), 3);
            assert_eq!(snapshot(&db, &expired)["job"]["state"], "retry_wait");
            assert!(matches!(worker.pass().unwrap(), Pass::Stored { job_id, .. } if job_id == map));
            assert_eq!(snapshot(&db, &numbers)["job"]["attempt_count"], 0);
        }
    }
}

#[test]
fn confined_worker_recovers_and_completes_blocs_while_a_topic_map_waits() {
    use polis_topic_map::blocs_storage as blocs;

    let db = Db::new();
    let (_, map, _) = admitted(&db, Some(3));
    let before = snapshot(&db, &map);
    let inputs = super::blocs_numbers_job::capture_fixture(&db);
    let spec = blocs::specification(ENV, 1424, &inputs).unwrap();
    let admission = blocs::admit(&mut db.executor(), true, &spec, &blocs::code_digest()).unwrap();
    assert_eq!(admission["outcome"], "enqueued");
    let id = admission["job_id"].as_str().unwrap();

    let mut worker = worker_with_scope(&db, Scope::Reports).unwrap();
    assert!(
        matches!(worker.pass_until(Some(CrashAt::AfterPut)).unwrap(),
        Pass::Crashed { job_id } if job_id == id)
    );
    drop(worker);
    expire(&db, id);

    let mut replacement = worker_with_scope(&db, Scope::Reports).unwrap();
    assert_eq!(replacement.reap().unwrap(), 1);
    assert_eq!(snapshot(&db, id)["attempts"][0]["outcome"], "expired");
    make_eligible(&db, id);
    assert!(matches!(replacement.pass().unwrap(),
        Pass::Stored { job_id, outcome, .. } if job_id == id && outcome == "numbers"));
    let stored = snapshot(&db, id);
    assert_eq!(stored["job"]["state"], "succeeded");
    assert_eq!(stored["job"]["attempt_count"], 2);
    assert_eq!(replacement.pass().unwrap(), Pass::Idle);
    assert_eq!(snapshot(&db, &map), before);
}

#[test]
fn caller_supplied_operations_control_recovery_pages_and_leave_participation_writable() {
    let db = Db::new();
    let spec = admission_spec(&db);
    let source = &spec["source"];
    let parked = other_job(&db, source, Some("blocs_numbers"));
    let exhausted = other_job(&db, source, None);
    db.admin()
        .execute(
            "UPDATE polis_queue_jobs SET state='parked' WHERE job_id=$1::text::uuid",
            &[&parked],
        )
        .unwrap();
    db.admin()
        .execute(
            "UPDATE polis_queue_jobs SET attempt_count=max_attempts WHERE job_id=$1::text::uuid",
            &[&exhausted],
        )
        .unwrap();
    let before = [snapshot(&db, &parked), snapshot(&db, &exhausted)];

    let ops = vec!["topic_map"];
    let mut ids = vec![];
    for _ in 0..2 {
        let id = other_job(&db, source, Some("topic_map"));
        let lease = db.call(
            "SELECT pq_claim_derived_by_operation($1,1::smallint,$2,$3,60,$4)",
            &[&ENV, &Uuid::new_v4(), &Uuid::new_v4(), &ops],
        );
        assert_eq!(lease["job_id"], id);
        expire(&db, &id);
        ids.push(id);
    }
    ids.sort();
    let mut client = db.executor();
    let mut tx = client.transaction().unwrap();
    let mut after = None::<Uuid>;
    for id in ids {
        let page: Value = tx
            .query_one(
                "SELECT pq_reap_derived_by_operation($1,$2,1,$3)",
                &[&ENV, &after, &ops],
            )
            .unwrap()
            .get(0);
        assert_eq!(page["transitions"].as_array().unwrap().len(), 1);
        assert_eq!(page["transitions"][0]["job_id"], id);
        assert_eq!(page["next_after_job_id"], id);
        after = Some(id.parse().unwrap());
    }
    let page: Value = tx
        .query_one(
            "SELECT pq_reap_derived_by_operation($1,$2,1,$3)",
            &[&ENV, &after, &ops],
        )
        .unwrap()
        .get(0);
    assert!(page["next_after_job_id"].is_null());
    assert_eq!(page["transitions"], json!([]));
    // While recovery still holds its actual locks, an independent writer can
    // acquire the relation locks and the conversation's non-key update lock.
    db.admin()
        .batch_execute(
            "BEGIN;
        LOCK TABLE votes, comments, participants, conversations IN ROW EXCLUSIVE MODE NOWAIT;
        SELECT zid FROM conversations WHERE zid=1424 FOR NO KEY UPDATE NOWAIT;
        ROLLBACK",
        )
        .unwrap();
    tx.commit().unwrap();
    assert_eq!([snapshot(&db, &parked), snapshot(&db, &exhausted)], before);
}

#[test]
fn operation_list_bounds_and_executor_privileges() {
    let db = Db::new();
    for sql in [
        "SELECT pq_claim_derived_by_operation('test',1::smallint,gen_random_uuid(),gen_random_uuid(),60,$1)",
        "SELECT pq_reap_derived_by_operation('test',NULL,100,$1)",
    ] {
        for list in [None, Some(vec![]), Some(vec!["example"; 17])] {
            let err = db.executor().query_one(sql, &[&list]).unwrap_err();
            assert_eq!(
                err.as_db_error().unwrap().message(),
                "invalid derived operation list"
            );
        }
        db.executor()
            .query_one(sql, &[&vec!["example"; 16]])
            .unwrap();
    }
    for signature in [CLAIM, REAP] {
        let restricted: bool = db
            .admin()
            .query_one(
                "SELECT proowner='polis_queue_owner'::regrole AND prosecdef
             AND proconfig=ARRAY['search_path=pg_catalog, pg_temp']
             AND has_function_privilege('polis_queue_executor', oid, 'EXECUTE')
             AND NOT EXISTS (SELECT FROM aclexplode(proacl)
               WHERE grantee NOT IN (proowner, 'polis_queue_executor'::regrole))
             FROM pg_proc WHERE oid=$1::text::regprocedure",
                &[&signature],
            )
            .unwrap()
            .get(0);
        assert!(restricted, "{signature}");
    }
}

#[test]
fn existing_derived_jobs_work_after_upgrade_and_each_function_is_required() {
    const MIGRATION: &str = "000059_derived_queue_by_operation.sql";
    let db = Db::new_without(MIGRATION);
    let spec = admission_spec(&db);
    let numbers = admit(&db, &spec)["job_id"].as_str().unwrap().to_owned();
    let before = snapshot(&db, &numbers);
    let missing_function = || {
        let err = worker_with_scope(&db, Scope::Reports).err().unwrap();
        assert!(err.contains(worker::REPORT_ONLY), "{err}");
    };
    missing_function();
    assert_eq!(snapshot(&db, &numbers), before);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server/postgres/migrations");
    let release = polis_migrate::load(&root).unwrap();
    let mut runner = polis_migrate::connect(&format!(
        "{}?sslmode=disable",
        url_for(&db.name, "postgres")
    ))
    .unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    let status: String = runner
        .query_one(
            "SELECT status FROM public.migrations WHERE name=$1",
            &[&MIGRATION],
        )
        .unwrap()
        .get(0);
    assert_eq!(status, "APPLIED");
    assert_eq!(polis_migrate::apply(&mut runner, &release).unwrap(), 0);
    let mut worker = worker_with_scope(&db, Scope::Reports).unwrap();
    assert!(matches!(worker.pass().unwrap(), Pass::Stored { job_id, .. } if job_id == numbers));
    let stored = snapshot(&db, &numbers);
    let mut admin = db.admin();
    for signature in [CLAIM, REAP] {
        admin
            .batch_execute(&format!(
                "ALTER FUNCTION {signature} RENAME TO temporarily_absent"
            ))
            .unwrap();
        missing_function();
        let (name, args) = signature.split_once('(').unwrap();
        admin
            .batch_execute(&format!(
                "ALTER FUNCTION public.temporarily_absent({args} RENAME TO {}",
                name.strip_prefix("public.").unwrap()
            ))
            .unwrap();
    }
    admin.batch_execute(include_str!("../../../../server/postgres/migrations/down/000059_remove_derived_queue_by_operation.sql")).unwrap();
    missing_function();
    assert_eq!(snapshot(&db, &numbers), stored);
    worker_with_scope(&db, Scope::All).unwrap().reap().unwrap();
}

#[test]
fn malformed_scope_stops_startup_before_connecting() {
    for value in ["", "true", " 1", "2"] {
        let err = worker::daemon(|key| match key {
            worker::SWITCH => Some("1".into()),
            worker::REPORT_ONLY => Some(value.into()),
            _ => None,
        })
        .unwrap_err();
        assert!(err.contains(worker::REPORT_ONLY), "{err}");
    }
}

#[cfg(unix)]
#[test]
fn non_utf8_scope_is_rejected_by_the_worker_command() {
    use std::os::unix::ffi::OsStrExt;

    let output = Command::new(env!("CARGO_BIN_EXE_polis-topic-map"))
        .arg("derived-worker")
        .env_clear()
        .env(worker::SWITCH, "1")
        .env(worker::REPORT_ONLY, std::ffi::OsStr::from_bytes(&[0xff]))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains(worker::REPORT_ONLY));
}

#[test]
fn worker_command_passes_its_scope_to_the_poll_loop() {
    use std::time::{Duration, Instant};
    let db = Db::new();
    let spec = admission_spec(&db);
    let (_, map, _) = admitted(&db, Some(3));
    let before = snapshot(&db, &map);
    let numbers = admit(&db, &spec)["job_id"].as_str().unwrap().to_owned();
    let mut process = Command::new(env!("CARGO_BIN_EXE_polis-topic-map"))
        .arg("derived-worker")
        .env_clear()
        .env(worker::SWITCH, "1")
        .env(worker::REPORT_ONLY, "1")
        .env("POLIS_JOBS_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env("QUEUE_DATABASE_URL", url_for(&db.name, &db.login))
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(20);
    let mut observer = db.admin();
    let status = loop {
        let status = observer
            .query_one(
                "SELECT state FROM polis_queue_jobs WHERE job_id=$1::text::uuid",
                &[&numbers],
            )
            .map(|r| r.get::<_, String>(0));
        if !matches!(&status, Ok(state) if state == "queued" || state == "running")
            || Instant::now() >= until
            || process.try_wait().unwrap().is_some()
        {
            break status;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let _ = process.kill();
    process.wait().unwrap();
    assert_eq!(status.unwrap(), "succeeded");
    assert_eq!(snapshot(&db, &map), before);
}
