//! Cross-engine differential conformance helper & unit tests comparing
//! nginx's in-process vote pre-router against Rust's own `request_reasoned`,
//! `request_identity`, `Conversations`, and credential-presence checks.
use super::{Conversations, request_identity, request_reasoned};
use crate::http::{Headers, Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{env, fs};

#[derive(Deserialize)]
struct CorpusCase {
    id: String,
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body_b64: String,
    list: String,
    identity_no_write: bool,
    first_contact: bool,
}

#[derive(Serialize)]
struct CorpusVerdict {
    id: String,
    rust_ok: bool,
    reason: String,
}

fn evaluate_case(case: &CorpusCase) -> (bool, String) {
    let body = STANDARD
        .decode(&case.body_b64)
        .expect("valid base64 body in corpus");
    let raw_headers: Vec<(&str, &str)> = case
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let req = Request {
        method: case.method.clone(),
        target: case.target.clone(),
        headers: Headers::from_raw(raw_headers),
        body,
    };

    // 1. Exact parser check: request_identity (when identity_no_write=1) or request_reasoned.
    let parsed = if case.identity_no_write {
        request_identity(&req)
    } else {
        request_reasoned(&req).map(|(cid, raw)| (cid, raw, None))
    };
    let (cid, _raw, named) = match parsed {
        Ok(ok) => ok,
        Err(reason) => return (false, format!("handback:{reason}")),
    };

    // 2. Exact allowlist check (same Conversations::parse as live writer startup).
    let list_opt = if case.list.is_empty() {
        None
    } else {
        Some(case.list.as_str())
    };
    let conversations = match Conversations::parse(list_opt) {
        Ok(c) => c,
        Err(_) => return (false, "handback:invalid_list".into()),
    };
    if !conversations.answers(&cid) {
        return (false, "handback:conversation_unlisted".into());
    }

    // 3. Exact credential-presence & Bearer prefix check (post_votes::prepare
    //    L1710-1718 + polis_auth::participant::verify_claims L323-325).
    //    Note: cryptographic signature verification stays strictly in Rust.
    let auth = req.headers.get("authorization");
    let has_bearer = auth.is_some_and(|a| {
        a.strip_prefix("Bearer ")
            .is_some_and(|tok| !tok.is_empty() && tok.len() <= 16384)
    });
    match auth {
        None if case.first_contact && named.is_none() => (true, "ok:first_contact".into()),
        None => (false, "handback:no_token".into()),
        Some(_) if has_bearer => (true, "ok:bearer".into()),
        Some(_) => (false, "handback:token_refused_scheme".into()),
    }
}

#[test]
fn request_identity_declines_five_js_json_disagreements() {
    let base = br#"{"conversation_id":"2listed","tid":3,"vote":0}"#;
    let make = |body: Vec<u8>, ct: &str| Request {
        method: "POST".into(),
        target: "/api/v3/votes".into(),
        headers: Headers::from_raw([
            ("host", "localhost"),
            ("content-type", ct),
            ("authorization", "Bearer fixture"),
        ]),
        body,
    };
    let append = |extra: &[u8]| {
        let mut out = base[..base.len() - 1].to_vec();
        out.extend_from_slice(extra);
        out.push(b'}');
        out
    };

    assert_eq!(request_identity(&make(base.to_vec(), "application/json")).is_ok(), true);
    assert_eq!(
        request_identity(&make(append(br#","constructor":"x""#), "application/json")).err(),
        Some("shape_keys")
    );
    assert_eq!(
        request_identity(&make(base.to_vec(), "constructor")).err(),
        Some("shape_content_type")
    );
    let mut bom = b"\xef\xbb\xbf".to_vec();
    bom.extend_from_slice(base);
    assert_eq!(
        request_identity(&make(bom, "application/json")).err(),
        Some("shape_json")
    );
    assert_eq!(
        request_identity(&make(append(br#","pid":"\ud800""#), "application/json")).err(),
        Some("shape_json")
    );
    assert_eq!(
        request_identity(&make(append(br#","agid":1e500"#), "application/json")).err(),
        Some("shape_json")
    );
}

#[test]
fn evaluate_pre_route_differential_corpus() {
    let Ok(in_path) = env::var("POLIS_PRE_ROUTE_CORPUS_IN") else {
        return;
    };
    let out_path = env::var("POLIS_PRE_ROUTE_CORPUS_OUT")
        .expect("POLIS_PRE_ROUTE_CORPUS_OUT required when POLIS_PRE_ROUTE_CORPUS_IN is set");
    let raw = fs::read_to_string(&in_path).expect("read corpus JSON");
    let cases: Vec<CorpusCase> = serde_json::from_str(&raw).expect("parse corpus JSON");
    let verdicts: Vec<CorpusVerdict> = cases
        .iter()
        .map(|case| {
            let (rust_ok, reason) = evaluate_case(case);
            CorpusVerdict {
                id: case.id.clone(),
                rust_ok,
                reason,
            }
        })
        .collect();
    fs::write(
        &out_path,
        serde_json::to_string_pretty(&verdicts).expect("serialize verdicts"),
    )
    .expect("write verdicts JSON");
}
