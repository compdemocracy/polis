//! Real release admission, fenced publication and restricted metadata-only HTTP reads.
use super::*;
use crate::delphi_blocs::{self as blocs, tests::positive};
use crate::delphi_topic_map::tests::{
    self as map, database_tests, migrated_database_tests::Migrated,
};
use polis_queue_adapter::jobs::transport::Connector;
use serde_json::{Value, json};
use std::sync::Arc;
const ENV: &str = "test";
const REPORT: &str = "r2blocsfixture";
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
        admin.batch_execute(&format!("CREATE ROLE {reader} LOGIN; GRANT polis_topic_report_reader TO {reader}; GRANT SELECT(report_id,zid) ON reports TO {reader}; GRANT SELECT ON delphi_result_jobs,delphi_result_publications TO {reader}; GRANT EXECUTE ON FUNCTION pd_result_artifact_wire(text,uuid,text),pd_blocs_metadata(text,uuid),pd_run_record(text,uuid) TO {reader}; INSERT INTO users(uid,hname) VALUES(1,'generated'); INSERT INTO conversations(zid,owner,topic) VALUES({},1,'generated blocs'); INSERT INTO reports(report_id,zid) VALUES('{REPORT}',{}); INSERT INTO participants(zid,pid,uid) VALUES({},0,1);",map::ZID,map::ZID,map::ZID)).unwrap();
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
        // A synthetic capture and document exercise storage, not numerical discovery.
        let atom = format!(
            "{{\"schema\":\"polis-blocs.inputs/1\",\"inputs\":{}}}",
            json!({"run":{"job_id":self.source},"read_at_ms":time,"freshness":{"vote_count":0,"comment_count":4},"math":{"tick":7}})
        );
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
        let job = reply["job_id"].as_str().unwrap().to_owned();
        let mut doc = positive();
        doc["source"]["run"] = json!(self.source);
        doc["source"]["capture_ms"] = json!(time);
        doc["source"]["input_sha256"] = json!(atom_sha);
        doc["sets"][0]["selector"]["source_run"] = json!(self.source);
        let raw = serde_json::to_vec(&doc).unwrap();
        let sha = format!("{:x}", Sha256::digest(&raw));
        let wire = polis_topic_map::blocs_storage::encode_document(&doc, map::ZID, &job).unwrap();
        let (owner, attempt) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let claim: Value = ex
            .query_one(
                "SELECT pq_claim($1,1::smallint,$2,$3,60,'derived')",
                &[&ENV, &owner, &attempt],
            )
            .unwrap()
            .get(0);
        assert_eq!(claim["job_id"], job);
        let epoch = claim["lease_epoch"]
            .as_i64()
            .unwrap_or_else(|| claim["lease_epoch"].as_str().unwrap().parse().unwrap());
        let job_id = uuid::Uuid::parse_str(&job).unwrap();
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
        (job, sha)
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
    assert!(value["source_created_at"].is_string());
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
    corrupt(&mut admin, &"x".repeat(2 * 1024 * 1024 + 1));
    assert_eq!(ask(app.clone(), None, None).status, 422);
    corrupt(&mut admin, &original);
    assert_eq!(ask(app.clone(), None, None).status, 200);
    drop(app);
}
