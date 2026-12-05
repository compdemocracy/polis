//! The actual numbers worker publishes through the release's functions; the
//! route reads through its own restricted login and pool, without fixtures.
use super::*;
use crate::delphi_topic_map::tests::{
    self as map, database_tests, migrated_database_tests::Migrated,
};
use crate::delphi_topic_report::{State, pool_limits};
use polis_queue_adapter::jobs::transport::Connector;
use polis_topic_map::{report_numbers as numbers, worker};
use serde_json::{Value, json};
use std::sync::Arc;

const ENV: &str = "test";
const REPORT_ID: &str = "r0generatedreport0000";

struct Database {
    db: Migrated,
    reader: String,
    inputs: numbers::contract::Inputs,
}

impl Database {
    fn new() -> Self {
        let db = Migrated::new();
        let reader = format!("topic_report_reader_{}", std::process::id());
        let mut admin = db.connect("postgres");
        admin
            .batch_execute(&format!(
                "DROP ROLE IF EXISTS {reader}; CREATE ROLE {reader} LOGIN;
             GRANT polis_topic_report_reader TO {reader};
             GRANT SELECT(report_id,zid) ON reports TO {reader};
             GRANT SELECT ON delphi_result_jobs,delphi_result_publications TO {reader};
             GRANT EXECUTE ON FUNCTION pd_result_artifact_wire(text,uuid,text),
               pd_topic_report_atom(text,uuid) TO {reader};
             INSERT INTO users(uid,hname) VALUES(1,'generated report owner');
             INSERT INTO conversations(zid,owner,topic) VALUES({},1,'generated report');
             INSERT INTO reports(report_id,zid) VALUES('{REPORT_ID}',{});",
                map::ZID,
                map::ZID,
            ))
            .unwrap();
        // This helper applies the entire release chain. Assert the dependency
        // explicitly so a partial migration set cannot masquerade as coverage.
        assert_eq!(admin.query_one("SELECT count(*) FROM pg_proc WHERE proname IN ('pd_topic_report_admit','pd_topic_report_atom')", &[]).unwrap().get::<_,i64>(0), 2);
        let family =
            database_tests::map_family(map::ZID, &database_tests::stored(map::document(3, "j")));
        let source = db.writer_families(
            "delphi",
            json!({"selection":"participant_visible/1"}),
            &[("Delphi_TopicMapDocument", &family)],
        );
        let case: Value = serde_json::from_str(include_str!(
            "../../polis-contracts/tests/fixtures/topic-report/three-groups.case.json"
        ))
        .unwrap();
        let mut inputs: numbers::contract::Inputs =
            serde_json::from_value(case["inputs"].clone()).unwrap();
        inputs.run.job_id = source;
        inputs.freshness = Some(numbers::contract::Freshness {
            vote_count: 0,
            comment_count: inputs.comments.len() as u64,
            newest_vote_created_ms: None,
        });
        admin
            .execute(
                "INSERT INTO participants(zid,pid,uid) VALUES($1,0,1)",
                &[&map::ZID],
            )
            .unwrap();
        for comment in &inputs.comments {
            admin
                .execute(
                    "INSERT INTO comments(zid,tid,uid,pid,txt,mod) VALUES($1,$2,1,0,$3,1)",
                    &[&map::ZID, &comment.id, &comment.text],
                )
                .unwrap();
        }
        Self { db, reader, inputs }
    }

    fn app(&self) -> Arc<crate::route::App> {
        let mut app = map::app();
        app.delphi_topic_report = State::default();
        app.delphi_topic_report_db = Some(crate::db::Pool::new(
            Connector::Plain(Box::new(self.db.config(&self.db.name, &self.reader))),
            pool_limits(),
        ));
        app.delphi_topic_report_env = ENV.into();
        Arc::new(app)
    }

    fn admit(&self, captured: u64) -> (String, String) {
        let mut inputs = self.inputs.clone();
        inputs.read_at_ms = captured;
        let mut spec = numbers::specification(ENV, map::ZID, &inputs).unwrap();
        let atom = spec["atom"]
            .as_object_mut()
            .unwrap()
            .remove("wire")
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned();
        // Direct release admission seeds independent captures without the CLI's
        // hourly launch policy. All execution and publication use the worker.
        let reply: Value = self
            .db
            .connect(&self.db.writer)
            .query_one(
                "SELECT pd_topic_report_admit($1,$2,$3::text::uuid,$4,$5,$6,$7)",
                &[
                    &ENV,
                    &spec["key"].as_str().unwrap(),
                    &inputs.run.job_id,
                    &map::ZID,
                    &spec,
                    &atom,
                    &"b".repeat(64),
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(reply["outcome"], "enqueued", "{reply}");
        let report =
            numbers::contract::numbers::work_out(&inputs, &numbers::contract::Rule::PRODUCT)
                .unwrap();
        (
            reply["job_id"].as_str().unwrap().into(),
            report.numbers_sha256().unwrap(),
        )
    }

    fn worker(&self) -> worker::Worker {
        let dsn = self.db.url(&self.db.writer);
        let get = move |key: &str| match key {
            "QUEUE_DATABASE_URL" => Some(dsn.clone()),
            "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
            _ => None,
        };
        worker::Worker::new(worker::Config {
            env: ENV.into(),
            connector: Arc::new(worker::connector(&get).unwrap()),
            reader: Box::new(move |deadline| {
                worker::connector(&get)
                    .unwrap()
                    .connect_bounded(deadline, std::time::Duration::from_secs(30))
                    .map_err(|e| e.to_string())
            }),
            lease_seconds: 60,
            bounds: worker::Bounds::default(),
        })
        .unwrap()
    }

    fn work(&self) {
        let pass = self.worker().pass().unwrap();
        assert!(
            matches!(pass, worker::Pass::Stored { ref finalize, .. } if finalize == "succeeded"),
            "{pass:?}"
        );
    }

    fn wire(&self, job: &str) -> String {
        self.db.connect("postgres").query_one("SELECT codec_wire FROM delphi_result_families f JOIN delphi_result_batches b USING(env,batch_id) WHERE b.env=$1 AND b.job_id=$2::text::uuid AND f.family=$3", &[&ENV,&job,&FAMILY]).unwrap().get(0)
    }

    // Deliberately corrupt an immutable stored family as a superuser, to test
    // reader refusal independently of the writer's own validation.
    fn corrupt(&self, job: &str, wire: &str) {
        let mut c = self.db.connect("postgres");
        let mut tx = c.transaction().unwrap();
        tx.batch_execute("SET LOCAL session_replication_role=replica")
            .unwrap();
        tx.execute("UPDATE delphi_result_families f SET codec_wire=$3,content_sha=encode(sha256(convert_to($3,'UTF8')),'hex') FROM delphi_result_batches b WHERE b.env=f.env AND b.batch_id=f.batch_id AND b.env=$1 AND b.job_id=$2::text::uuid AND f.family=$4", &[&ENV,&job,&wire,&FAMILY]).unwrap();
        tx.commit().unwrap();
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        let mut c = self.db.connect("postgres");
        c.batch_execute(&format!(
            "DROP OWNED BY {}; DROP ROLE {};",
            self.reader, self.reader
        ))
        .unwrap();
    }
}

fn ask(
    app: Arc<crate::route::App>,
    version: Option<&str>,
    tag: Option<&str>,
) -> crate::http::Outgoing {
    let mut target = format!("/api/v3/delphi/topicReport?report_id={REPORT_ID}");
    if let Some(version) = version {
        target.push_str(&format!("&version={version}"));
    }
    let mut request = map::get(&target);
    if let Some(tag) = tag {
        request.headers = crate::http::Headers::from_raw([("if-none-match", tag)]);
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(crate::dispatch(app, None, request))
}

fn body(out: &crate::http::Outgoing) -> Value {
    assert_eq!(out.status, 200, "{}", map::text(out));
    serde_json::from_str(&map::text(out)).unwrap()
}

#[test]
fn completed_worker_captures_are_served_with_their_baselines_and_dated_versions() {
    let db = Database::new();
    let app = db.app();
    assert_eq!(body(&ask(app.clone(), None, None))["reason"], "not_stored");
    let time = db.inputs.read_at_ms;
    let (pending, first_sha) = db.admit(time);
    assert_eq!(body(&ask(app.clone(), None, None))["reason"], "not_stored");
    db.work();
    let mut other_env = db.app();
    Arc::get_mut(&mut other_env)
        .unwrap()
        .delphi_topic_report_env = "other".into();
    assert_eq!(body(&ask(other_env, None, None))["reason"], "not_stored");
    let first = ask(app.clone(), None, None);
    let value = body(&first);
    assert_eq!(value["version"], first_sha);
    assert_eq!(value["freshness"]["status"], "fresh");
    assert_eq!(value["freshness"]["new_votes"], 0);
    assert_eq!(value["freshness"]["new_comments"], 0);
    assert!(value["how_groups_differ"].is_null());
    let again = ask(app.clone(), None, map::header(&first, "ETag"));
    if again.status == 200 {
        // observation can cross a clock minute
        let observed = body(&again);
        assert_eq!(observed["version"], first_sha);
        assert_eq!(observed["freshness"]["status"], "fresh");
    } else {
        assert_eq!(again.status, 304);
    }
    // Fill beyond the recent document window, then complete an older capture
    // last: ordering must still follow captured time, not job completion.
    let mut newest_sha = String::new();
    for step in [2, 3, 4, 5, 1] {
        let (_, sha) = db.admit(time + step * 60_000);
        db.work();
        if step == 5 {
            newest_sha = sha;
        }
    }
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], newest_sha);
    assert_eq!(latest["versions"].as_array().unwrap().len(), MAX_DOCUMENTS);
    assert!(
        !latest["versions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["numbers_sha256"] == first_sha)
    );
    let older = body(&ask(app.clone(), Some(&first_sha), None));
    assert_eq!(older["version"], first_sha);
    assert_eq!(older["freshness"]["captured_at_ms"], time);
    assert_eq!(older["versions"].as_array().unwrap().len(), MAX_DOCUMENTS);
    assert_eq!(ask(app.clone(), Some(&"f".repeat(64)), None).status, 404);
    let mut owner = db.db.connect("postgres");
    owner.execute("INSERT INTO comments(zid,tid,uid,pid,txt,active) VALUES($1,9000,1,0,'generated new comment',false)", &[&map::ZID]).unwrap();
    let stale = body(&ask(
        app.clone(),
        Some(&first_sha),
        map::header(&first, "ETag"),
    ));
    assert_eq!(stale["freshness"]["status"], "stale");
    assert_eq!(stale["freshness"]["new_comments"], 1);
    let tid = db.inputs.comments[0].id;
    owner
        .execute(
            "UPDATE comments SET active=false WHERE zid=$1 AND tid=$2",
            &[&map::ZID, &tid],
        )
        .unwrap();
    let filtered = body(&ask(app.clone(), Some(&first_sha), None));
    assert!(
        !filtered["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == tid)
    );
    assert_eq!(filtered["version"], first_sha);
    // The login has only read capabilities, not queue execution or raw atoms.
    let mut reader = db.db.connect(&db.reader);
    assert!(reader.query("SELECT * FROM math_job_inputs", &[]).is_err());
    assert!(
        reader
            .execute("UPDATE comments SET active=true WHERE zid=$1", &[&map::ZID])
            .is_err()
    );
    assert!(
        !reader
            .query_one(
                "SELECT pg_has_role(current_user,'polis_queue_executor','USAGE')",
                &[]
            )
            .unwrap()
            .get::<_, bool>(0)
    );
    assert!(!pending.is_empty());
}

#[test]
fn stored_digest_binding_and_size_failures_are_refused_before_serving() {
    let db = Database::new();
    let (job, _) = db.admit(db.inputs.read_at_ms);
    db.work();
    let good = db.wire(&job);
    let app = db.app();
    body(&ask(app.clone(), None, None));
    db.corrupt(
        &job,
        &good.replace(&job, "00000000-0000-4000-8000-000000000099"),
    );
    assert_eq!(ask(app.clone(), None, None).status, 500);
    // Every row needs its producer; SQL bool_and must not ignore a missing
    // producer on the document merely because the digest row has one.
    let mut missing: Vec<Value> = good
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    missing[1].as_object_mut().unwrap().remove("job_id");
    db.corrupt(
        &job,
        &missing
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    assert_eq!(ask(app.clone(), None, None).status, 500);
    // A valid digest does not excuse an output bound to another source run.
    let mut rebound: Vec<Value> = good
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut document: crate::delphi_topic_report::Report =
        serde_json::from_str(rebound[1]["body"]["S"].as_str().unwrap()).unwrap();
    document.run.job_id = "00000000-0000-4000-8000-000000000098".into();
    let document = serde_json::to_string(&document).unwrap();
    rebound[1]["body"]["S"] = json!(document);
    rebound[2]["body"]["S"] = json!(format!("{:x}", Sha256::digest(document.as_bytes())));
    db.corrupt(
        &job,
        &rebound
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    assert_eq!(ask(app.clone(), None, None).status, 500);
    // Replace an actual document byte without updating its stored digest.
    let mut lines: Vec<Value> = good
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    lines[1]["body"]["S"] = json!(format!("{} ", lines[1]["body"]["S"].as_str().unwrap()));
    let changed = lines
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    db.corrupt(&job, &changed);
    assert_eq!(ask(app.clone(), None, None).status, 500);
    // Invalid JSON beyond the family byte bound must yield a size refusal,
    // not an attempted JSON decode or an unbounded transfer to the API.
    db.corrupt(&job, &"x".repeat(MAX_FAMILY_BYTES as usize + 1));
    assert_eq!(ask(app.clone(), None, None).status, 422);
    db.corrupt(&job, &good);
    body(&ask(app.clone(), None, None));
    // Combined size is checked too, even though each family fits alone.
    let mut jobs = vec![job];
    for step in 1..4 {
        let (job, _) = db.admit(db.inputs.read_at_ms + step * 60_000);
        db.work();
        jobs.push(job);
    }
    for job in jobs {
        let mut lines: Vec<Value> = db
            .wire(&job)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        lines[1]["body"]["S"] = json!("x".repeat(1_100_000));
        db.corrupt(
            &job,
            &lines
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let rows = db
        .db
        .connect(&db.reader)
        .query(
            SELECT,
            &[
                &ENV,
                &map::ZID,
                &FAMILY,
                &MAX_FAMILY_BYTES,
                &None::<String>,
                &(MAX_DOCUMENTS as i64),
                &(MAX_STORED_BYTES as i64),
            ],
        )
        .unwrap();
    assert_eq!(rows.len(), MAX_DOCUMENTS);
    for row in rows {
        assert!(row.get::<_, bool>(0));
        assert!(row.get::<_, Option<Vec<u8>>>(6).is_none());
        assert!(row.get::<_, Option<Vec<u8>>>(7).is_none());
    }
    assert_eq!(ask(app.clone(), None, None).status, 422);
    // A missing atom must not make SQL's NULL arithmetic erase document
    // bytes from the aggregate budget.
    let mut owner = db.db.connect("postgres");
    let mut tx = owner.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role=replica")
        .unwrap();
    tx.execute("UPDATE delphi_jobs SET config_effective=jsonb_set(config_effective,'{derived,atom,sha256}',to_jsonb(repeat('0',64))) WHERE env=$1 AND kind='derived'", &[&ENV]).unwrap();
    tx.commit().unwrap();
    assert_eq!(ask(app, None, None).status, 422);
}

#[test]
fn a_blocked_result_read_hits_its_own_deadline_and_releases_its_place() {
    let db = Database::new();
    db.admit(db.inputs.read_at_ms);
    db.work();
    let app = db.app();
    let mut blocker = db.db.connect("postgres");
    let mut tx = blocker.transaction().unwrap();
    tx.batch_execute("LOCK TABLE delphi_result_families IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let start = std::time::Instant::now();
    assert_eq!(ask(app.clone(), None, None).status, 503);
    assert!(start.elapsed() < crate::delphi_topic_report::DEADLINE);
    assert_eq!(
        app.delphi_topic_report.0.places.available_permits(),
        crate::delphi_topic_report::MAX_IN_FLIGHT
    );
    tx.rollback().unwrap();
    let fresh = ask(app.clone(), None, None);
    body(&fresh);
    // The same real stored report survives an optional count failure, while
    // required result reads above still shed. Recovery changes the ETag.
    let mut tx = blocker.transaction().unwrap();
    tx.batch_execute("LOCK TABLE votes IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let attempted_at = crate::clock::now_ms() as u64;
    let unknown = ask(app.clone(), None, map::header(&fresh, "ETag"));
    let value = body(&unknown);
    assert_eq!(value["freshness"]["status"], "unknown");
    assert_eq!(value["freshness"]["reason"], "observation_unavailable");
    assert!(value["freshness"]["checked_at_ms"].as_u64().unwrap() >= attempted_at);
    assert!(value["freshness"].get("new_votes").is_none());
    assert_eq!(value["version"], body(&fresh)["version"]);
    tx.rollback().unwrap();
    let recovered = ask(app, None, map::header(&unknown, "ETag"));
    assert_eq!(body(&recovered)["freshness"]["status"], "fresh");
}

#[test]
fn published_text_is_served_only_with_its_numbers_and_moderation_still_applies() {
    use polis_topic_map::report_text as text;
    struct Fake(String);
    impl text::Provider for Fake {
        fn call(&mut self, _: &str, _: &text::Settings) -> text::client::Call {
            text::client::Call {
                ended:text::client::Ended::Answered(serde_json::to_vec(&json!({"stop_reason":"end_turn","content":[{"type":"text","text":self.0}],"usage":{"input_tokens":100,"output_tokens":100}})).unwrap()),
                sent:text::client::Sent::Once,attempts:1,http_status:Some(200),
            }
        }
    }
    let db = Database::new();
    let (numbers, sha) = db.admit(db.inputs.read_at_ms);
    db.work();
    let settings = text::Settings::load(|k| match k {
        text::SWITCH => Some("1".into()),
        text::KEY => Some("fake-test-key".into()),
        text::CAP => Some("50000000".into()),
        _ => None,
    })
    .unwrap()
    .unwrap();
    let report =
        text::read_numbers(&mut db.db.connect(&db.db.writer), ENV, &numbers, map::ZID).unwrap();
    let topic = report.topics.iter().find(|t| t.chosen.narrative).unwrap();
    let tid = topic.comments[0];
    let task = text::Task::Narrative(topic.id.clone());
    let admitted = text::admit(
        &mut db.db.connect(&db.db.writer),
        &mut db.db.connect(&db.reader),
        &settings,
        ENV,
        &numbers,
        map::ZID,
        &task,
    )
    .unwrap();
    assert_eq!(admitted["outcome"], "enqueued", "{admitted}");
    let sentence =
        json!({"clauses":[{"text":"Participants discuss this proposal.","citations":[tid]}]});
    let mut worker = db.worker();
    worker.text_settings = Some(settings);
    worker.text_visibility = Some(Arc::new(
        text::visibility_connector(&|k| match k {
            "POLIS_TOPIC_REPORT_READ_DATABASE_URL" => Some(db.db.url(&db.reader)),
            "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
            _ => None,
        })
        .unwrap(),
    ));
    worker.text_provider = Box::new(Fake(
        json!({"lead":sentence,"paragraphs":[{"title":"Proposal","sentences":[sentence]}]})
            .to_string(),
    ));
    assert!(matches!(
        worker.pass().unwrap(),
        worker::Pass::Stored { .. }
    ));
    drop(worker);
    let app = db.app();
    let first = body(&ask(app.clone(), None, None));
    let narrative = |v: &Value| {
        v["topics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == topic.id)
            .unwrap()["narrative"]
            .clone()
    };
    assert_eq!(narrative(&first)["made"]["numbers_sha256"], sha);
    let (_, new_sha) = db.admit(db.inputs.read_at_ms + 60_000);
    db.work();
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], new_sha);
    assert!(
        narrative(&latest).is_null(),
        "older text never attaches to newest numbers"
    );
    assert!(!narrative(&body(&ask(app.clone(), Some(&sha), None))).is_null());
    // Hide evidence the prose did not cite: citation-only filtering would
    // keep the generated words, including titles and uncited paraphrases.
    let uncited = report.comments.iter().find(|c| c.id != tid).unwrap();
    for sql in [
        "UPDATE comments SET mod=-1 WHERE zid=$1 AND tid=$2",
        "UPDATE comments SET active=false WHERE zid=$1 AND tid=$2",
        "UPDATE comments SET velocity=0 WHERE zid=$1 AND tid=$2",
        "UPDATE comments SET velocity=-1 WHERE zid=$1 AND tid=$2",
        "DELETE FROM comments WHERE zid=$1 AND tid=$2",
        "WITH changed AS (UPDATE comments SET mod=0 WHERE zid=$1 AND tid=$2) UPDATE conversations SET strict_moderation=true WHERE zid=$1",
    ] {
        let before = ask(app.clone(), Some(&sha), None);
        assert!(!narrative(&body(&before)).is_null());
        let mut admin = db.db.connect("postgres");
        admin.execute(sql, &[&map::ZID, &uncited.id]).unwrap();
        let after = ask(app.clone(), Some(&sha), map::header(&before, "ETag"));
        let value = body(&after);
        assert!(narrative(&value).is_null(), "{sql}");
        assert!(
            !value
                .to_string()
                .contains("Participants discuss this proposal.")
        );
        assert_eq!(value["version"], sha);
        assert_eq!(value["held_back"], 1);
        assert_ne!(map::header(&before, "ETag"), map::header(&after, "ETag"));
        let mut restore = admin.transaction().unwrap();
        restore
            .batch_execute("SET LOCAL session_replication_role=replica")
            .unwrap();
        restore.execute("INSERT INTO comments(zid,tid,uid,pid,txt,mod) VALUES($1,$2,1,0,$3,1) ON CONFLICT (zid,tid) DO UPDATE SET mod=1,active=true,velocity=1", &[&map::ZID, &uncited.id, &uncited.text]).unwrap();
        restore.commit().unwrap();
        admin
            .execute(
                "UPDATE conversations SET strict_moderation=false WHERE zid=$1",
                &[&map::ZID],
            )
            .unwrap();
    }
    db.db
        .connect("postgres")
        .execute(
            "UPDATE comments SET active=false WHERE zid=$1 AND tid=$2",
            &[&map::ZID, &tid],
        )
        .unwrap();
    assert!(narrative(&body(&ask(app, Some(&sha), None))).is_null());
}
