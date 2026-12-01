//! The narrative routes without a database: who may ask, the request's
//! framing and bounds, the digest check, the stored pack's answer, the
//! admission's answers, and the route's own answers before any read.
use super::*;
use crate::http::Headers;
use contract::{
    Env, Label, PromptIdentity, PromptMessage, PromptRequest, TopicNamer, TopicRunSource, UserRole,
};
use serde_json::{Value, json};

const CID: &str = "conv1";
const RID: &str = "rep1";
const EXPORT: &str = "external_0b1c2d3e-4f50-4a61-8b72-93a4b5c6d7e8";
const OTHER_EXPORT: &str = "external_1b1c2d3e-4f50-4a61-8b72-93a4b5c6d7e8";
const PACK_JOB: &str = "0f0e0d0c-0b0a-4908-8706-050403020100";
const RUN_JOB: &str = "1f0e0d0c-0b0a-4908-8706-050403020100";

fn digest(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn pack_spec() -> PromptPackSpec {
    PromptPackSpec {
        version: contract::PACK_VERSION,
        env: Env::new("shadow-test").unwrap(),
        source: TopicRunSource {
            job_id: JobId::new(RUN_JOB).unwrap(),
            conversation_id: PublicId::new(CID).unwrap(),
            report_id: PublicId::new(RID).unwrap(),
        },
        topic_namer: TopicNamer::Keywords {},
        prompt: PromptIdentity {
            version: Label::new("narrative-v1").unwrap(),
            sha256: Sha256Hex::new(digest('a')).unwrap(),
        },
    }
}

fn input_section(name: &str, body: usize) -> InputSection {
    InputSection {
        section: SectionName::new(name).unwrap(),
        request: PromptRequest {
            system: "system".into(),
            messages: contract::Bounded::new(vec![PromptMessage {
                role: UserRole,
                content: "x".repeat(body),
            }])
            .unwrap(),
            max_tokens: 4000,
        },
        comments_xml: "<comments/>".into(),
        comments_csv: "comment-id,comment".into(),
        citation_ids: vec![],
    }
}

/// One stored section as the pack step stores it (the `pack` attribute).
fn stored(name: &str, body: usize) -> Value {
    json!({
        "schema_version": 1,
        "conversation_id": CID,
        "report_id": RID,
        "export_id": EXPORT,
        "input_digest": digest('b'),
        "pack_job_id": PACK_JOB,
        "pack": serde_json::to_value(pack_spec()).unwrap(),
        "vote_convention": serde_json::to_value(ExportVoteConvention).unwrap(),
        "result_schema": serde_json::to_value(ResultSchema).unwrap(),
        "section": serde_json::to_value(input_section(name, body)).unwrap(),
    })
}

fn sections(values: &[Value]) -> PackRead {
    PackRead::Sections {
        job: PACK_JOB.into(),
        stored: values.iter().map(Value::to_string).collect(),
    }
}

fn ids() -> (PublicId, PublicId) {
    (PublicId::new(CID).unwrap(), PublicId::new(RID).unwrap())
}

fn import(export: &str, input_digest: &str) -> NarrativeImport {
    serde_json::from_value(json!({
        "schema_version": 1,
        "conversation_id": CID,
        "report_id": RID,
        "export_id": export,
        "input_digest": input_digest,
        "section": null,
        "model": "a-model",
        "results": [{
            "section": "group_informed_consensus",
            "report_data": {"id": "d", "title": "t", "paragraphs": [{
                "id": "p", "title": "pt",
                "sentences": [{"clauses": [{"text": "c", "citations": [1]}]}]
            }]}
        }]
    }))
    .unwrap()
}

fn code_of(refusal: &Refusal) -> &'static str {
    refusal.code.code()
}

#[test]
fn administrators_and_permitted_owners_may_ask_and_everyone_else_is_told_why_not() {
    assert!(decide(true, false, false).is_ok());
    assert!(decide(true, true, false).is_ok());
    assert!(decide(false, true, true).is_ok());
    let owner_without = decide(false, true, false).unwrap_err();
    assert_eq!(owner_without.status(), 403);
    assert_eq!(code_of(&owner_without), "NARRATIVE_NOT_PERMITTED");
    for permitted in [false, true] {
        let other = decide(false, false, permitted).unwrap_err();
        assert_eq!(other.status(), 403);
        assert_eq!(code_of(&other), "OWNER_REQUIRED");
    }
}

#[test]
fn the_build_code_is_what_the_admission_records() {
    assert_eq!(build_code(&"a".repeat(40)), Some("a".repeat(40)));
    assert_eq!(build_code(&"0".repeat(64)), Some("0".repeat(64)));
    for bad in [
        "unknown",
        "",
        &"a".repeat(39),
        &"a".repeat(65),
        &"A".repeat(40),
    ] {
        assert_eq!(build_code(bad), None, "{bad}");
    }
}

fn get(target: &str) -> Request {
    Request {
        method: "GET".into(),
        target: target.into(),
        headers: Headers::default(),
        body: vec![],
    }
}

#[test]
fn the_inputs_query_names_a_report_and_maybe_a_section_and_nothing_else() {
    let q = inputs_query(&get(&format!(
        "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}&section=group_informed_consensus"
    )))
    .unwrap();
    assert_eq!(q.conversation_id.as_str(), CID);
    assert_eq!(q.report_id.as_str(), RID);
    assert_eq!(q.section.unwrap().as_str(), "group_informed_consensus");
    assert!(
        inputs_query(&get(&format!(
            "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
        )))
        .unwrap()
        .section
        .is_none()
    );
    for query in [
        String::new(),
        format!("conversation_id={CID}"),
        format!("report_id={RID}"),
        format!("conversation_id={CID}&report_id={RID}&report_id={RID}"),
        format!("conversation_id={CID}&report_id={RID}&zid=1"),
        format!("conversation_id=a-b&report_id={RID}"),
    ] {
        let refusal = inputs_query(&get(&format!("{INPUTS_PATH}?{query}"))).unwrap_err();
        assert_eq!(code_of(&refusal), "REPORT_NOT_FOUND", "{query}");
        assert_eq!(refusal.status(), 422);
    }
    let refusal = inputs_query(&get(&format!(
        "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}&section=a%20b"
    )))
    .unwrap_err();
    assert_eq!(code_of(&refusal), "SECTION_NOT_FOUND");
}

fn post(headers: &[(&str, &str)], body: &[u8]) -> Request {
    Request {
        method: "POST".into(),
        target: RESULTS_PATH.into(),
        headers: Headers::from_raw(headers.iter().copied()),
        body: body.to_vec(),
    }
}

#[test]
fn an_import_is_bounded_at_a_mebibyte_by_its_declared_length_before_it_is_read() {
    let over = (contract::MAX_IMPORT_BYTES + 1).to_string();
    let refusal = results_framing(&post(
        &[
            ("content-type", "application/json"),
            ("content-length", &over),
        ],
        b"",
    ))
    .unwrap_err();
    assert_eq!(refusal.status(), 413);
    assert_eq!(code_of(&refusal), "NARRATIVE_TOO_LARGE");
    let at = contract::MAX_IMPORT_BYTES.to_string();
    assert!(
        results_framing(&post(
            &[
                ("content-type", "application/json"),
                ("content-length", &at)
            ],
            b"{}",
        ))
        .is_ok()
    );
    for ok in [
        "application/json",
        "application/json; charset=utf-8",
        "Application/JSON",
    ] {
        assert!(
            results_framing(&post(&[("content-type", ok)], b"{}")).is_ok(),
            "{ok}"
        );
    }
    for bad in [None, Some("text/plain"), Some("application/jsonx")] {
        let headers: Vec<(&str, &str)> = bad.map(|t| ("content-type", t)).into_iter().collect();
        let refusal = results_framing(&post(&headers, b"{}")).unwrap_err();
        assert_eq!(code_of(&refusal), "INVALID_NARRATIVE", "{bad:?}");
    }
}

#[test]
fn the_inputs_answer_is_the_stored_pack_in_the_contracts_shape() {
    let (cid, rid) = ids();
    let body = inputs_answer(
        sections(&[stored("group_informed_consensus", 10), stored("t_0_1", 10)]),
        &cid,
        &rid,
        None,
    )
    .unwrap();
    let answer: NarrativeInputs = serde_json::from_str(&body).unwrap();
    assert_eq!(answer.sections.len(), 2);
    assert_eq!(answer.pack_job_id.as_str(), PACK_JOB);
    assert_eq!(answer.export_id.as_str(), EXPORT);
    assert_eq!(answer.input_digest.as_str(), digest('b'));
    assert_eq!(answer.topic_namer, TopicNamer::Keywords {});
    let value: Value = serde_json::from_str(&body).unwrap();
    // What the CLI reads, and nothing it would take for an error.
    for key in ["status", "error", "ok", "success", "zid", "account"] {
        assert!(value.get(key).is_none(), "{key}");
    }
    assert_eq!(
        value["sections"][0]["section"],
        json!("group_informed_consensus")
    );
}

#[test]
fn a_report_with_no_sealed_pack_or_section_is_422_and_never_404() {
    let (cid, rid) = ids();
    let section = SectionName::new("t_0_1").unwrap();
    let cases = [
        (PackRead::NotReady, None, "NARRATIVE_INPUTS_NOT_READY"),
        (PackRead::NoSection, Some(&section), "SECTION_NOT_FOUND"),
        (
            PackRead::TooLarge { sections: 120 },
            None,
            "NARRATIVE_INPUTS_TOO_LARGE",
        ),
        (
            PackRead::TooLarge { sections: 1 },
            Some(&section),
            "NARRATIVE_SECTION_TOO_LARGE",
        ),
    ];
    for (read, section, code) in cases {
        let refusal = inputs_answer(read, &cid, &rid, section).unwrap_err();
        assert_eq!(code_of(&refusal), code);
        assert_eq!(refusal.status(), 422);
    }
}

#[test]
fn served_sizes_are_bounded_as_the_contract_bounds_them() {
    let (cid, rid) = ids();
    // Two sections of 3.5 MiB: each is servable alone, not together.
    let big = 3 * 1024 * 1024 + 512 * 1024;
    let refusal = inputs_answer(
        sections(&[stored("a", big), stored("b", big)]),
        &cid,
        &rid,
        None,
    )
    .unwrap_err();
    assert_eq!(code_of(&refusal), "NARRATIVE_INPUTS_TOO_LARGE");
    let section = SectionName::new("a").unwrap();
    assert!(inputs_answer(sections(&[stored("a", big)]), &cid, &rid, Some(&section)).is_ok());
    let refusal = inputs_answer(
        sections(&[stored("a", contract::MAX_INPUTS_BYTES + 1)]),
        &cid,
        &rid,
        Some(&section),
    )
    .unwrap_err();
    assert_eq!(code_of(&refusal), "NARRATIVE_SECTION_TOO_LARGE");
}

#[test]
fn a_stored_pack_that_does_not_read_as_one_pack_is_unavailable_not_the_clients_fault() {
    let (cid, rid) = ids();
    let mut other_export = stored("t_0_1", 10);
    other_export["export_id"] = json!(OTHER_EXPORT);
    let mut other_job = stored("t_0_1", 10);
    other_job["pack_job_id"] = json!(RUN_JOB);
    let mut extra = stored("t_0_1", 10);
    extra["account"] = json!(7);
    let mut bad_key = stored("t_0_1", 10);
    bad_key["pack"]["key"] = json!(digest('c'));
    for broken in [other_export, other_job, extra, bad_key] {
        let refusal = inputs_answer(
            sections(&[stored("group_informed_consensus", 10), broken]),
            &cid,
            &rid,
            None,
        )
        .unwrap_err();
        assert_eq!(code_of(&refusal), "NARRATIVE_INPUTS_UNAVAILABLE");
        assert_eq!(refusal.status(), 503);
    }
    // A pack of another conversation or report is never served for this one.
    let other = PublicId::new("other").unwrap();
    for (c, r) in [(&other, &rid), (&cid, &other)] {
        let refusal = inputs_answer(sections(&[stored("a", 1)]), c, r, None).unwrap_err();
        assert_eq!(code_of(&refusal), "NARRATIVE_INPUTS_UNAVAILABLE");
    }
}

#[test]
fn stale_inputs_are_refused_before_anything_is_admitted() {
    let pack: StoredSection = serde_json::from_value(stored("a", 1)).unwrap();
    assert!(check_digest(&import(EXPORT, &digest('b')), &pack).is_ok());
    for stale in [
        import(EXPORT, &digest('c')),
        import(OTHER_EXPORT, &digest('b')),
    ] {
        let refusal = check_digest(&stale, &pack).unwrap_err();
        assert_eq!(refusal.status(), 422);
        assert_eq!(code_of(&refusal), "STALE_NARRATIVE_INPUTS");
    }
}

#[test]
fn the_specification_the_import_admits_names_no_account() {
    let pack: StoredSection = serde_json::from_value(stored("a", 1)).unwrap();
    let imported = import(EXPORT, &digest('b'));
    let spec = NarrativeImportSpec::new(
        pack.pack.env.clone(),
        pack.pack_job_id.clone(),
        &pack.pack,
        &imported,
        None,
        None,
    )
    .unwrap();
    let text = serde_json::to_string(&spec).unwrap();
    for word in ["account", "uid", "imported_by"] {
        assert!(!text.contains(word), "{word}");
    }
    // pd_derived_admit's own checks: the key is the key, the source the pack.
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["key"], json!(spec.key().as_str()));
    assert_eq!(value["source"]["job_id"], json!(PACK_JOB));
}

#[test]
fn the_admissions_answers_are_a_job_and_its_state_or_a_contract_refusal() {
    let enqueued = admission(
        &json!({"outcome": "enqueued", "job_id": PACK_JOB, "state": "queued", "derived": {}}),
    )
    .unwrap();
    assert_eq!(enqueued.status(), 202);
    let body: Value =
        serde_json::from_str(&crate::wire::to_json(enqueued.reply()).unwrap()).unwrap();
    assert_eq!(body, json!({"job_id": PACK_JOB, "state": "queued"}));
    let existing =
        admission(&json!({"outcome": "existing", "job_id": PACK_JOB, "state": "succeeded"}))
            .unwrap();
    assert_eq!(existing.status(), 200);
    let conflict = admission(&json!({"outcome": "conflict", "job_id": PACK_JOB})).unwrap_err();
    assert_eq!(
        (conflict.status(), code_of(&conflict)),
        (409, "IMPORT_CONFLICT")
    );
    for word in [
        "source_missing",
        "source_env",
        "source_conversation",
        "source_not_succeeded",
    ] {
        let refused = admission(&json!({"outcome": "refused", "reason": word})).unwrap_err();
        assert_eq!(
            (refused.status(), code_of(&refused)),
            (422, "NARRATIVE_SOURCE_REFUSED")
        );
    }
    for odd in [
        json!({"outcome": "refused", "reason": "something_new"}),
        json!({"outcome": "enqueued", "job_id": "not-a-uuid", "state": "queued"}),
        json!({"outcome": "enqueued", "job_id": PACK_JOB, "state": "pondering"}),
        json!({"outcome": "none"}),
        json!(null),
    ] {
        let refusal = admission(&odd).unwrap_err();
        assert_eq!(
            (refusal.status(), code_of(&refusal)),
            (503, "NARRATIVE_STORAGE_UNAVAILABLE"),
            "{odd}"
        );
    }
}

// --- the route, with pools it never reaches ------------------------------------

fn unreachable_pool(limits: db::Limits) -> Arc<db::Pool> {
    // Nothing listens on port 1; every test below answers before a read.
    let config: postgres::Config = "postgres://nobody@127.0.0.1:1/none".parse().unwrap();
    db::Pool::new(
        polis_queue_adapter::jobs::transport::Connector::Plain(Box::new(config)),
        limits,
    )
}

fn app(on: bool) -> (Arc<App>, Option<State>) {
    let cfg = crate::config::Config {
        listen: String::new(),
        math_env: "test".into(),
        cache_size: 10,
        pca_cache_size: 10,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: true,
        use_network_host: false,
        production: true,
        pool: pool_limits(),
    };
    let mut app = App::new(&cfg, unreachable_pool(pool_limits()));
    let mut state = None;
    if on {
        let narrative = Narrative::new(
            unreachable_pool(pool_limits()),
            unreachable_pool(auth_pool_limits()),
            "shadow-test".into(),
            "0".repeat(40),
        );
        state = Some(narrative.state.clone());
        app.delphi_narrative = Some(narrative);
    }
    (Arc::new(app), state)
}

fn body_of(out: &Outgoing) -> Value {
    let bytes = match &out.body {
        crate::http::Body::Fixed(bytes) => bytes.clone(),
        crate::http::Body::Chunked(chunks) => chunks.concat(),
        crate::http::Body::Empty => return Value::Null,
    };
    serde_json::from_slice(&bytes).unwrap()
}

fn header<'a>(out: &'a Outgoing, name: &str) -> Option<&'a str> {
    out.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[tokio::test]
async fn switched_off_every_request_on_the_paths_goes_back_to_node() {
    let (app, _) = app(false);
    for req in [
        get(&format!(
            "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
        )),
        post(&[("content-type", "application/json")], b"{}"),
    ] {
        assert_eq!(route::handle(app.clone(), req).await.status, 502);
    }
}

#[tokio::test]
async fn served_answers_are_the_contracts_and_never_404() {
    let (app, _) = app(true);
    // Not signed in: 401, before any read.
    let out = route::handle(
        app.clone(),
        get(&format!(
            "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
        )),
    )
    .await;
    assert_eq!(out.status, 401);
    let body = body_of(&out);
    assert_eq!(body["code"], json!("AUTH_REQUIRED"));
    assert_eq!(body["status"], json!("error"));
    assert_eq!(header(&out, "cache-control"), Some("no-store"));
    // A bad query: 422, before identity.
    let out = route::handle(app.clone(), get(&format!("{INPUTS_PATH}?report_id={RID}"))).await;
    assert_eq!(
        (out.status, body_of(&out)["code"].clone()),
        (422, json!("REPORT_NOT_FOUND"))
    );
    // An import over its bound: 413 from its declared length, before decoding.
    let over = (contract::MAX_IMPORT_BYTES + 1).to_string();
    let out = route::handle(
        app.clone(),
        post(
            &[
                ("content-type", "application/json"),
                ("content-length", &over),
            ],
            b"",
        ),
    )
    .await;
    assert_eq!(
        (out.status, body_of(&out)["code"].clone()),
        (413, json!("NARRATIVE_TOO_LARGE"))
    );
    // Who is asking comes before the body is decoded: an undecodable
    // import from nobody signed in is 401, not 422.
    let out = route::handle(
        app.clone(),
        post(&[("content-type", "application/json")], b"{}"),
    )
    .await;
    assert_eq!(
        (out.status, body_of(&out)["code"].clone()),
        (401, json!("AUTH_REQUIRED"))
    );
    // A decoded import with no account: 401.
    let body = serde_json::to_vec(&import(EXPORT, &digest('b'))).unwrap();
    let out = route::handle(
        app.clone(),
        post(&[("content-type", "application/json")], &body),
    )
    .await;
    assert_eq!(
        (out.status, body_of(&out)["code"].clone()),
        (401, json!("AUTH_REQUIRED"))
    );
    // A method the CLI never sends goes back to Node.
    let mut wrong = get(&format!(
        "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
    ));
    wrong.method = "POST".into();
    assert_eq!(route::handle(app.clone(), wrong).await.status, 502);
}

#[tokio::test]
async fn with_every_place_taken_the_route_answers_503_at_once() {
    let (app, state) = app(true);
    let state = state.unwrap();
    let held: Vec<_> = (0..MAX_IN_FLIGHT).map(|_| state.admit().unwrap()).collect();
    let started = std::time::Instant::now();
    for (req, code) in [
        (
            get(&format!(
                "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
            )),
            "NARRATIVE_INPUTS_UNAVAILABLE",
        ),
        (
            post(&[("content-type", "application/json")], b"{}"),
            "NARRATIVE_STORAGE_UNAVAILABLE",
        ),
    ] {
        let out = route::handle(app.clone(), req).await;
        assert_eq!(
            (out.status, body_of(&out)["code"].clone()),
            (503, json!(code))
        );
        assert_eq!(header(&out, "retry-after"), Some(RETRY_AFTER));
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "shedding must not wait"
    );
    assert_eq!(state.busy(), 2);
    drop(held);
    let out = route::handle(
        app.clone(),
        get(&format!(
            "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
        )),
    )
    .await;
    assert_eq!(out.status, 401, "a freed place admits again");
}

#[test]
fn an_import_is_refused_until_its_storage_exists() {
    // The place where an admitted import's receipt row and document will be
    // written, in the admission's own transaction, once migration 000053 is
    // merged. Until then every import that passes every check is refused
    // here, before `pd_derived_admit`: 503, and nothing imported. When the
    // storage lands this test becomes the database test of that transaction
    // (the receipt, the document and the admission commit together or not
    // at all).
    let refusal = keep_import().unwrap_err();
    assert_eq!(refusal.status(), 503);
    assert_eq!(code_of(&refusal), "NARRATIVE_STORAGE_UNAVAILABLE");
    let body: Value = serde_json::from_str(&crate::wire::to_json(&refusal).unwrap()).unwrap();
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|m| m.contains("Nothing was imported")),
        "{body}"
    );
}

#[test]
fn the_routes_login_must_act_as_their_own_role() {
    assert!(login_acts_as_role("polis_narrative_api").is_ok());
    for other in ["postgres", "polis_api", "polis_narrative_api_x", ""] {
        let error = login_acts_as_role(other).unwrap_err().to_string();
        assert!(error.contains(DATABASE_URL), "{error}");
        // The error names the setting and the role, never the login found.
        assert!(
            other.is_empty() || !error.contains(&format!(" {other} ")),
            "{error}"
        );
    }
}

#[test]
fn the_inputs_answer_is_compressed_and_tagged_off_the_request_thread() {
    let json = format!("{{\"text\":\"{}\"}}", "a".repeat(4096));
    let etag = route::weak_etag(json.as_bytes());
    let gz = prepare(json.clone(), true);
    assert!(gz.gzip);
    assert_eq!(gz.etag, etag, "the ETag is the JSON's, before compression");
    assert_eq!(&gz.body[..2], &[0x1f, 0x8b]);
    assert_eq!(gz.body, crate::compress::gzip(json.as_bytes()).unwrap());
    let plain = prepare(json.clone(), false);
    assert!(!plain.gzip);
    assert_eq!((plain.body, plain.etag), (json.into_bytes(), etag));
    // A small answer is sent as it is, as the compression middleware does.
    let small = prepare("{}".into(), true);
    assert!(!small.gzip);
    assert_eq!(small.body, b"{}");
    // Sent as prepared bytes: no hashing or compression when it is sent.
    let out = route::stored_json(
        &get(&format!(
            "{INPUTS_PATH}?conversation_id={CID}&report_id={RID}"
        )),
        route::res_for_tests(200),
        Some(gz.body.clone()),
        gz.gzip,
        &gz.etag,
        true,
    );
    assert_eq!(out.status, 200);
    assert_eq!(header(&out, "content-encoding"), Some("gzip"));
    assert_eq!(header(&out, "etag"), Some(gz.etag.as_str()));
    assert_eq!(header(&out, "vary"), Some("Authorization, Accept-Encoding"));
}

#[test]
fn a_place_is_held_until_the_last_of_its_work_ends() {
    let state = State::new(1);
    let place = state.admit().unwrap();
    // A piece of the request's work still running holds a clone.
    let work = place.clone();
    drop(place);
    assert!(
        state.admit().is_none(),
        "the place went before its work ended"
    );
    drop(work);
    assert!(
        state.admit().is_some(),
        "the place came back when the work ended"
    );
}

// --- the role's grants, as the routes use them (an owned Postgres) -------------

/// Every statement the routes run on their own login, run as the role
/// `polis_narrative_api` (migration 000052) against a database the test builds
/// with the release's own migrations, with no rows: each is within the role's
/// grants. The admission is asked as a look-up only (`p_spec` NULL), which
/// writes nothing. The database, its applying login and its teardown are the
/// topic map's migrated database (POLIS_API_TEST_DATABASE_URL is a superuser
/// URL to a throwaway server); the statements run after `SET ROLE` from the
/// server's superuser, so they have the role's privileges and nothing else.
#[cfg(feature = "db-tests")]
#[test]
fn the_narrative_role_may_run_every_statement_the_routes_run_and_nothing_wider() {
    let db = crate::delphi_topic_map::tests::migrated_database_tests::Migrated::new();
    let mut c = db.connect("postgres");
    let migrated: bool = c
        .query_one(
            "SELECT to_regrole('polis_narrative_api') IS NOT NULL AND to_regprocedure('public.pd_derived_admit(text,text,uuid,integer,jsonb,text)') IS NOT NULL",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(
        migrated,
        "the release's migrations must create the role and the admission (000050, 000052)"
    );
    let mut tx = c.transaction().unwrap();
    tx.batch_execute("SET LOCAL ROLE polis_narrative_api")
        .unwrap();
    let (env, zid, uid) = ("shadow-narrative-grant-test", -4242_i32, -4242_i32);
    assert!(tx.query_opt(OWNER_SQL, &[&zid]).unwrap().is_none());
    assert!(
        !tx.query_one(PERMITTED_SQL, &[&uid])
            .unwrap()
            .get::<_, bool>(0)
    );
    let job = "00000000-0000-4000-8000-000000000000";
    assert!(
        tx.query_opt(SEALED_SQL, &[&job, &zid, &env])
            .unwrap()
            .is_none()
    );
    let none: Option<&str> = None;
    let row = tx
        .query_one(PACK_SQL, &[&env, &zid, &"rep", &none, &MAX_STORED_BYTES])
        .unwrap();
    assert_eq!(row.get::<_, Option<String>>(0), None);
    assert!(
        tx.query_opt(EXPORT_SQL, &[&env, &zid, &"rep", &"external_x"])
            .unwrap()
            .is_none()
    );
    let reply: String = tx
        .query_one(
            ADMIT_SQL,
            &[
                &env,
                &digest('d').as_str(),
                &job,
                &zid,
                &none,
                &"0".repeat(40),
            ],
        )
        .unwrap()
        .get(0);
    let reply: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(reply["outcome"], json!("refused"));
    assert_eq!(reply["reason"], json!("source_missing"));
    // Nothing wider: no other column of a granted table, no participation table.
    for denied in [
        "SELECT * FROM public.conversations LIMIT 1",
        "SELECT * FROM public.delphi_entitlements LIMIT 1",
        "SELECT * FROM public.delphi_jobs LIMIT 1",
        "SELECT 1 FROM public.votes LIMIT 1",
        "SELECT 1 FROM public.comments LIMIT 1",
        "SELECT 1 FROM public.participants LIMIT 1",
        "SELECT 1 FROM public.zinvites LIMIT 1",
    ] {
        tx.batch_execute("SAVEPOINT denied").unwrap();
        let error = tx.batch_execute(denied).unwrap_err();
        assert_eq!(
            error.code(),
            Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
            "{denied}"
        );
        tx.batch_execute("ROLLBACK TO SAVEPOINT denied").unwrap();
    }
    tx.rollback().unwrap();
}
