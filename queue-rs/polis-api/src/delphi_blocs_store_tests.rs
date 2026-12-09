//! Real release admission, fenced publication and restricted metadata-only HTTP reads.
use super::*;
use crate::delphi_blocs::{self as blocs, tests::positive};
use crate::delphi_topic_map::tests::{
    self as map, database_tests, migrated_database_tests::Migrated,
};
use polis_queue_adapter::jobs::transport::Connector;
use polis_topic_map::blocs_storage::{
    self as storage,
    capture::{BlocsCapture as Capture, CaptureFreshness, CaptureMath},
};
use serde_json::{Value, json};
use std::sync::Arc;
const ENV: &str = "test";
const REPORT: &str = "r2blocsfixture";
const SOURCE_CREATED_AT: &str = "2026-12-01T10:00:00.000000+00:00";
/// The stored family's forms: with the job's capture row (as published now),
/// without it (as stored before the row existed), with a row that does not
/// agree with its document's read time, and with a row whose comment count
/// does not agree with the document's count of submitted comments.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    WithCapture,
    Older,
    Disagreeing,
    CountDisagreeing,
}
/// A blocs job admitted with its stored input, not yet run.
struct Admitted {
    job: String,
    atom_sha: String,
    inputs: Value,
}
struct Database {
    db: Migrated,
    reader: String,
    source: String,
}
impl Database {
    fn new() -> Self {
        let db = Migrated::new();
        let reader = format!("blocs_reader_{}", std::process::id());
        let mut admin = db.connect("postgres");
        admin
            .batch_execute(&format!(
                "CREATE ROLE {reader} LOGIN IN ROLE polis_blocs_page_reader;
                 INSERT INTO users(uid,hname) VALUES(1,'generated');
                 INSERT INTO conversations(zid,owner,topic) VALUES({zid},1,'generated blocs');
                 INSERT INTO reports(report_id,zid) VALUES('{REPORT}',{zid});
                 INSERT INTO participants(zid,pid,uid) VALUES({zid},0,1);
                 REVOKE EXECUTE ON FUNCTION public.pd_blocs_metadata(text,uuid),
                   public.pd_run_record(text,uuid) FROM polis_blocs_page_reader;",
                zid = map::ZID,
            ))
            .unwrap();
        for i in 0..4 {
            admin
                .execute(
                    "INSERT INTO comments(zid,tid,uid,pid,txt,mod) VALUES($1,$2,1,0,$3,1)",
                    &[&map::ZID, &i, &format!("Generated statement {i}")],
                )
                .unwrap();
        }
        let family =
            database_tests::map_family(map::ZID, &database_tests::stored(map::document(3, "j")));
        let source = db.writer_families(
            "delphi",
            json!({"selection":"participant_visible/1"}),
            &[("Delphi_TopicMapDocument", &family)],
        );
        Self { db, reader, source }
    }
    fn app(&self) -> Arc<crate::route::App> {
        let mut app = map::app();
        app.delphi_blocs_db = Some(crate::db::Pool::new(
            Connector::Plain(Box::new(self.db.config(&self.db.name, &self.reader))),
            blocs::pool_limits(),
        ));
        app.delphi_blocs_env = ENV.into();
        Arc::new(app)
    }
    fn publish(&self, time: u64) -> (String, String) {
        self.publish_as(time, Form::WithCapture, json!({}), positive())
    }
    /// `bulk`'s fields join the captured inputs, beside the four the route
    /// reads; `doc` is the numbers document before its source is bound.
    fn publish_as(&self, time: u64, form: Form, bulk: Value, doc: Value) -> (String, String) {
        let admitted = self.admit(time, bulk);
        self.complete(&[admitted], |_| time, form, doc)
    }
    /// Admits a blocs job whose stored input was read at `time`.
    fn admit(&self, time: u64, bulk: Value) -> Admitted {
        // A synthetic capture and document exercise storage, not numerical discovery.
        let mut inputs = json!({"run":{"job_id":self.source},"read_at_ms":time,"freshness":{"vote_count":0,"comment_count":4},"math":{"tick":7}});
        if let (Some(inputs), Value::Object(bulk)) = (inputs.as_object_mut(), bulk) {
            inputs.extend(bulk);
        }
        let atom = format!("{{\"schema\":\"polis-blocs.inputs/1\",\"inputs\":{inputs}}}");
        let atom_sha = format!("{:x}", Sha256::digest(atom.as_bytes()));
        let spec = json!({"schema":"polis-derived/1","operation":"blocs_numbers","version":1,"env":ENV,"key":atom_sha,"source":{"job_id":self.source,"conversation_id":map::ZID},"atom":{"schema":"polis-blocs.inputs/1","sha256":atom_sha}});
        let mut ex = self.db.connect(&self.db.writer);
        let reply: Value = ex
            .query_one(
                "SELECT pd_blocs_admit($1,$2,$3::text::uuid,$4,$5,$6,$7)",
                &[
                    &ENV,
                    &atom_sha,
                    &self.source,
                    &map::ZID,
                    &spec,
                    &atom,
                    &"d".repeat(64),
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(reply["outcome"], "enqueued", "{reply}");
        Admitted {
            job: reply["job_id"].as_str().unwrap().to_owned(),
            atom_sha,
            inputs,
        }
    }
    /// Claims the next queued job, which must be one of `admitted`, and
    /// publishes its result in `form`, its document captured at `time(job)`.
    fn complete(
        &self,
        admitted: &[Admitted],
        time: impl Fn(&Admitted) -> u64,
        form: Form,
        mut doc: Value,
    ) -> (String, String) {
        let mut ex = self.db.connect(&self.db.writer);
        let (owner, attempt) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let claim: Value = ex
            .query_one(
                "SELECT pq_claim($1,1::smallint,$2,$3,60,'derived')",
                &[&ENV, &owner, &attempt],
            )
            .unwrap()
            .get(0);
        let admitted = admitted
            .iter()
            .find(|a| claim["job_id"] == a.job)
            .unwrap_or_else(|| panic!("claimed a job not admitted here: {claim}"));
        let (job, atom_sha, inputs) = (&admitted.job, &admitted.atom_sha, &admitted.inputs);
        let time = time(admitted);
        doc["source"]["run"] = json!(self.source);
        doc["source"]["capture_ms"] = json!(time);
        doc["source"]["input_sha256"] = json!(atom_sha);
        doc["sets"][0]["selector"]["source_run"] = json!(self.source);
        let raw = serde_json::to_vec(&doc).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let counts = &inputs["freshness"];
        let facts = Capture::new(
            atom_sha,
            if form == Form::Disagreeing {
                time + 1
            } else {
                time
            },
            Some(CaptureFreshness {
                vote_count: counts["vote_count"].as_u64().unwrap(),
                comment_count: counts["comment_count"].as_u64().unwrap()
                    + u64::from(form == Form::CountDisagreeing),
            }),
            CaptureMath {
                env: inputs["math"]["env"].as_str().unwrap_or("generated").into(),
                tick: 7,
            },
            &self.source,
            Some(SOURCE_CREATED_AT),
        )
        .unwrap();
        let wire = match form {
            Form::Older => storage::encode_document(&doc, map::ZID, job),
            _ => storage::encode_result(&doc, &facts, map::ZID, job),
        }
        .unwrap();
        let epoch = claim["lease_epoch"]
            .as_i64()
            .unwrap_or_else(|| claim["lease_epoch"].as_str().unwrap().parse().unwrap());
        let job_id = uuid::Uuid::parse_str(job).unwrap();
        ex.query_one(
            "SELECT pd_result_put_family($1,$2,$3,$4,$5,$6,$7)",
            &[&ENV, &job_id, &owner, &attempt, &epoch, &FAMILY, &wire],
        )
        .unwrap();
        let seal: Value = ex
            .query_one(
                "SELECT pd_result_seal($1,$2,$3,$4,$5)",
                &[&ENV, &job_id, &owner, &attempt, &epoch],
            )
            .unwrap()
            .get(0);
        ex.query_one(
            "SELECT pq_end_attempt($1,$2,$3,$4,$5,'confirm_exit',NULL::text,true)",
            &[&ENV, &job_id, &owner, &attempt, &epoch],
        )
        .unwrap();
        let manifest=json!({"schema":"polis-jobs.output-manifest/2","job_id":job,"attempt_id":attempt.to_string(),"stage":"delphi_derived","phase":"run","outcome":"succeeded","inputs":{},"outputs":[],"models":{},"cost":{},"results":seal}).to_string();
        self.db.connect("postgres").execute("INSERT INTO polis_queue_logs(env,attempt_id,seq,stream,line) VALUES($1,$2,0,'manifest',$3)",&[&ENV,&attempt,&manifest]).unwrap();
        let done: Value = ex
            .query_one(
                "SELECT pq_finalize($1,$2,$3,$4,$5,'file:///generated/manifest.json',$6)",
                &[
                    &ENV,
                    &job_id,
                    &owner,
                    &attempt,
                    &epoch,
                    &format!("{:x}", Sha256::digest(manifest.as_bytes())),
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(done["outcome"], "succeeded", "{done}");
        (job.clone(), sha)
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        self.db
            .connect("postgres")
            .batch_execute(&format!(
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
    let mut path = format!("/api/v3/delphi/blocs?report_id={REPORT}");
    if let Some(v) = version {
        path.push_str(&format!("&version={v}"));
    }
    let mut request = map::get(&path);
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
fn published_captures_versions_moderation_and_optional_count_timeout() {
    let db = Database::new();
    let app = db.app();
    assert_eq!(body(&ask(app.clone(), None, None))["reason"], "not_stored");
    let (_, first) = db.publish(1000);
    let initial = ask(app.clone(), None, None);
    let value = body(&initial);
    assert_eq!(value["version"], first);
    assert_eq!(value["sets"].as_array().unwrap().len(), 1);
    assert_eq!(value["freshness"]["status"], "fresh");
    assert_eq!(value["source_created_at"], SOURCE_CREATED_AT);
    let tag = map::header(&initial, "etag");
    let conditional = ask(app.clone(), None, tag);
    assert!([200, 304].contains(&conditional.status));
    let mut reader = db.db.connect(&db.reader);
    assert!(
        reader
            .query("SELECT body FROM math_job_inputs", &[])
            .is_err()
    );
    assert!(
        reader
            .query(
                "SELECT pd_blocs_atom($1,$2::text::uuid)",
                &[&ENV, &db.source]
            )
            .is_err()
    );
    let mut newest = String::new();
    for i in [2, 3, 4, 5, 1] {
        let (_, sha) = db.publish(1000 + i * 1000);
        if i == 5 {
            newest = sha;
        }
    }
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], newest);
    assert_eq!(latest["versions"].as_array().unwrap().len(), 4);
    assert_eq!(
        body(&ask(app.clone(), Some(&first), None))["source"]["capture_ms"],
        1000
    );
    assert_eq!(ask(app.clone(), Some(&"f".repeat(64)), None).status, 404);
    let mut admin = db.db.connect("postgres");
    admin
        .execute(
            "UPDATE comments SET mod=-1 WHERE zid=$1 AND tid=1",
            &[&map::ZID],
        )
        .unwrap();
    let moderated = ask(app.clone(), Some(&first), tag);
    let value = body(&moderated);
    assert_eq!(value["withheld_sets"], 1);
    assert_eq!(value["sets"], json!([]));
    assert_ne!(map::header(&moderated, "etag"), tag);
    assert!(
        value["drawing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["classes"] == json!([]))
    );
    admin
        .batch_execute("BEGIN; LOCK votes IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let unknown = body(&ask(app.clone(), None, None));
    assert_eq!(unknown["freshness"]["status"], "unknown");
    assert!(unknown["freshness"].get("new_votes").is_none());
    admin.batch_execute("ROLLBACK").unwrap();
    assert_eq!(
        body(&ask(app.clone(), None, None))["freshness"]["status"],
        "fresh"
    );
    let vote = i16::try_from(
        crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Agree),
    )
    .unwrap();
    for _ in 0..2 {
        admin
            .execute(
                "INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,0,0,$2,1000)",
                &[&map::ZID, &vote],
            )
            .unwrap();
    }
    let stale = body(&ask(app.clone(), None, None));
    assert_eq!(stale["freshness"]["new_votes"], 2);
    admin
        .batch_execute("BEGIN; LOCK delphi_result_families IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    assert_eq!(ask(app.clone(), None, None).status, 503);
    admin.batch_execute("ROLLBACK").unwrap();
    drop(app);
}

#[test]
fn corrupt_digest_producer_binding_and_oversize_are_distinct() {
    let db = Database::new();
    let (job, _) = db.publish(1000);
    let app = db.app();
    let mut admin = db.db.connect("postgres");
    let original:String=admin.query_one("SELECT codec_wire FROM delphi_result_families f JOIN delphi_result_batches b USING(env,batch_id) WHERE b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY]).unwrap().get(0);
    let corrupt = |c: &mut postgres::Client, wire: &str| {
        let mut tx = c.transaction().unwrap();
        tx.batch_execute("SET LOCAL session_replication_role=replica")
            .unwrap();
        tx.execute("UPDATE delphi_result_families f SET codec_wire=$3,content_sha=encode(sha256(convert_to($3,'UTF8')),'hex') FROM delphi_result_batches b WHERE b.env=f.env AND b.batch_id=f.batch_id AND b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY,&wire]).unwrap();
        tx.commit().unwrap();
    };
    corrupt(&mut admin, &original.replace("More shade", "Less shade"));
    assert_eq!(ask(app.clone(), None, None).status, 500);
    corrupt(
        &mut admin,
        &original.replace(&job, "00000000-0000-4000-8000-000000000099"),
    );
    assert_eq!(ask(app.clone(), None, None).status, 500);
    // A second capture row: the family is not the job's one result.
    let capture_line = original.lines().last().unwrap();
    assert!(capture_line.contains(r#""part":{"S":"capture"}"#));
    corrupt(
        &mut admin,
        &format!("{}\n{capture_line}\n", original.trim_end()),
    );
    assert_eq!(ask(app.clone(), None, None).status, 500);
    corrupt(&mut admin, &"x".repeat(2 * 1024 * 1024 + 1));
    assert_eq!(ask(app.clone(), None, None).status, 422);
    corrupt(&mut admin, &original);
    assert_eq!(ask(app.clone(), None, None).status, 200);
    drop(app);
}

/// Every math environment `math_main.math_env` (`VARCHAR(999)`) can hold is
/// written, published and read back: 999 characters of four bytes each, and
/// 999 that JSON escapes as six bytes each, the largest capture row there is.
#[test]
fn an_environment_of_any_length_the_column_holds_is_published_and_read_back() {
    let db = Database::new();
    let app = db.app();
    let mut published = Vec::new();
    for (i, env) in [
        "\u{1D11E}".repeat(storage::capture::MAX_ENV_CHARS),
        "\u{1}".repeat(storage::capture::MAX_ENV_CHARS),
    ]
    .into_iter()
    .enumerate()
    {
        let time = 1000 * (i as u64 + 1);
        let bulk = json!({"math": {"tick": 7, "env": env}});
        let (_, sha) = db.publish_as(time, Form::WithCapture, bulk, positive());
        published.push((sha, time));
    }
    for (sha, time) in &published {
        let value = body(&ask(app.clone(), Some(sha), None));
        assert_eq!(&value["version"], sha);
        assert_eq!(value["source"]["capture_ms"], *time);
        assert_eq!(value["freshness"]["status"], "fresh", "{value}");
        assert_eq!(value["source_created_at"], SOURCE_CREATED_AT);
    }
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], published[1].0);
    assert_eq!(latest["versions"].as_array().unwrap().len(), 2);
    drop(app);
}

/// The statement's capture-row limit is the contract's.
#[test]
fn the_statement_limits_the_capture_row_as_the_contract_does() {
    let max = storage::capture::MAX_BYTES;
    for limit in ["x.cap)<=", "l.cap)>", "l.cap)<="] {
        let at = format!("octet_length({limit}{max}");
        assert_eq!(SELECT.matches(&at).count(), 1, "{at}");
    }
    assert_eq!(SELECT.matches("octet_length(x.cap)").count(), 1);
    assert_eq!(SELECT.matches("octet_length(l.cap)").count(), 2);
}

/// A capture row that does not agree with its document (here its read time)
/// is not served as that document's facts: the answer is unreadable.
#[test]
fn a_capture_row_that_disagrees_with_its_document_is_unreadable() {
    let db = Database::new();
    db.publish_as(1000, Form::Disagreeing, json!({}), positive());
    assert_eq!(ask(db.app(), None, None).status, 500);
}

/// A result stored before the job wrote its capture row is still served: its
/// numbers, listed among the versions by the document's own capture time,
/// with freshness unknown because the capture boundary is not stored, and no
/// source creation time. Nothing is guessed and nothing is counted for it.
#[test]
fn a_result_stored_without_its_capture_row_is_served_with_freshness_unknown() {
    let db = Database::new();
    let app = db.app();
    let (_, older) = db.publish_as(1000, Form::Older, json!({}), positive());
    let alone = body(&ask(app.clone(), None, None));
    assert_eq!(alone["version"], older);
    assert_eq!(alone["source"]["capture_ms"], 1000);
    assert_eq!(alone["freshness"]["status"], "unknown");
    assert_eq!(
        alone["freshness"]["reason"], "capture_boundary_unavailable",
        "{alone}"
    );
    assert!(alone["freshness"].get("new_votes").is_none());
    assert!(alone.get("source_created_at").is_none());

    let (_, newer) = db.publish(2000);
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], newer);
    assert_eq!(latest["freshness"]["status"], "fresh");
    assert_eq!(latest["source_created_at"], SOURCE_CREATED_AT);
    let versions: Vec<_> = latest["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| (v["numbers_sha256"].clone(), v["read_at_ms"].clone()))
        .collect();
    assert_eq!(
        versions,
        vec![(json!(newer), json!(2000)), (json!(older), json!(1000))]
    );
    let asked = body(&ask(app.clone(), Some(&older), None));
    assert_eq!(asked["version"], older);
    assert_eq!(asked["freshness"]["reason"], "capture_boundary_unavailable");
    assert!(asked.get("source_created_at").is_none());
    drop(app);
}

/// The choice reads each family's digest and capture rows alone: a document
/// that is not served is never parsed. Here the oldest of five captures has a
/// document row that is not JSON. The four newest are served as before; the
/// broken one, asked for by its digest, is parsed and is unreadable.
#[test]
fn only_the_documents_served_are_parsed() {
    let db = Database::new();
    let app = db.app();
    let (job, oldest) = db.publish(1000);
    let mut newest = String::new();
    for time in [2000, 3000, 4000, 5000] {
        newest = db.publish(time).1;
    }
    let mut admin = db.db.connect("postgres");
    let original: String = admin.query_one("SELECT codec_wire FROM delphi_result_families f JOIN delphi_result_batches b USING(env,batch_id) WHERE b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY]).unwrap().get(0);
    let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
    assert!(
        lines[1].ends_with(r#","part":{"S":"document"}}"#),
        "{}",
        &lines[1][..80]
    );
    lines[1].insert(1, 'x');
    let broken = format!("{}\n", lines.join("\n"));
    let mut tx = admin.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role=replica")
        .unwrap();
    tx.execute("UPDATE delphi_result_families f SET codec_wire=$3,content_sha=encode(sha256(convert_to($3,'UTF8')),'hex') FROM delphi_result_batches b WHERE b.env=f.env AND b.batch_id=f.batch_id AND b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY,&broken]).unwrap();
    tx.commit().unwrap();

    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], newest);
    let listed: Vec<_> = latest["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["read_at_ms"].clone())
        .collect();
    assert_eq!(
        listed,
        vec![json!(5000), json!(4000), json!(3000), json!(2000)]
    );
    assert_eq!(ask(app.clone(), Some(&oldest), None).status, 500);
    drop(app);
}

/// The family text one job published, and a way to replace it in place, as
/// a damaged or hand-written result would be stored.
fn family_of(c: &mut postgres::Client, job: &str) -> String {
    c.query_one("SELECT codec_wire FROM delphi_result_families f JOIN delphi_result_batches b USING(env,batch_id) WHERE b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY]).unwrap().get(0)
}
fn set_family(c: &mut postgres::Client, job: &str, wire: &str) {
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL session_replication_role=replica")
        .unwrap();
    tx.execute("UPDATE delphi_result_families f SET codec_wire=$3,content_sha=encode(sha256(convert_to($3,'UTF8')),'hex') FROM delphi_result_batches b WHERE b.env=f.env AND b.batch_id=f.batch_id AND b.job_id=$1::text::uuid AND f.family=$2",&[&job,&FAMILY,&wire]).unwrap();
    tx.commit().unwrap();
}
fn listed(value: &Value) -> Vec<Value> {
    value["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["read_at_ms"].clone())
        .collect()
}

/// A capture row that is there must be readable. A row keyed as the job's
/// `capture` part whose body has no string is an error for its result, not a
/// result stored without the row.
#[test]
fn a_capture_row_without_a_readable_body_is_unreadable() {
    let db = Database::new();
    let (job, _) = db.publish(1000);
    let app = db.app();
    let mut admin = db.db.connect("postgres");
    let original = family_of(&mut admin, &job);
    for body in [json!({}), json!({"S": null})] {
        let wire: Vec<String> = original
            .lines()
            .enumerate()
            .map(|(n, line)| match serde_json::from_str::<Value>(line) {
                Ok(mut row) if n > 0 && row["part"]["S"] == "capture" => {
                    row["body"] = body.clone();
                    row.to_string()
                }
                _ => line.to_owned(),
            })
            .collect();
        assert_ne!(wire.join("\n"), original.trim_end());
        set_family(&mut admin, &job, &format!("{}\n", wire.join("\n")));
        assert_eq!(ask(app.clone(), None, None).status, 500, "{body}");
    }
    set_family(&mut admin, &job, &original);
    assert_eq!(ask(app.clone(), None, None).status, 200);
    drop(app);
}

/// The capture row's comment count is the document's count of submitted
/// comments (the job writes both from one count). A row that says otherwise
/// is refused as the other disagreements are.
#[test]
fn a_capture_row_whose_comment_count_disagrees_with_its_document_is_unreadable() {
    let db = Database::new();
    let (_, sha) = db.publish_as(1000, Form::CountDisagreeing, json!({}), positive());
    let app = db.app();
    assert_eq!(ask(app.clone(), None, None).status, 500);
    assert_eq!(ask(app.clone(), Some(&sha), None).status, 500);
    drop(app);
}

/// One order across both forms. Four results with the capture row, captured
/// at times 1 to 4, and an older two-row result captured at time 5: the older
/// one is the newest, so it is served by default and listed first.
#[test]
fn an_older_result_captured_last_is_served_before_four_with_the_row() {
    let db = Database::new();
    let app = db.app();
    for time in [1000, 2000, 3000, 4000] {
        db.publish(time);
    }
    let (_, older) = db.publish_as(5000, Form::Older, json!({}), positive());
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], older);
    assert_eq!(
        latest["freshness"]["reason"],
        "capture_boundary_unavailable"
    );
    assert_eq!(
        listed(&latest),
        vec![json!(5000), json!(4000), json!(3000), json!(2000)]
    );
    drop(app);
}

/// Five older two-row results are ranked by their documents' capture times,
/// not by job id. The job with the greatest id is given the newest time, so a
/// choice of four by job id would leave it out.
#[test]
fn five_older_results_are_chosen_by_capture_time_not_job_id() {
    let db = Database::new();
    let app = db.app();
    let admitted: Vec<Admitted> = (0..5).map(|i| db.admit(100 + i, json!({}))).collect();
    let mut ids: Vec<&str> = admitted.iter().map(|a| a.job.as_str()).collect();
    ids.sort_unstable();
    let time = |a: &Admitted| 1000 * (1 + ids.iter().position(|id| *id == a.job).unwrap() as u64);
    let mut by_time = std::collections::BTreeMap::new();
    for _ in 0..admitted.len() {
        let (job, sha) = db.complete(&admitted, time, Form::Older, positive());
        let a = admitted.iter().find(|a| a.job == job).unwrap();
        by_time.insert(time(a), sha);
    }
    let latest = body(&ask(app.clone(), None, None));
    assert_eq!(latest["version"], by_time[&5000]);
    assert_eq!(
        listed(&latest),
        vec![json!(5000), json!(4000), json!(3000), json!(2000)]
    );
    let oldest = body(&ask(app.clone(), Some(&by_time[&1000]), None));
    assert_eq!(oldest["source"]["capture_ms"], 1000);
    drop(app);
}

/// A result without the capture row has no source creation time, even when
/// its stored document carries one of its own: the time is only ever the
/// capture row's.
#[test]
fn an_older_result_cannot_supply_its_own_source_creation_time() {
    let db = Database::new();
    let mut doc = positive();
    doc["source_created_at"] = json!("1999-01-01T00:00:00.000000+00:00");
    let (_, older) = db.publish_as(1000, Form::Older, json!({}), doc);
    let app = db.app();
    let value = body(&ask(app.clone(), None, None));
    assert_eq!(value["version"], older);
    assert!(value.get("source_created_at").is_none(), "{value}");
    drop(app);
}

/// `original`, a stored family, with its document row's line replaced by
/// `line(stored line)` and, when `digest` is given, its digest row's body by
/// that digest: a damaged result, written in place.
fn with_document(original: &str, line: impl Fn(&str) -> String, digest: Option<&str>) -> String {
    let rows: Vec<String> = original
        .lines()
        .enumerate()
        .map(|(n, l)| match serde_json::from_str::<Value>(l) {
            Ok(row) if n > 0 && row["part"]["S"] == "document" => line(l),
            Ok(mut row) if n > 0 && row["part"]["S"] == "sha256" && digest.is_some() => {
                row["body"]["S"] = json!(digest);
                row.to_string()
            }
            _ => l.to_owned(),
        })
        .collect();
    format!("{}\n", rows.join("\n"))
}

/// An older two-row result whose document is not JSON (its stored line, or
/// the document text in it) does not fail the answer for the readable
/// results beside it: it is left out of the default choice and of the list
/// of versions, and a readable result asked for by its digest is served.
/// Asked for by its own digest it is unreadable (500), as before.
#[test]
fn an_older_result_whose_document_is_not_json_is_left_out_beside_readable_ones() {
    let db = Database::new();
    let app = db.app();
    let (_, first) = db.publish(1000);
    let (_, second) = db.publish(2000);
    let (job, broken) = db.publish_as(3000, Form::Older, json!({}), positive());
    let mut admin = db.db.connect("postgres");
    let original = family_of(&mut admin, &job);
    let line_not_json = with_document(
        &original,
        |l| {
            let mut l = l.to_owned();
            l.insert(1, 'x');
            l
        },
        None,
    );
    let text_not_json = with_document(
        &original,
        |l| {
            let mut row: Value = serde_json::from_str(l).unwrap();
            row["body"]["S"] = json!("{\"source\":");
            row.to_string()
        },
        None,
    );
    for wire in [line_not_json, text_not_json] {
        set_family(&mut admin, &job, &wire);
        let latest = body(&ask(app.clone(), None, None));
        assert_eq!(latest["version"], second);
        assert_eq!(listed(&latest), vec![json!(2000), json!(1000)]);
        let asked = body(&ask(app.clone(), Some(&first), None));
        assert_eq!(asked["version"], first);
        assert_eq!(listed(&asked), vec![json!(2000), json!(1000)]);
        assert_eq!(ask(app.clone(), Some(&broken), None).status, 500);
    }
    set_family(&mut admin, &job, &original);
    assert_eq!(body(&ask(app.clone(), None, None))["version"], broken);
    drop(app);
}

/// An older two-row result whose document's capture time is not a number
/// (a word, or digits written as a string) does not fail the answer for the
/// readable results beside it, and asked for by its own digest is
/// unreadable (500), as before. Its digest row is the changed document's,
/// so the time is the only damage.
#[test]
fn an_older_result_whose_capture_time_is_not_a_number_is_left_out_beside_readable_ones() {
    let db = Database::new();
    let app = db.app();
    let (_, first) = db.publish(1000);
    let (_, second) = db.publish(2000);
    let (job, _) = db.publish_as(3000, Form::Older, json!({}), positive());
    let mut admin = db.db.connect("postgres");
    let original = family_of(&mut admin, &job);
    let stored = original
        .lines()
        .skip(1)
        .find(|l| l.ends_with(r#","part":{"S":"document"}}"#))
        .unwrap();
    for time in [json!("soon"), json!("3000")] {
        let mut row: Value = serde_json::from_str(stored).unwrap();
        let mut doc: Value = serde_json::from_str(row["body"]["S"].as_str().unwrap()).unwrap();
        doc["source"]["capture_ms"] = time.clone();
        let text = serde_json::to_string(&doc).unwrap();
        let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
        row["body"]["S"] = json!(text);
        set_family(
            &mut admin,
            &job,
            &with_document(&original, |_| row.to_string(), Some(&digest)),
        );
        let latest = body(&ask(app.clone(), None, None));
        assert_eq!(latest["version"], second, "{time}");
        assert_eq!(listed(&latest), vec![json!(2000), json!(1000)]);
        assert_eq!(
            body(&ask(app.clone(), Some(&first), None))["version"],
            first
        );
        assert_eq!(ask(app.clone(), Some(&digest), None).status, 500, "{time}");
    }
    drop(app);
}

/// The ways a stored result can be damaged that the rule names: what the
/// choice reads of it is not well formed.
#[derive(Clone, Copy, Debug)]
enum Damage {
    /// A capture row whose `read_at_ms` is the string "5000".
    CaptureTimeString,
    /// A capture row with no readable body.
    CaptureBodyUnreadable,
    /// A capture row longer than the contract's 8192 bytes.
    CaptureTooLarge,
    /// An older result whose document line is not JSON.
    DocumentNotJson,
    /// An older result whose `source.capture_ms` is the string "5000".
    DocumentTimeString,
    /// An older result whose `source.capture_ms` is 2^64, one past `u64`.
    DocumentTimePastU64,
    /// A result whose digest row is not JSON.
    DigestNotJson,
}
impl Damage {
    const ALL: [Self; 7] = [
        Self::CaptureTimeString,
        Self::CaptureBodyUnreadable,
        Self::CaptureTooLarge,
        Self::DocumentNotJson,
        Self::DocumentTimeString,
        Self::DocumentTimePastU64,
        Self::DigestNotJson,
    ];
    fn form(self) -> Form {
        match self {
            Self::CaptureTimeString
            | Self::CaptureBodyUnreadable
            | Self::CaptureTooLarge
            | Self::DigestNotJson => Form::WithCapture,
            _ => Form::Older,
        }
    }
    /// What asking for the damaged result by its digest answers: 500 when
    /// its digest row can be read, 404 when no readable result has it.
    fn asked(self) -> u16 {
        match self {
            Self::DigestNotJson => 404,
            _ => 500,
        }
    }
    /// `original`, the stored family, with this damage, and the digest to
    /// ask for it by: its digest row's (the changed document's, so the time
    /// is the only damage), or `digest` when that row cannot be read.
    fn apply(self, original: &str, digest: &str) -> (String, String) {
        let row_of = |part: &str, f: &dyn Fn(Value) -> String| -> String {
            let rows: Vec<String> = original
                .lines()
                .enumerate()
                .map(|(n, l)| match serde_json::from_str::<Value>(l) {
                    Ok(row) if n > 0 && row["part"]["S"] == part => f(row),
                    _ => l.to_owned(),
                })
                .collect();
            let wire = format!("{}\n", rows.join("\n"));
            assert_ne!(wire, original, "{self:?}");
            wire
        };
        let with_time = |time: &dyn Fn(&str) -> String| {
            let stored = original
                .lines()
                .skip(1)
                .find(|l| l.ends_with(r#","part":{"S":"document"}}"#))
                .unwrap();
            let mut row: Value = serde_json::from_str(stored).unwrap();
            let text = time(row["body"]["S"].as_str().unwrap());
            let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
            row["body"]["S"] = json!(text);
            (
                with_document(original, |_| row.to_string(), Some(&digest)),
                digest,
            )
        };
        match self {
            Self::CaptureTimeString => (
                row_of("capture", &|mut row| {
                    let mut cap: Value =
                        serde_json::from_str(row["body"]["S"].as_str().unwrap()).unwrap();
                    cap["read_at_ms"] = json!(cap["read_at_ms"].to_string());
                    row["body"]["S"] = json!(cap.to_string());
                    row.to_string()
                }),
                digest.to_owned(),
            ),
            Self::CaptureBodyUnreadable => (
                row_of("capture", &|mut row| {
                    row["body"] = json!({});
                    row.to_string()
                }),
                digest.to_owned(),
            ),
            Self::CaptureTooLarge => (
                row_of("capture", &|mut row| {
                    let text = row["body"]["S"].as_str().unwrap().to_owned();
                    let padded = format!("{text}{}", " ".repeat(storage::capture::MAX_BYTES));
                    row["body"]["S"] = json!(padded);
                    row.to_string()
                }),
                digest.to_owned(),
            ),
            Self::DocumentNotJson => (
                with_document(
                    original,
                    |l| {
                        let mut l = l.to_owned();
                        l.insert(1, 'x');
                        l
                    },
                    None,
                ),
                digest.to_owned(),
            ),
            Self::DocumentTimeString => with_time(&|text| {
                let mut doc: Value = serde_json::from_str(text).unwrap();
                doc["source"]["capture_ms"] = json!(doc["source"]["capture_ms"].to_string());
                serde_json::to_string(&doc).unwrap()
            }),
            Self::DocumentTimePastU64 => with_time(&|text| {
                let from = r#""capture_ms":5000"#;
                assert_eq!(text.matches(from).count(), 1);
                text.replace(from, r#""capture_ms":18446744073709551616"#)
            }),
            Self::DigestNotJson => (
                row_of("sha256", &|row| {
                    let mut l = row.to_string();
                    l.insert(1, 'x');
                    l
                }),
                digest.to_owned(),
            ),
        }
    }
}

/// Four healthy results captured at times 1 to 4 and a fifth at 5, damaged
/// in each way the rule names. The damaged one is left out: the default
/// serves the four healthy ones, a healthy one asked for by its digest is
/// served beside them, and the damaged one asked for by its digest answers
/// 500 (its digest row reads) or 404 (it does not). Undamaged, the fifth is
/// served by default, so the damage is what leaves it out.
#[test]
fn a_damaged_fifth_result_never_fails_the_answer_for_four_healthy_ones() {
    for damage in Damage::ALL {
        let db = Database::new();
        let app = db.app();
        let healthy: Vec<String> = [1000, 2000, 3000, 4000]
            .into_iter()
            .map(|time| db.publish(time).1)
            .collect();
        let (job, fifth) = db.publish_as(5000, damage.form(), json!({}), positive());
        assert_eq!(body(&ask(app.clone(), None, None))["version"], fifth);
        let mut admin = db.db.connect("postgres");
        let (wire, asked) = damage.apply(&family_of(&mut admin, &job), &fifth);
        set_family(&mut admin, &job, &wire);
        let four = vec![json!(4000), json!(3000), json!(2000), json!(1000)];
        let latest = body(&ask(app.clone(), None, None));
        assert_eq!(latest["version"], healthy[3], "{damage:?}");
        assert_eq!(listed(&latest), four, "{damage:?}");
        let second = body(&ask(app.clone(), Some(&healthy[1]), None));
        assert_eq!(second["version"], healthy[1], "{damage:?}");
        assert_eq!(listed(&second), four, "{damage:?}");
        let out = ask(app.clone(), Some(&asked), None);
        assert_eq!(out.status, damage.asked(), "{damage:?} {}", map::text(&out));
        drop(app);
    }
}

/// A conversation whose one stored result is damaged has a result stored
/// and none usable: the default answers 500, not "no blocs yet", and the
/// result asked for by its digest answers as beside healthy ones.
#[test]
fn one_damaged_result_alone_is_unreadable_never_nothing_stored() {
    for damage in Damage::ALL {
        let db = Database::new();
        let app = db.app();
        let (job, sha) = db.publish_as(5000, damage.form(), json!({}), positive());
        assert_eq!(body(&ask(app.clone(), None, None))["version"], sha);
        let mut admin = db.db.connect("postgres");
        let (wire, asked) = damage.apply(&family_of(&mut admin, &job), &sha);
        set_family(&mut admin, &job, &wire);
        let out = ask(app.clone(), None, None);
        assert_eq!(out.status, 500, "{damage:?} {}", map::text(&out));
        let out = ask(app.clone(), Some(&asked), None);
        assert_eq!(out.status, damage.asked(), "{damage:?} {}", map::text(&out));
        drop(app);
    }
}

/// The statement's capture rule is the contract's decoder: every capture
/// text it gives a time for, the contract reads with that time, and every
/// text the contract refuses, it gives none for. (It is stricter in a few
/// places the job never writes: a struct written as an array, a NUL escape
/// that `jsonb` refuses.)
#[test]
fn the_capture_rule_is_the_contracts() {
    let db = Database::new();
    let mut c = db.db.connect("postgres");
    let base = Capture::new(
        &"0123456789abcdef".repeat(4),
        5000,
        Some(CaptureFreshness {
            vote_count: 3,
            comment_count: 4,
        }),
        CaptureMath {
            env: "prod".into(),
            tick: 7,
        },
        "00000000-0000-4000-8000-000000000001",
        Some(SOURCE_CREATED_AT),
    )
    .unwrap()
    .encode()
    .unwrap();
    let swap = |from: &str, to: &str| {
        assert_eq!(base.matches(from).count(), 1, "{from}");
        base.replace(from, to)
    };
    let env = |n: usize| swap(r#""env":"prod""#, &format!(r#""env":"{}""#, "e".repeat(n)));
    let cases: Vec<(String, bool)> = vec![
        (base.clone(), true),
        (
            swap(r#""read_at_ms":5000"#, r#""read_at_ms":"5000""#),
            false,
        ),
        (swap(r#""read_at_ms":5000"#, r#""read_at_ms":5e3"#), false),
        (
            swap(r#""read_at_ms":5000"#, r#""read_at_ms":5000.0"#),
            false,
        ),
        (swap(r#""read_at_ms":5000"#, r#""read_at_ms":-5000"#), false),
        (
            swap(
                r#""read_at_ms":5000"#,
                r#""read_at_ms":18446744073709551615"#,
            ),
            true,
        ),
        (
            swap(
                r#""read_at_ms":5000"#,
                r#""read_at_ms":18446744073709551616"#,
            ),
            false,
        ),
        (
            swap(
                r#""read_at_ms":5000"#,
                r#""read_at_ms":5000,"read_at_ms":5000"#,
            ),
            false,
        ),
        (
            swap(r#""read_at_ms":5000"#, r#""read_at_ms":5000,"extra":1"#),
            false,
        ),
        (swap(r#""read_at_ms":5000,"#, ""), false),
        (
            swap("polis-blocs.metadata/1", "polis-blocs.metadata/2"),
            false,
        ),
        (swap(r#""sha256":"0"#, r#""sha256":"A"#), false),
        (env(0), false),
        (env(storage::capture::MAX_ENV_CHARS), true),
        (env(storage::capture::MAX_ENV_CHARS + 1), false),
        (swap(r#""tick":7"#, r#""tick":"7""#), false),
        (swap(r#""tick":7"#, r#""tick":7,"tick":7"#), false),
        (swap(r#""tick":7"#, r#""tick":7,"more":1"#), false),
        (
            swap(r#""math":{"env":"prod","tick":7}"#, r#""math":null"#),
            false,
        ),
        (swap(r#"{"vote_count":3,"comment_count":4}"#, "null"), true),
        (
            swap(r#""freshness":{"vote_count":3,"comment_count":4},"#, ""),
            true,
        ),
        (swap(r#""vote_count":3"#, r#""vote_count":"3""#), false),
        (
            swap(r#""vote_count":3"#, r#""vote_count":3,"vote_count":3"#),
            false,
        ),
        (
            swap(r#""comment_count":4"#, r#""comment_count":4,"more":1"#),
            false,
        ),
        (
            swap(r#"{"vote_count":3,"comment_count":4}"#, "[3,4]"),
            false,
        ),
        (
            swap(r#""00000000-0000-4000-8000-000000000001""#, r#""""#),
            false,
        ),
        (
            swap(
                r#""00000000-0000-4000-8000-000000000001""#,
                &format!(r#""{}""#, "j".repeat(65)),
            ),
            false,
        ),
        (swap(&format!(r#""{SOURCE_CREATED_AT}""#), "null"), true),
        (
            swap(
                &format!(r#","source_created_at":"{SOURCE_CREATED_AT}""#),
                "",
            ),
            true,
        ),
        (
            swap(
                &format!(r#""{SOURCE_CREATED_AT}""#),
                &format!(r#""{}""#, "t".repeat(49)),
            ),
            false,
        ),
        (swap(&format!(r#""{SOURCE_CREATED_AT}""#), "5"), false),
        (format!("[{base}]"), false),
        ("5000".to_owned(), false),
        (base[..base.len() - 1].to_owned(), false),
    ];
    // The text goes through a subquery so that the planner cannot fold the
    // parameter into the casts the rule reaches only after its checks (a
    // column is never folded).
    let query = concat!(
        "SELECT (",
        capture_time_sql!(),
        ")::text FROM (SELECT $1::text AS t OFFSET 0) i
         CROSS JOIN LATERAL (SELECT CASE WHEN pg_input_is_valid(i.t,'jsonb') THEN i.t::jsonb END AS j,
                CASE WHEN pg_input_is_valid(i.t,'jsonb') THEN i.t::json END AS w) v"
    );
    // The one place the statement is stricter here: serde also reads a
    // struct written as an array, which the job never writes.
    let array_form = swap(r#"{"vote_count":3,"comment_count":4}"#, "[3,4]");
    for (text, usable) in cases {
        let time: Option<String> = c.query_one(query, &[&text]).unwrap().get(0);
        let decoded = Capture::decode(&text);
        assert_eq!(time.is_some(), usable, "{text}");
        assert_eq!(decoded.is_ok(), usable || text == array_form, "{text}");
        if let (Some(time), Ok(decoded)) = (time, decoded) {
            assert_eq!(time, decoded.read_at_ms.to_string(), "{text}");
        }
    }
}

/// Generated fields in the shape of a stored blocs input, at the size of a
/// real conversation of 569 comments and 438 people: one 384-number f32
/// embedding per comment, 25,000 sparse votes and the people list. About 6 MB.
/// Vote choices are words, as the input stores them; no stored value is written.
fn conversation_sized(seed: u64) -> Value {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    let embeddings: Vec<Value> = (0..SIZED_COMMENTS)
        .map(|id| {
            let vector: Vec<f32> = (0..384)
                .map(|_| ((next() >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.2)
                .collect();
            json!({"id": id, "text_sha256": format!("{:064x}", next()), "vector": vector})
        })
        .collect();
    let votes: Vec<Value> = (0..25_000usize)
        .map(|v| {
            let choice = ["agree", "disagree", "pass"][v % 3];
            json!({"person": v % 438, "statement": (v * 7) % SIZED_COMMENTS as usize, "choice": choice})
        })
        .collect();
    json!({
        "embeddings": embeddings,
        "votes": votes,
        "people": (0..438).collect::<Vec<i32>>(),
        "freshness": {"vote_count": 0, "comment_count": SIZED_COMMENTS},
    })
}
const SIZED_COMMENTS: i32 = 569;
/// The largest numbers document the job can store, to within five drawing
/// columns: its row in the family, escaped, is at most 1 MiB.
fn sized_document() -> Value {
    (0..=60)
        .map(|step| sized_document_of(300 - step * 5))
        .find(|doc| {
            storage::encode_document(doc, map::ZID, "00000000-0000-4000-8000-000000000000").is_ok()
        })
        .unwrap()
}

/// A numbers document of the fixture's one set over every one of 569
/// comments, and 300 drawn people with a vote cell for each of `columns`.
/// Every count agrees with itself as the document reader requires; nothing
/// here is computed.
fn sized_document_of(columns: usize) -> Value {
    let mut doc = positive();
    let template = doc["statements"][0].clone();
    let statements = doc["statements"].as_array_mut().unwrap();
    for id in statements.len() as i32..SIZED_COMMENTS {
        let mut s = template.clone();
        s["id"] = json!(id);
        s["text"] = json!(format!("Generated comment {id}"));
        s["position"] = json!([f64::from(id) / 600.0, -f64::from(id) / 700.0]);
        statements.push(s);
    }
    let columns: Vec<i32> = (0..columns as i32).collect();
    let people = doc["counts"]["analysis_people"].as_u64().unwrap() as usize;
    let template = doc["drawing"][0].clone();
    let drawing: Vec<Value> = (0..people)
        .map(|index| {
            let mut p = template.clone();
            p["index"] = json!(index);
            p["position"] = json!([index as f64 / 300.0, -(index as f64) / 310.0]);
            p["votes"] = json!(
                columns
                    .iter()
                    .map(|c| ["agree", "disagree", "pass"][(index + *c as usize) % 3])
                    .collect::<Vec<_>>()
            );
            p
        })
        .collect();
    doc["drawing_statements"] = json!(columns);
    doc["drawing"] = json!(drawing);
    for field in [
        "submitted_statements",
        "visible_statements",
        "analysis_statements",
    ] {
        doc["counts"][field] = json!(SIZED_COMMENTS);
    }
    doc["counts"]["drawn_people"] = json!(people);
    doc
}

/// The fastest and slowest of five runs of `f`, in ms.
fn timed(mut f: impl FnMut()) -> (f64, f64) {
    let runs: Vec<f64> = (0..5)
        .map(|_| {
            let started = std::time::Instant::now();
            f();
            started.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    (
        runs.iter().copied().fold(f64::MAX, f64::min),
        runs.iter().copied().fold(0.0, f64::max),
    )
}

/// The most captures a conversation keeps (ten), each of a real
/// conversation's size, read through the route's own pool and its
/// one-second statement limit, as the page's login, with that login's
/// EXECUTE on the two functions the route used to call revoked: the read
/// answers from the stored capture rows. The log line gives the times.
#[test]
fn ten_conversation_sized_captures_answer_without_the_metadata_functions() {
    ten_conversation_sized(Form::WithCapture);
}

/// The same ten, stored as older two-row results: each is ranked by reading
/// its document's capture time, the one case where the choice parses a
/// document it may not serve. The log line gives the times of that path.
#[test]
fn ten_conversation_sized_older_results_are_ranked_by_their_documents() {
    ten_conversation_sized(Form::Older);
}

fn ten_conversation_sized(form: Form) {
    const CAPTURES: u64 = 10;
    let with_row = form == Form::WithCapture;
    let db = Database::new();
    let mut admin = db.db.connect("postgres");
    for tid in 4..SIZED_COMMENTS {
        admin
            .execute(
                "INSERT INTO comments(zid,tid,uid,pid,txt,mod) VALUES($1,$2,1,0,$3,1)",
                &[&map::ZID, &tid, &format!("Generated comment {tid}")],
            )
            .unwrap();
    }
    let document = sized_document();
    let document_bytes = serde_json::to_vec(&document).unwrap().len();
    assert!(document_bytes > 700_000, "{document_bytes}");
    let mut published = Vec::new();
    for i in 0..CAPTURES {
        published.push(db.publish_as(
            1000 + i * 1000,
            form,
            conversation_sized(i + 1),
            document.clone(),
        ));
    }
    let (_, newest) = published.last().unwrap().clone();
    let inputs: (i64, i64) = {
        let row = admin
            .query_one(
                "SELECT min(octet_length(i.body))::bigint, count(*) FROM delphi_jobs j
                 JOIN math_job_inputs i ON i.env=j.env AND i.zid=j.zid AND i.digest=j.config_effective#>>'{derived,atom,sha256}'
                 WHERE j.config_effective#>>'{derived,operation}'='blocs_numbers'",
                &[],
            )
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert!(
        inputs.0 > 3_500_000 && inputs.1 == CAPTURES as i64,
        "{inputs:?}"
    );

    // The page's login may call neither function.
    let mut reader = db.db.connect(&db.reader);
    for call in [
        "SELECT public.pd_blocs_metadata($1,$2::text::uuid)",
        "SELECT public.pd_run_record($1,$2::text::uuid)",
    ] {
        let err = reader.query(call, &[&ENV, &db.source]).unwrap_err();
        assert_eq!(
            err.code(),
            Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
            "{call}: {err}"
        );
    }

    let app = db.app();
    let started = std::time::Instant::now();
    let out = ask(app.clone(), None, None);
    let first = started.elapsed().as_secs_f64() * 1000.0;
    let value = body(&out);
    assert_eq!(value["version"], newest);
    assert_eq!(value["versions"].as_array().unwrap().len(), MAX_DOCUMENTS);
    assert_eq!(value["source"]["capture_ms"], 1000 + 1000 * (CAPTURES - 1));
    assert_eq!(
        value["freshness"]["status"],
        if with_row { "fresh" } else { "unknown" },
        "{}",
        value["freshness"]
    );
    if with_row {
        assert_eq!(value["source_created_at"], SOURCE_CREATED_AT);
    } else {
        assert!(value.get("source_created_at").is_none());
    }

    // What one request is made of, each on the page's login with the
    // route's statement limit: the stored text alone; the route's whole
    // statement; the statement and the checks of what it returned.
    reader
        .batch_execute("SET statement_timeout = '1000ms'")
        .unwrap();
    let text_only = timed(|| {
        reader
            .query_one(
                "SELECT sum(octet_length(public.pd_result_artifact_wire($1,p.artifact_id,$2)->>'wire'))::bigint
                 FROM public.delphi_result_publications p WHERE p.env=$1 AND p.zid=$3",
                &[&ENV, &FAMILY, &map::ZID],
            )
            .unwrap();
    });
    let latest: Option<&str> = None;
    let (documents, bytes) = (MAX_DOCUMENTS as i64, MAX_STORED_BYTES as i64);
    let statement = timed(|| {
        let params: [&(dyn postgres::types::ToSql + Sync); 7] = [
            &ENV,
            &map::ZID,
            &FAMILY,
            &MAX_FAMILY_BYTES,
            &latest,
            &documents,
            &bytes,
        ];
        assert_eq!(reader.query(SELECT, &params).unwrap().len(), MAX_DOCUMENTS);
    });
    // The statement up to one of its parts, counted: `keys` and `picked`
    // parse only the small rows; `lines` parses the chosen families whole.
    let through = |part: &str, next: &str, filter: &str| {
        format!(
            "{}) SELECT count(*) FROM {part} WHERE {filter}",
            &SELECT[..SELECT.find(&format!("), {next} AS MATERIALIZED")).unwrap()]
        )
    };
    let small_rows = through("keys", "ranked", "capture IS NOT NULL");
    let choice = timed(|| {
        let n: i64 = reader
            .query_one(&small_rows, &[&ENV, &map::ZID, &FAMILY, &MAX_FAMILY_BYTES])
            .unwrap()
            .get(0);
        assert_eq!(n, if with_row { CAPTURES as i64 } else { 0 });
    });
    // Every result given its capture time: from the small rows, or for a
    // result without the capture row, from its document.
    let ranked_rows = through("ranked", "picked", "captured IS NOT NULL");
    let ranked = timed(|| {
        let n: i64 = reader
            .query_one(&ranked_rows, &[&ENV, &map::ZID, &FAMILY, &MAX_FAMILY_BYTES])
            .unwrap()
            .get(0);
        assert_eq!(n, CAPTURES as i64);
    });
    let chosen_lines = through("lines", "chosen", "doc IS NOT NULL");
    let parsed = timed(|| {
        let n: i64 = reader
            .query_one(
                &chosen_lines,
                &[
                    &ENV,
                    &map::ZID,
                    &FAMILY,
                    &MAX_FAMILY_BYTES,
                    &latest,
                    &documents,
                ],
            )
            .unwrap()
            .get(0);
        assert_eq!(n, MAX_DOCUMENTS as i64);
    });
    let store = timed(|| {
        assert!(matches!(
            read(&mut reader, ENV, map::ZID, None).unwrap(),
            Read::Stored(_)
        ));
    });
    let request = timed(|| assert_eq!(ask(app.clone(), None, None).status, 200));
    eprintln!(
        "blocs read of {CAPTURES} {} (inputs of {}+ bytes, documents of {document_bytes} bytes): \
         first request HTTP {} in {first:.1} ms; fastest/slowest of five: request {:.1}/{:.1} ms, \
         store read with checks {:.1}/{:.1} ms, statement {:.1}/{:.1} ms, \
         through the chosen documents parsed and nothing sent {:.1}/{:.1} ms, \
         through every result ranked {:.1}/{:.1} ms, \
         through every small row parsed and no document {:.1}/{:.1} ms, \
         stored text alone {:.1}/{:.1} ms",
        if with_row {
            "captures with the capture row"
        } else {
            "older two-row results"
        },
        inputs.0,
        out.status,
        request.0,
        request.1,
        store.0,
        store.1,
        statement.0,
        statement.1,
        parsed.0,
        parsed.1,
        ranked.0,
        ranked.1,
        choice.0,
        choice.1,
        text_only.0,
        text_only.1,
    );
    drop(app);
}
