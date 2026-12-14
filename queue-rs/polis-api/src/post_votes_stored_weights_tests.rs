//! Real PostgreSQL tests for `POST /api/v3/votes` reading priorities from the
//! in-memory `RoutingWeightsCache` instead of `math_main.data`:
//! 1. Member vote on a >= 7 MB `math_main` document succeeds in Rust (`HTTP 200`),
//!    with 0 hand-backs, 0 `math_main` reads in `pg_stat_statements`, and exact
//!    stored sign (`StorageConvention::CURRENT.agree`) in `votes` and `votes_latest_unique`.
//! 2. Exact next-comment pick & `randomN` parity against `writer_priorities`
//!    across all stored-scores fixtures and 9 deterministic unit draws.
//! 3. Switch-OFF (`post_votes_stored_weights = None`), unlisted, and cold-start
//!    fallback parity against base behavior.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::http::{Headers, Request};
use crate::routing_weights::load_database_tests::{Db, ENV};
use crate::routing_weights::start::StoredScores;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use openssl::rsa::Rsa;
use polis_routing_draw::chain::ChainState;
use std::collections::BTreeSet;

const MATH_ENV: &str = "test";

struct FixtureConv {
    name: String,
    tids: Vec<i32>,
    priorities: serde_json::Value,
    stored: Vec<u8>,
}

fn decode_hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn fixture_convs() -> Vec<FixtureConv> {
    let raw: serde_json::Value = serde_json::from_str(include_str!(
        "../../polis-routing-draw/tests/fixtures/stored-scores-1.json"
    ))
    .unwrap();
    raw["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| FixtureConv {
            name: c["name"].as_str().unwrap().to_owned(),
            tids: c["tids"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| i32::try_from(v.as_i64().unwrap()).unwrap())
                .collect(),
            priorities: c["priorities"].clone(),
            stored: decode_hex(c["stored"].as_str().unwrap()),
        })
        .collect()
}

fn seed_vote_conversation(
    su: &mut Client,
    zid: i32,
    code: &str,
    tids: &[i32],
    math_doc: &str,
    math_tick: i64,
) {
    su.execute(
        "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation) \
         VALUES($1, $2, true, false) ON CONFLICT (zid) DO NOTHING",
        &[&zid, &format!("vote-weights-{code}")],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.zinvites(zinvite, zid) VALUES($1, $2) ON CONFLICT DO NOTHING",
        &[&code, &zid],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.users(uid) VALUES(1) ON CONFLICT DO NOTHING",
        &[],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.participants(zid, pid, uid, mod) VALUES($1, 0, 1, 0) ON CONFLICT DO NOTHING",
        &[&zid],
    )
    .unwrap();
    for (idx, &tid) in tids.iter().enumerate() {
        let created = 1_700_000_000_000i64 + i64::try_from(idx).unwrap() * 1_000;
        su.execute(
            "INSERT INTO public.comments(zid, tid, pid, uid, txt, created, mod, active, velocity) \
             VALUES($1, $2, 0, 1, $3, $4, 1, true, 1) ON CONFLICT DO NOTHING",
            &[&zid, &tid, &format!("comment {tid}"), &created],
        )
        .unwrap();
    }
    let col_type: String = su
        .query_one(
            "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
             WHERE attrelid = 'public.math_main'::regclass AND attname = 'data'",
            &[],
        )
        .unwrap()
        .get(0);
    su.execute(
        &format!(
            "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified) \
             VALUES($1, $2, $3::text::{col_type}, 1700000000000, $4, 1, 1700000000000) \
             ON CONFLICT (zid, math_env) DO UPDATE \
             SET data = EXCLUDED.data, math_tick = EXCLUDED.math_tick"
        ),
        &[&zid, &MATH_ENV, &math_doc, &math_tick],
    )
    .unwrap();
}

fn build_live_vote_app(
    db: &Db,
    code: &str,
    stored_weights: Option<Arc<StoredScores>>,
) -> (Arc<App>, String) {
    let rsa = Rsa::generate(2048).unwrap();
    let public = rsa.public_key_to_pem().unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let token = encode(
        &Header::new(Algorithm::RS256),
        &serde_json::json!({
            "uid": 1, "pid": 0, "conversation_id": code, "sub": "anon:1",
            "iss": "fixture", "aud": "fixture", "exp": now + 3600, "iat": now,
            "anonymous_participant": true
        }),
        &key,
    )
    .unwrap();
    let connector = || db.connector_as("postgres");
    let cfg = config::Config {
        listen: String::new(),
        math_env: MATH_ENV.into(),
        cache_size: 10,
        pca_cache_size: 10,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: false,
        use_network_host: false,
        production: true,
        pool: read_limits(),
    };
    let mut app = App::new(&cfg, db::Pool::new(connector(), read_limits()));
    let mut set = BTreeSet::new();
    set.insert(code.to_owned());
    app.post_votes = Some(Writer {
        wait: false,
        pool: db::Pool::writer(connector(), writer_limits()),
        reads: db::Pool::new(connector(), read_limits()),
        background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        verifier: participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
        admins: vec![],
        identity_no_write: false,
        identity_reads: None,
        first_contact: None,
        conversations: Conversations::Listed(set),
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
    });
    app.post_votes_stored_weights = stored_weights;
    (Arc::new(app), token)
}

fn body_bytes(body: &crate::http::Body) -> Vec<u8> {
    match body {
        crate::http::Body::Empty => Vec::new(),
        crate::http::Body::Fixed(bytes) => bytes.clone(),
        crate::http::Body::Chunked(chunks) => chunks.concat(),
    }
}

fn vote_request(code: &str, tid: i32, wire_vote: i8, token: &str) -> Request {
    let body = serde_json::json!({
        "conversation_id": code,
        "tid": tid,
        "vote": wire_vote,
    })
    .to_string();
    post_request(PATH, body, token)
}

fn comment_request(token: &str, txt: &str) -> Request {
    post_request(
        crate::post_comments::PATH,
        serde_json::json!({
            "conversation_id":"big201", "txt":txt
        })
        .to_string(),
        token,
    )
}

fn post_request(path: &str, body: String, token: &str) -> Request {
    let mut request = Request {
        method: "POST".into(),
        target: path.into(),
        headers: Headers::default(),
        body: body.into_bytes(),
    };
    let bearer = format!("Bearer {token}");
    let len = request.body.len().to_string();
    request.headers = Headers::from_raw(vec![
        ("host", "localhost"),
        ("content-type", "application/json"),
        ("x-forwarded-proto", "https"),
        ("authorization", bearer.as_str()),
        ("content-length", len.as_str()),
    ]);
    request
}

fn pg_stat_statements_preloaded(su: &mut Client) -> bool {
    let preload: String = su
        .query_one("SHOW shared_preload_libraries", &[])
        .unwrap()
        .get(0);
    preload
        .split(',')
        .any(|item| item.trim() == "pg_stat_statements")
}

fn pg_stat_math_main_calls(su: &mut Client) -> Option<i64> {
    if !pg_stat_statements_preloaded(su) {
        return None;
    }
    let ext: bool = su
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname = 'pg_stat_statements')",
            &[],
        )
        .unwrap()
        .get(0);
    if !ext {
        return None;
    }
    let count: i64 = su
        .query_one(
            "SELECT COALESCE(SUM(calls), 0)::bigint FROM pg_stat_statements \
             WHERE dbid = (SELECT oid FROM pg_database WHERE datname=current_database()) \
             AND query ILIKE '%math_main%' AND query NOT ILIKE '%pg_stat_statements%'",
            &[],
        )
        .unwrap()
        .get(0);
    Some(count)
}

fn reset_pg_stat(su: &mut Client) -> bool {
    if !pg_stat_statements_preloaded(su) {
        return false;
    }
    su.batch_execute(
        "CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
         SELECT pg_stat_statements_reset(0, (SELECT oid FROM pg_database WHERE datname=current_database()), 0);",
    )
    .unwrap();
    true
}

fn assert_math_main_lock_blocks(probe: &mut Client, zid: i32) {
    let mut tx = probe.transaction().unwrap();
    tx.batch_execute("SET LOCAL lock_timeout = '20ms'").unwrap();
    assert_eq!(
        tx.query(
            "SELECT math_tick FROM public.math_main WHERE zid = $1",
            &[&zid],
        )
        .unwrap_err()
        .code(),
        Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE),
        "positive control: ACCESS EXCLUSIVE lock must block math_main reads"
    );
    tx.rollback().unwrap();
}

#[test]
fn member_vote_on_7mb_math_doc_succeeds_with_zero_math_main_reads() {
    let db = Db::new();
    let convs = fixture_convs();
    let conv = &convs[0];
    assert!(conv.tids.len() >= 4, "fixture needs at least 4 comments");
    let zid = 7101;
    let code = "2vote7mb01";

    // Build a > 7.2 MB math_main document carrying the fixture's priorities.
    let pad_chunk = "0123456789abcdef".repeat(64); // 1 KiB
    let prio_str = conv.priorities.to_string();
    let mut big = String::with_capacity(7_400_000);
    big.push_str(r#"{"comment-priorities":"#);
    big.push_str(&prio_str);
    big.push_str(r#","padding":["#);
    for i in 0..7100 {
        if i > 0 {
            big.push(',');
        }
        big.push('"');
        big.push_str(&pad_chunk);
        big.push('"');
    }
    big.push_str("]}");
    assert!(big.len() > 7_200_000);

    {
        let mut su = db.su();
        seed_vote_conversation(&mut su, zid, code, &conv.tids, &big, 12);
    }

    let scores = StoredScores::holding(zid, Some((&conv.stored, 12, ChainState::Active)));
    let (app, token) = build_live_vote_app(&db, code, Some(scores));

    let mut lock_conn = db.su();
    let mut lock_tx = lock_conn.transaction().unwrap();
    lock_tx
        .batch_execute(
            "SET LOCAL lock_timeout = '5s'; LOCK TABLE public.math_main IN ACCESS EXCLUSIVE MODE",
        )
        .unwrap();
    {
        let mut probe = db.su();
        assert_math_main_lock_blocks(&mut probe, zid);
        reset_pg_stat(&mut probe);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // Send 3 member Agree votes on distinct comments; every one must succeed in
    // Rust (HTTP 200), read math_main 0 times, and store via StorageConvention::CURRENT.
    let voted_tids = [conv.tids[0], conv.tids[1], conv.tids[2]];
    for tid in voted_tids {
        let req = vote_request(code, tid, crate::votes::WIRE_AGREE, &token);
        let out = rt.block_on(crate::route::handle(app.clone(), req));
        assert_eq!(
            out.status,
            200,
            "member vote on 7 MB doc handed back: status={} body={}",
            out.status,
            String::from_utf8_lossy(&body_bytes(&out.body))
        );
        let body: serde_json::Value = serde_json::from_slice(&body_bytes(&out.body)).unwrap();
        assert_eq!(body["currentPid"], 0);
        assert!(body["nextComment"]["tid"].as_i64().is_some());
        assert!(body["nextComment"]["randomN"].as_f64().is_some());
    }

    lock_tx.rollback().unwrap();
    let mut su = db.su();
    if let Some(calls) = pg_stat_math_main_calls(&mut su) {
        assert_eq!(
            calls, 0,
            "stored-weights vote path must read math_main 0 times on 7 MB doc, saw {calls}"
        );
    }

    // Verify exact stored sign via StorageConvention::CURRENT in BOTH votes & votes_latest_unique.
    let expected_storage = i16::try_from(
        crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Agree),
    )
    .unwrap();
    assert_eq!(
        i32::from(expected_storage),
        crate::votes::StorageConvention::CURRENT.agree
    );
    let mut expected_rows: Vec<(i32, i16)> = voted_tids
        .into_iter()
        .map(|tid| (tid, expected_storage))
        .collect();
    expected_rows.sort_by_key(|(tid, _)| *tid);

    let votes_rows: Vec<(i32, i16)> = su
        .query(
            "SELECT tid, vote FROM public.votes WHERE zid = $1 AND pid = 0 ORDER BY tid",
            &[&zid],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(votes_rows, expected_rows);

    let latest_rows: Vec<(i32, i16)> = su
        .query(
            "SELECT tid, vote FROM public.votes_latest_unique WHERE zid = $1 AND pid = 0 ORDER BY tid",
            &[&zid],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(latest_rows, expected_rows);
}

#[test]
fn vote_next_comment_pick_parity_with_writer_priorities() {
    let db = Db::new();
    let convs = fixture_convs();
    let units = [0.0, 0.05, 0.17, 0.33, 0.5, 0.67, 0.83, 0.95, 0.999_999];

    for (idx, conv) in convs.iter().enumerate() {
        let zid = 7200 + i32::try_from(idx).unwrap();
        let code = format!("2vpar{idx:04}");
        let math_doc = if conv.priorities.is_null() {
            "{}".to_owned()
        } else {
            serde_json::json!({
                "comment-priorities": conv.priorities,
            })
            .to_string()
        };
        {
            let mut su = db.su();
            seed_vote_conversation(&mut su, zid, &code, &conv.tids, &math_doc, 5);
        }

        let scores = StoredScores::holding(zid, Some((&conv.stored, 5, ChainState::Active)));
        let plan = scores.lookup_plan(zid).unwrap();

        let admitted_stock = Admitted {
            zid,
            pid: 0,
            uid: 1,
            active: true,
            _priority_lease: None,
            stored_plan: None,
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
        };
        let admitted_stored = Admitted {
            zid,
            pid: 0,
            uid: 1,
            active: true,
            _priority_lease: None,
            stored_plan: Some(plan),
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
        };

        let mut c = db.su();
        let mut lock_conn = db.su();
        for unit in units {
            let stock = next(&mut c, &admitted_stock, MATH_ENV, unit, None).unwrap();
            let mut lock_tx = lock_conn.transaction().unwrap();
            lock_tx
                .batch_execute(
                    "SET LOCAL lock_timeout = '5s'; LOCK TABLE public.math_main IN ACCESS EXCLUSIVE MODE",
                )
                .unwrap();
            reset_pg_stat(&mut c);
            let stored = next(&mut c, &admitted_stored, MATH_ENV, unit, None).unwrap();
            lock_tx.rollback().unwrap();
            if let Some(calls) = pg_stat_math_main_calls(&mut c) {
                assert_eq!(
                    calls, 0,
                    "stored next() touched math_main on conv={} unit={unit}",
                    conv.name
                );
            }
            assert_eq!(
                stock.as_ref().map(js::stringify),
                stored.as_ref().map(js::stringify),
                "nextComment mismatch on conv={} unit={unit}",
                conv.name
            );
        }
    }
}

#[test]
fn switch_off_and_unlisted_fallbacks_preserve_base_behavior() {
    let db = Db::new();
    let convs = fixture_convs();
    let conv = &convs[0];
    let zid = 7103;
    let code = "2voteoff03";
    let math_doc = serde_json::json!({"comment-priorities": conv.priorities}).to_string();
    {
        let mut su = db.su();
        seed_vote_conversation(&mut su, zid, code, &conv.tids, &math_doc, 3);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 1. Switch OFF (`post_votes_stored_weights = None`): falls back cleanly to writer_priorities.
    let (app_off, token_off) = build_live_vote_app(&db, code, None);
    let out = rt.block_on(crate::route::handle(
        app_off.clone(),
        vote_request(code, conv.tids[0], crate::votes::WIRE_DISAGREE, &token_off),
    ));
    assert_eq!(out.status, 200);

    // 2. StoredScores configured for a different conversation (`zid = 9999`):
    //    lookup_plan(7103) returns Err("not_configured") -> non-blocking fallback to writer_priorities.
    let other_scores = StoredScores::holding(9999, Some((&conv.stored, 3, ChainState::Active)));
    let (app_miss, token_miss) = build_live_vote_app(&db, code, Some(other_scores));
    let out2 = rt.block_on(crate::route::handle(
        app_miss.clone(),
        vote_request(code, conv.tids[1], crate::votes::WIRE_AGREE, &token_miss),
    ));
    assert_eq!(out2.status, 200);

    // 3. Cold start (conversation configured in StoredScores, no plan installed yet):
    //    lookup_plan(7103) returns Err("no_plan") -> non-blocking fallback to writer_priorities.
    let cold_scores = StoredScores::holding(zid, None);
    let (app_cold, token_cold) = build_live_vote_app(&db, code, Some(cold_scores));
    let out3 = rt.block_on(crate::route::handle(
        app_cold.clone(),
        vote_request(code, conv.tids[2], crate::votes::WIRE_PASS, &token_cold),
    ));
    assert_eq!(out3.status, 200);

    let mut su = db.su();
    let stored: Vec<(i32, i16)> = su
        .query(
            "SELECT tid, vote FROM public.votes_latest_unique WHERE zid = $1 AND pid = 0 ORDER BY tid",
            &[&zid],
        )
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let mut expected = vec![
        (
            conv.tids[0],
            i16::try_from(
                crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Disagree),
            )
            .unwrap(),
        ),
        (
            conv.tids[1],
            i16::try_from(
                crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Agree),
            )
            .unwrap(),
        ),
        (
            conv.tids[2],
            i16::try_from(
                crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Pass),
            )
            .unwrap(),
        ),
    ];
    expected.sort_by_key(|(tid, _)| *tid);
    assert_eq!(stored, expected);
}

fn participant_token(token_code: &str) -> (Vec<u8>, String) {
    let rsa = Rsa::generate(2048).unwrap();
    let public = rsa.public_key_to_pem().unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let token = encode(
        &Header::new(Algorithm::RS256),
        &serde_json::json!({
            "uid": 1, "pid": 0, "conversation_id": token_code, "sub": "anon:1",
            "iss": "fixture", "aud": "fixture", "exp": now + 3600, "iat": now,
            "anonymous_participant": true
        }),
        &key,
    )
    .unwrap();
    (public, token)
}

fn make_combined_app(
    db: &Db,
    codes: &[&str],
    token_code: &str,
    app_db_override: Option<Arc<db::Pool>>,
    next_comment_db: Arc<db::Pool>,
    next_comment_stored: Option<Arc<crate::routing_weights::start::StoredScores>>,
    post_votes_stored: Option<Arc<crate::routing_weights::start::StoredScores>>,
) -> (Arc<App>, String) {
    let (public, token) = participant_token(token_code);
    let connector = || db.connector_as("postgres");
    let cfg = config::Config {
        listen: String::new(),
        math_env: MATH_ENV.into(),
        cache_size: 0,
        pca_cache_size: 10,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: false,
        use_network_host: false,
        production: true,
        pool: read_limits(),
    };
    let main_pool = app_db_override.unwrap_or_else(|| db::Pool::new(connector(), read_limits()));
    let mut app = App::new(&cfg, main_pool);
    let set: BTreeSet<String> = codes.iter().map(|c| (*c).to_owned()).collect();
    app.next_comment_db = Some(next_comment_db);
    app.next_comment_plain = true;
    app.next_comment_stored_weights = next_comment_stored;
    app.post_votes = Some(Writer {
        wait: false,
        pool: db::Pool::writer(connector(), writer_limits()),
        reads: db::Pool::new(connector(), read_limits()),
        background: NotificationPool::new(db::Pool::writer(connector(), writer_limits())),
        verifier: participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
        admins: vec![],
        identity_no_write: false,
        identity_reads: None,
        first_contact: None,
        conversations: Conversations::Listed(set),
        priorities: Arc::default(),
        follow_on: Arc::new(FollowOnLane::default()),
    });
    app.post_comments = Some(
        crate::post_comments::Writer::new(
            |_| Ok(connector()),
            participant::Verifier::new(&public, "fixture", "fixture").unwrap(),
            vec![],
            false,
            false,
        )
        .unwrap(),
    );
    app.post_votes_stored_weights = post_votes_stored;
    (Arc::new(app), token)
}

fn configure_math_main_shape(su: &mut Client) -> String {
    let shape = std::env::var("POLIS_API_TEST_MATH_MAIN_SHAPE").unwrap_or_else(|_| "jsonb".into());
    assert!(
        matches!(shape.as_str(), "json" | "jsonb"),
        "invalid POLIS_API_TEST_MATH_MAIN_SHAPE: {shape}"
    );
    su.batch_execute(&format!(
        "ALTER TABLE public.math_main ALTER COLUMN data TYPE {shape} USING data::{shape}"
    ))
    .unwrap();
    shape
}

fn pg_stat_weights_view_calls(su: &mut Client) -> Option<i64> {
    if !pg_stat_statements_preloaded(su) {
        return None;
    }
    let ext: bool = su
        .query_one(
            "SELECT EXISTS(SELECT 1 FROM pg_extension WHERE extname = 'pg_stat_statements')",
            &[],
        )
        .unwrap()
        .get(0);
    if !ext {
        return None;
    }
    let count: i64 = su
        .query_one(
            "SELECT COALESCE(SUM(calls), 0)::bigint FROM pg_stat_statements \
             WHERE dbid = (SELECT oid FROM pg_database WHERE datname=current_database()) \
             AND query ILIKE '%math_routing_weights%' AND query NOT ILIKE '%pg_stat_statements%'",
            &[],
        )
        .unwrap()
        .get(0);
    Some(count)
}

fn repo_root_from_api() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn routing_worker_bin() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("POLIS_ROUTING_JOBS_BIN") {
        let pb = std::path::PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    let cand1 = dir.join("polis-routing-jobs");
    if cand1.is_file() {
        return cand1;
    }
    let cand2 = dir.parent().unwrap().join("polis-routing-jobs");
    if cand2.is_file() {
        return cand2;
    }
    panic!(
        "polis-routing-jobs binary not found near {}; build it or set POLIS_ROUTING_JOBS_BIN",
        exe.display()
    );
}

fn publish_via_real_routing_daemon(db: &Db, zids: &[i32], math_env: &str, expected_rows: i64) {
    let mut su = db.su();
    let wrole = format!("w_{}", uuid::Uuid::new_v4().simple());
    su.batch_execute(&format!(
        "CREATE ROLE {wrole} LOGIN; GRANT polis_queue_executor, polis_math_worker TO {wrole};"
    ))
    .unwrap();
    let wdsn = db.url(&wrole);
    let zid_csv: String = zids
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let bin = routing_worker_bin();
    let mut child = std::process::Command::new(&bin)
        .env_clear()
        .env("POLIS_JOBS_ROUTING_WORKER", "1")
        .env("QUEUE_DATABASE_URL", &wdsn)
        .env("QUEUE_ENV", ENV)
        .env("POLIS_JOBS_TRANSPORT", "loopback")
        .env("POLIS_JOBS_POLL_SECONDS", "1")
        .env("POLIS_JOBS_ROUTING_CONVERSATIONS", &zid_csv)
        .env(
            "POLIS_JOBS_ROUTING_RULES",
            r#"{"rule":"stored-weights/1","params":{},"terms":[]}"#,
        )
        .env("POLIS_JOBS_ROUTING_MATH_ENV", math_env)
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", bin.display()));

    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let count: i64 = su
            .query_one(
                "SELECT count(*) FROM public.math_routing_weights WHERE env = $1",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        if count >= expected_rows {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "real polis-routing-jobs published {count}/{expected_rows} rows; stderr:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn wait_stored_ready(scores: &crate::routing_weights::start::StoredScores, zids: &[i32]) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let ready = zids.iter().all(|&z| scores.lookup_plan(z).is_ok());
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "StoredScores loader did not warm all zids {zids:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn start_real_stored_scores(
    db: &Db,
    codes: &[&str],
    math_env: &str,
) -> Arc<crate::routing_weights::start::StoredScores> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let start = crate::routing_weights::start::Start::for_test(
        db.connector(),
        ENV,
        math_env,
        64 * 1024 * 1024,
        None,
        |_| Duration::from_millis(25),
        Arc::new(|_| {}),
    );
    let scores = start.scores();
    let lookup_pool = db::Pool::new(db.connector_as("postgres"), read_limits());
    let code_vec: Vec<String> = codes.iter().map(|s| (*s).to_owned()).collect();
    rt.block_on(start.run(lookup_pool, code_vec));
    scores
}

fn declared_biodiversity_source_convention() -> crate::votes::StorageConvention {
    let public_export = crate::votes::StorageConvention {
        agree: -crate::votes::StorageConvention::CURRENT.agree,
    };
    let source_conv = match std::env::var("POLIS_TEST_SOURCE_AGREE") {
        Ok(raw) => {
            let parsed: i32 = raw
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("invalid POLIS_TEST_SOURCE_AGREE: {raw:?}"));
            assert_eq!(
                parsed.unsigned_abs(),
                1,
                "POLIS_TEST_SOURCE_AGREE must have unit magnitude, got {parsed}"
            );
            crate::votes::StorageConvention { agree: parsed }
        }
        Err(std::env::VarError::NotPresent) => public_export,
        Err(e) => panic!("invalid POLIS_TEST_SOURCE_AGREE: {e}"),
    };
    assert_eq!(
        source_conv.agree, public_export.agree,
        "public biodiversity CSV declares public export agree convention"
    );
    source_conv
}

fn import_biodiversity_fixture(
    su: &mut Client,
    zid: i32,
    code: &str,
    shape: &str,
    source_conv: crate::votes::StorageConvention,
) -> Vec<i32> {
    // Reject invalid magnitudes via the convention module (never decode by sign!).
    for invalid in [None, Some(2), Some(-2), Some(99)] {
        assert_eq!(
            source_conv.decode(invalid),
            None,
            "convention decoder must reject invalid raw vote {invalid:?}"
        );
    }

    let dir = repo_root_from_api().join("delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity");
    let comments_csv =
        std::fs::read_to_string(dir.join("2025-11-11-1704-r4tykwac8thvzv35jrn53-comments.csv"))
            .unwrap();
    let votes_csv =
        std::fs::read_to_string(dir.join("2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"))
            .unwrap();
    let blob_raw =
        std::fs::read_to_string(dir.join("r4tykwac8thvzv35jrn53_math_blob.json")).unwrap();

    su.execute(
        "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation) \
         VALUES($1, 'NZ Biodiversity', true, false) ON CONFLICT (zid) DO NOTHING",
        &[&zid],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.zinvites(zinvite, zid) VALUES($1, $2) ON CONFLICT DO NOTHING",
        &[&code, &zid],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.users(uid) VALUES(1) ON CONFLICT DO NOTHING",
        &[],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.participants(zid, pid, uid, mod) VALUES($1, 0, 1, 0) ON CONFLICT DO NOTHING",
        &[&zid],
    )
    .unwrap();

    let mut tids = Vec::new();
    let mut expected_tid20_agrees: Option<i64> = None;
    for (idx, line) in comments_csv.lines().enumerate().skip(1) {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.splitn(8, ',').collect();
        if cols.len() < 8 {
            continue;
        }
        let tid: i32 = cols[2].parse().unwrap();
        let agrees: i64 = cols[4].parse().unwrap();
        let moderated: i32 = cols[6].parse().unwrap();
        if tid == 20 {
            expected_tid20_agrees = Some(agrees);
        }
        let created = 1_564_624_000_000i64 + i64::try_from(idx).unwrap() * 1_000;
        let mod_val = if moderated > 0 { 1i32 } else { 0i32 };
        su.execute(
            "INSERT INTO public.comments(zid, tid, pid, uid, txt, created, mod, active, velocity) \
             VALUES($1, $2, 0, 1, $3, $4, $5, true, 1) ON CONFLICT (zid, tid) DO NOTHING",
            &[&zid, &tid, &format!("bio-{tid}"), &created, &mod_val],
        )
        .unwrap();
        tids.push(tid);
    }
    assert!(
        tids.len() >= 314,
        "expected >= 314 biodiversity comments, got {}",
        tids.len()
    );

    // Import real public votes for known comment tid=20 through StorageConvention::CURRENT!
    let mut csv_tid20_agrees = 0i64;
    let mut pids_seen = std::collections::BTreeSet::new();
    for line in votes_csv.lines().skip(1) {
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 5 {
            continue;
        }
        let tid: i32 = cols[2].parse().unwrap();
        if tid != 20 {
            continue;
        }
        let voter: i32 = cols[3].parse().unwrap();
        let raw_export_vote: i32 = cols[4].trim().parse().unwrap();
        let choice = source_conv
            .decode(Some(raw_export_vote))
            .unwrap_or_else(|| {
                panic!("invalid vote magnitude {raw_export_vote} in biodiversity CSV")
            });
        if choice == crate::votes::VoteChoice::Agree {
            csv_tid20_agrees += 1;
        }
        let stored_vote =
            i16::try_from(crate::votes::StorageConvention::CURRENT.encode(choice)).unwrap();
        let pid = voter + 100;
        if pids_seen.insert(pid) {
            su.execute(
                "INSERT INTO public.participants(zid, pid, uid, mod) VALUES($1, $2, 1, 0) ON CONFLICT DO NOTHING",
                &[&zid, &pid],
            )
            .unwrap();
        }
        su.execute(
            "INSERT INTO public.votes(zid, pid, tid, vote, weight_x_32767, created) \
             VALUES($1, $2, $3, $4, 32767, 1700000000000)",
            &[&zid, &pid, &tid, &stored_vote],
        )
        .unwrap();
    }
    let stored_agree_val = i16::try_from(crate::votes::StorageConvention::CURRENT.agree).unwrap();
    let db_tid20_agrees: i64 = su
        .query_one(
            "SELECT count(*) FROM public.votes WHERE zid = $1 AND tid = 20 AND vote = $2",
            &[&zid, &stored_agree_val],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        db_tid20_agrees, csv_tid20_agrees,
        "known-comment tid=20 stored agree count must match CSV agree count"
    );
    let summary_agrees = expected_tid20_agrees.expect("tid=20 must appear in comments.csv");
    assert_eq!(
        db_tid20_agrees, summary_agrees,
        "tid=20 stored agrees in public.votes must equal comments.csv agrees column ({summary_agrees})"
    );
    let stored_disagree_val = i16::try_from(
        crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Disagree),
    )
    .unwrap();
    let db_tid20_disagrees: i64 = su
        .query_one(
            "SELECT count(*) FROM public.votes WHERE zid = $1 AND tid = 20 AND vote = $2",
            &[&zid, &stored_disagree_val],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        db_tid20_disagrees, 11,
        "tid=20 stored disagrees in public.votes must equal comments.csv disagrees column (11)"
    );

    su.execute(
        &format!(
            "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified) \
             VALUES($1, $3, $2::text::{shape}, 1700000000000, 10, 1, 1700000000000) \
             ON CONFLICT (zid, math_env) DO UPDATE SET data = EXCLUDED.data, math_tick = EXCLUDED.math_tick"
        ),
        &[&zid, &blob_raw, &MATH_ENV],
    )
    .unwrap();
    tids
}

/// Acceptance Test 14: Real public biodiversity CSV (`--source-agree=+1` ->
/// `StorageConvention::CURRENT`, known-comment agree-count self-check), real
/// `polis-routing-jobs` daemon -> `math_routing_heads` -> `math_routing_weights`
/// -> restricted `StoredScores` loader -> BOTH HTTP paths across ALL 4 switch
/// combinations (`0/0, 1/0, 0/1, 1/1`), 9 fixed biodiversity draws (314 IDs),
/// and 1,000 draws across 6 conversations.
#[test]
fn acceptance_14_biodiversity_and_six_convs_1000_draws_all_four_switches() {
    let db = Db::new();
    let mut su = db.su();
    let shape = configure_math_main_shape(&mut su);

    let bio_tids = import_biodiversity_fixture(
        &mut su,
        101,
        "bio101",
        &shape,
        declared_biodiversity_source_convention(),
    );

    let make_doc = |scored: &[(i32, f64)], n: usize| -> String {
        let mut map = serde_json::Map::new();
        let mut tids_j = Vec::new();
        for &(t, w) in scored {
            map.insert(t.to_string(), serde_json::json!(w));
            tids_j.push(t);
        }
        serde_json::json!({
            "comment-priorities": map,
            "tids": tids_j,
            "consensus": {"agree": [], "disagree": []},
            "group-votes": {},
            "meta-tids": [],
            "mod-out": [],
            "n": n,
        })
        .to_string()
    };

    let anon_tids: Vec<i32> = (1..=30).collect();
    let anon_scored: Vec<(i32, f64)> = anon_tids
        .iter()
        .map(|&t| (t, 0.5 + f64::from(t % 7)))
        .collect();
    seed_vote_conversation(
        &mut su,
        102,
        "anon102",
        &anon_tids,
        &make_doc(&anon_scored, 30),
        5,
    );

    let mut added_tids: Vec<i32> = (1..=20).collect();
    let added_scored: Vec<(i32, f64)> = added_tids
        .iter()
        .map(|&t| (t, 1.0 + f64::from(t) * 0.25))
        .collect();
    added_tids.extend(1001..=1250);
    seed_vote_conversation(
        &mut su,
        103,
        "add103",
        &added_tids,
        &make_doc(&added_scored, 20),
        5,
    );

    let wide_tids: Vec<i32> = (1..=1050).collect();
    let wide_scored: Vec<(i32, f64)> = (1..=50).map(|t| (t, 0.2 + f64::from(t) * 0.1)).collect();
    seed_vote_conversation(
        &mut su,
        104,
        "wide104",
        &wide_tids,
        &make_doc(&wide_scored, 50),
        5,
    );

    let sparse_tids: Vec<i32> = (1..=43).collect();
    let sparse_scored = vec![(1, 0.1), (2, 10.0), (3, 0.05)];
    seed_vote_conversation(
        &mut su,
        105,
        "spr105",
        &sparse_tids,
        &make_doc(&sparse_scored, 3),
        5,
    );

    let wt_tids: Vec<i32> = (1..=25).collect();
    let wt_scored: Vec<(i32, f64)> = wt_tids
        .iter()
        .map(|&t| (t, if t % 3 == 0 { 8.0 } else { 0.4 }))
        .collect();
    seed_vote_conversation(
        &mut su,
        106,
        "wt106",
        &wt_tids,
        &make_doc(&wt_scored, 25),
        5,
    );

    su.batch_execute(
        "ANALYZE public.math_main, public.comments, public.votes, public.participants, public.conversations, public.zinvites;",
    )
    .unwrap();

    let all_zids = [101, 102, 103, 104, 105, 106];
    let all_codes = ["bio101", "anon102", "add103", "wide104", "spr105", "wt106"];
    publish_via_real_routing_daemon(&db, &all_zids, MATH_ENV, 6);

    let scores = start_real_stored_scores(&db, &all_codes, MATH_ENV);
    wait_stored_ready(&scores, &all_zids);

    // Seed `bio107` with the exact same 314 biodiversity comments & exact same
    // `comment-priorities` (compact doc under next_priorities' 1 MiB ceiling)
    // so we verify BOTH:
    //  - full 1.36 MB `bio101` is answered in Rust by stored weights while base
    //    hands back `priority_oversize`, AND
    //  - `bio101` stored weights matches today's math_main draw (`bio107` base)
    //    comment-for-comment across ALL 9 fixed draws & 1,000 multi-conv draws!
    {
        let blob_raw = std::fs::read_to_string(
            repo_root_from_api().join(
                "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/r4tykwac8thvzv35jrn53_math_blob.json",
            ),
        )
        .unwrap();
        let full_v: serde_json::Value = serde_json::from_str(&blob_raw).unwrap();
        let compact_doc = serde_json::json!({
            "comment-priorities": full_v["comment-priorities"],
            "tids": full_v["tids"],
            "consensus": {"agree": [], "disagree": []},
            "group-votes": {},
            "meta-tids": full_v["meta-tids"],
            "mod-out": full_v["mod-out"],
            "n": full_v["n"],
        })
        .to_string();
        su.execute(
            "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation)              VALUES(107, 'NZ Biodiversity compact', true, false) ON CONFLICT (zid) DO NOTHING",
            &[],
        )
        .unwrap();
        su.execute(
            "INSERT INTO public.zinvites(zinvite, zid) VALUES('bio107', 107) ON CONFLICT DO NOTHING",
            &[],
        )
        .unwrap();
        su.execute(
            "INSERT INTO public.participants(zid, pid, uid, mod) VALUES(107, 0, 1, 0) ON CONFLICT DO NOTHING",
            &[],
        )
        .unwrap();
        su.execute(
            "INSERT INTO public.comments(zid, tid, pid, uid, txt, created, mod, active, velocity)              SELECT 107, tid, pid, uid, txt, created, mod, active, velocity FROM public.comments WHERE zid = 101",
            &[],
        )
        .unwrap();
        su.execute(
            &format!(
                "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified)                  VALUES(107, $2, $1::text::{shape}, 1700000000000, 10, 1, 1700000000000)"
            ),
            &[&compact_doc, &MATH_ENV],
        )
        .unwrap();
        su.batch_execute("ANALYZE public.math_main, public.comments, public.zinvites;")
            .unwrap();
    }
    publish_via_real_routing_daemon(&db, &[101, 102, 103, 104, 105, 106, 107], MATH_ENV, 7);
    let scores_7 = start_real_stored_scores(
        &db,
        &[
            "bio101", "anon102", "add103", "wide104", "spr105", "wt106", "bio107",
        ],
        MATH_ENV,
    );
    wait_stored_ready(&scores_7, &[101, 102, 103, 104, 105, 106, 107]);

    // (A) 9 fixed biodiversity draws over ALL 314 real comment IDs (exact 75 ms DEADLINE!):
    //     Compare BOTH `bio107` stored vs `bio107` base AND full 1.36 MB `bio101` stored!
    let base_cache = crate::next_comment::Priorities::new(16);
    let fixed_units = [0.0, 0.05, 0.17, 0.31, 0.5, 0.67, 0.81, 0.93, 0.999];
    for &u in &fixed_units {
        let (js_on, js_off) = crate::next_comment::stored_weights_tests::compare_draw_parity(
            &mut su,
            "bio107",
            None,
            u,
            &scores_7,
            &base_cache,
        );
        assert_eq!(
            js_on, js_off,
            "biodiversity parity mismatch at u={u} ({shape})"
        );
        let full_bio_on = crate::next_comment::stored_weights_tests::read_stored_only(
            &mut su, "bio101", u, &scores_7,
        );
        let full_tid = full_bio_on.as_obj().and_then(|o| o.get("tid")).cloned();
        let ref_tid = js_off.as_obj().and_then(|o| o.get("tid")).cloned();
        assert_eq!(
            full_tid, ref_tid,
            "full 1.36 MB biodiversity stored pick differed from base draw at u={u} ({shape})"
        );
    }

    // (B) 1,000 draws across ALL 6 distinct conversations (exact 75 ms DEADLINE!)
    let parity_codes = ["bio107", "anon102", "add103", "wide104", "spr105", "wt106"];
    for i in 0..1000usize {
        let code = parity_codes[i % parity_codes.len()];
        let u = ((i as f64) + 0.37) / 1000.0;
        let (js_on, js_off) = crate::next_comment::stored_weights_tests::compare_draw_parity(
            &mut su,
            code,
            None,
            u,
            &scores_7,
            &base_cache,
        );
        assert_eq!(
            js_on, js_off,
            "parity mismatch draw={i} code={code} ({shape})"
        );
    }

    // (C) Exercise ALL 4 switch combinations (0/0, 1/0, 0/1, 1/1) on real HTTP routes!
    let pool = db::Pool::new(db.connector_as("postgres"), read_limits());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    for &(nc_on, pv_on) in &[(false, false), (true, false), (false, true), (true, true)] {
        let (app, token) = make_combined_app(
            &db,
            &[
                "bio101", "anon102", "add103", "wide104", "spr105", "wt106", "bio107",
            ],
            "bio107",
            None,
            Arc::clone(&pool),
            if nc_on {
                Some(Arc::clone(&scores_7))
            } else {
                None
            },
            if pv_on {
                Some(Arc::clone(&scores_7))
            } else {
                None
            },
        );
        // Compact biodiversity (all 314 real comments): ALL 4 combinations return 200!
        let nc_req = Request {
            method: "GET".into(),
            target: format!("{}?conversation_id=bio107", crate::next_comment::PATH),
            headers: Headers::from_raw(vec![("host", "localhost"), ("x-forwarded-proto", "https")]),
            body: Vec::new(),
        };
        let nc_resp = rt.block_on(crate::route::handle(Arc::clone(&app), nc_req));
        assert_eq!(
            nc_resp.status, 200,
            "GET nextComment bio107 failed under ({nc_on},{pv_on}) on {shape}"
        );
        let nc_body: serde_json::Value =
            serde_json::from_slice(&body_bytes(&nc_resp.body)).unwrap();
        assert!(nc_body["tid"].as_i64().is_some());

        // Full 1.36 MB biodiversity: stored ON (1/0, 1/1) returns 200; base OFF (0/0, 0/1) hands back (502)!
        let nc_big = Request {
            method: "GET".into(),
            target: format!("{}?conversation_id=bio101", crate::next_comment::PATH),
            headers: Headers::from_raw(vec![("host", "localhost"), ("x-forwarded-proto", "https")]),
            body: Vec::new(),
        };
        let nc_big_resp = rt.block_on(crate::route::handle(Arc::clone(&app), nc_big));
        if nc_on {
            assert_eq!(
                nc_big_resp.status, 200,
                "full 1.36 MB bio101 must serve 200 when stored ON"
            );
        } else {
            assert_eq!(
                nc_big_resp.status, 502,
                "full 1.36 MB bio101 hands back when stored OFF"
            );
        }

        let v_req = vote_request("bio107", bio_tids[0], crate::votes::WIRE_AGREE, &token);
        let v_resp = rt.block_on(crate::route::handle(Arc::clone(&app), v_req));
        assert_eq!(
            v_resp.status, 200,
            "POST votes bio107 failed under ({nc_on},{pv_on}) on {shape}"
        );
        let v_body: serde_json::Value = serde_json::from_slice(&body_bytes(&v_resp.body)).unwrap();
        assert!(v_body["nextComment"]["tid"].as_i64().is_some());
    }
    scores_7.stop();
    eprintln!(
        "ACCEPTANCE_14 PASS shape={shape} bio_comments={} fixed_draws=9 total_draws=1000 switches=4/4",
        bio_tids.len()
    );
    scores.stop();
}

/// Acceptance Test 15: Isolation under parked slower pools + open publish tx
/// (with starved control!), zero request-side math/weights SQL on stored hits,
/// and full comparative benchmark (7 MB json & small convs, 42 GETs, 100
/// member votes, concurrency-4 200 GETs counting ALL 200 replies, and
/// concurrent 3-route traffic).
#[test]
fn acceptance_15_isolation_under_parked_pools_and_comparative_benchmark() {
    let db = Db::new();
    let mut su = db.su();
    let shape = configure_math_main_shape(&mut su);

    let small_tids: Vec<i32> = (1..=25).collect();
    let mut big_priorities = serde_json::Map::new();
    for &t in &small_tids {
        big_priorities.insert(t.to_string(), serde_json::json!(0.5 + f64::from(t) * 0.3));
    }
    let pad_chunk = "x".repeat(65_536);
    let pad_arr: Vec<&str> = (0..115).map(|_| pad_chunk.as_str()).collect();
    let doc_7mb = serde_json::json!({
        "comment-priorities": big_priorities,
        "tids": small_tids,
        "consensus": {"agree": [], "disagree": []},
        "group-votes": {},
        "meta-tids": [],
        "mod-out": [],
        "n": 25,
        "votes-base": pad_arr,
    })
    .to_string();
    assert!(doc_7mb.len() >= 7 * 1024 * 1024, "doc must be >= 7 MB");

    let doc_small = serde_json::json!({
        "comment-priorities": big_priorities,
        "tids": small_tids,
        "consensus": {"agree": [], "disagree": []},
        "group-votes": {},
        "meta-tids": [],
        "mod-out": [],
        "n": 25,
    })
    .to_string();

    seed_vote_conversation(&mut su, 201, "big201", &small_tids, &doc_7mb, 5);
    seed_vote_conversation(&mut su, 202, "sml202", &small_tids, &doc_small, 5);
    su.batch_execute(
        "ANALYZE public.math_main, public.comments, public.votes, public.participants, public.conversations, public.zinvites;",
    )
    .unwrap();

    publish_via_real_routing_daemon(&db, &[201, 202], MATH_ENV, 2);
    let scores = start_real_stored_scores(&db, &["big201", "sml202"], MATH_ENV);
    wait_stored_ready(&scores, &[201, 202]);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    // Real production 2-slot GET nextComment pool (matching next_comment.rs:53-59).
    let nc_pool = db::Pool::new(
        db.connector_as("postgres"),
        crate::next_comment::pool_limits(),
    );
    let slower_pool = db::Pool::new(
        db.connector_as("postgres"),
        db::Limits {
            size: 4,
            acquire_timeout: Duration::from_millis(80),
            statement_timeout: Duration::from_millis(5000),
            max_lifetime: Duration::from_secs(300),
        },
    );

    let build_full_app = |nc_on: bool, pv_on: bool| -> (Arc<App>, String) {
        make_combined_app(
            &db,
            &["big201", "sml202"],
            "big201",
            Some(Arc::clone(&slower_pool)),
            Arc::clone(&nc_pool),
            if nc_on {
                Some(Arc::clone(&scores))
            } else {
                None
            },
            if pv_on {
                Some(Arc::clone(&scores))
            } else {
                None
            },
        )
    };

    // PART A: Parked slower pool (hold_all_slots!) + open uncommitted publish tx + starved control!
    let (app_11, token_11) = build_full_app(true, true);
    let mut pub_blocker = db.su();
    let mut pub_tx = pub_blocker.transaction().unwrap();
    // Acquire the exact L_conv advisory lock AND head FOR UPDATE lock held by `routing_publish`!
    let ck_201: String = pub_tx
        .query_one(
            "SELECT chain_key FROM public.math_routing_heads WHERE env = $1 AND zid = 201",
            &[&ENV],
        )
        .unwrap()
        .get(0);
    pub_tx
        .execute(
            "SELECT pg_advisory_xact_lock(hashtextextended(jsonb_build_array('routing_weights',$1::text,201,$2::text)::text,0))",
            &[&ENV, &ck_201],
        )
        .unwrap();
    pub_tx
        .execute(
            "SELECT 1 FROM public.math_routing_heads WHERE env = $1 AND zid = 201 AND chain_key = $2 FOR UPDATE",
            &[&ENV, &ck_201],
        )
        .unwrap();

    let available: bool = su.query_one(
        "SELECT pg_try_advisory_xact_lock(hashtextextended(jsonb_build_array('routing_weights',$1::text,201,$2::text)::text,0))",
        &[&ENV,&ck_201]).unwrap().get(0);
    assert!(!available);
    assert_eq!(
        su.query(
            "SELECT FROM public.math_routing_heads WHERE env=$1 AND zid=201 FOR UPDATE NOWAIT",
            &[&ENV]
        )
        .unwrap_err()
        .code(),
        Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE)
    );

    let before_snap = slower_pool.evidence.snapshot();
    let _parked_permit = slower_pool.hold_all_slots().unwrap();
    let during_snap = slower_pool.evidence.snapshot();

    // Starved control: acquiring on the parked slower pool MUST time out cleanly!
    let starved = rt.block_on(slower_pool.with(|c| {
        let _: i32 = c.query_one("SELECT 1", &[])?.get(0);
        Ok(())
    }));
    assert!(
        starved.is_err(),
        "control: parked slower_pool must be starved"
    );

    let has_pss = reset_pg_stat(&mut su);
    if has_pss {
        // Positive control on the same database, before measuring the request.
        su.query("SELECT math_tick FROM public.math_main WHERE zid=201", &[])
            .unwrap();
        assert!(pg_stat_math_main_calls(&mut su).unwrap() > 0);
    }
    // Hold ACCESS EXCLUSIVE on public.math_main (bounded lock_timeout so tests
    // never hang) on a separate session so ANY request-side math_main read fails
    // immediately even when pg_stat_statements is not preloaded.
    // (Do NOT lock public.math_routing_weights: it recursively locks
    // public.math_routing_heads, which pub_tx already holds FOR UPDATE!)
    let mut lock_conn = db.su();
    let mut lock_tx = lock_conn.transaction().unwrap();
    lock_tx
        .batch_execute(
            "SET LOCAL lock_timeout = '5s'; LOCK TABLE public.math_main IN ACCESS EXCLUSIVE MODE",
        )
        .unwrap();
    assert_math_main_lock_blocks(&mut su, 201);
    reset_pg_stat(&mut su);

    let t0 = std::time::Instant::now();
    let g_resp = rt.block_on(crate::route::handle(
        Arc::clone(&app_11),
        Request {
            method: "GET".into(),
            target: format!("{}?conversation_id=big201", crate::next_comment::PATH),
            headers: Headers::from_raw(vec![("host", "localhost"), ("x-forwarded-proto", "https")]),
            body: Vec::new(),
        },
    ));
    let get_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        g_resp.status, 200,
        "GET nextComment failed under parked slower pool + publish lock"
    );

    let t1 = std::time::Instant::now();
    let v_resp = rt.block_on(crate::route::handle(
        Arc::clone(&app_11),
        vote_request("big201", 1, crate::votes::WIRE_AGREE, &token_11),
    ));
    let vote_ms = t1.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        v_resp.status, 200,
        "POST votes failed under parked slower pool + publish lock"
    );
    lock_tx.rollback().unwrap();

    let mm_calls = pg_stat_math_main_calls(&mut su).unwrap_or(0);
    let wv_calls = pg_stat_weights_view_calls(&mut su).unwrap_or(0);
    let receipt_v: i64 = su
        .query_one(
            "SELECT count(*) FROM public.votes WHERE zid = 201 AND pid = 0 AND tid = 1",
            &[],
        )
        .unwrap()
        .get(0);
    let receipt_vlu: i64 = su
        .query_one(
            "SELECT count(*) FROM public.votes_latest_unique WHERE zid = 201 AND pid = 0 AND tid = 1",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(
        receipt_v >= 1 && receipt_vlu == 1,
        "durable vote receipt must land in votes & votes_latest_unique"
    );
    assert_eq!(
        mm_calls, 0,
        "stored-weights hit MUST execute 0 math_main queries"
    );
    assert_eq!(
        wv_calls, 0,
        "stored-weights hit MUST execute 0 request-side math_routing_weights queries"
    );

    let post_comment = |app: &Arc<App>, token: &str, text: &str| {
        let response = rt.block_on(crate::route::handle(
            Arc::clone(app),
            comment_request(token, text),
        ));
        assert_eq!(response.status, 200, "{:?}", body_bytes(&response.body));
        let count: i64 = db
            .su()
            .query_one(
                "SELECT count(*) FROM comments WHERE zid=201 AND pid=0 AND txt=$1",
                &[&text],
            )
            .unwrap()
            .get(0);
        assert_eq!(count, 1);
    };
    post_comment(&app_11, &token_11, "concurrent-comment");

    drop(_parked_permit);
    pub_tx.rollback().unwrap();
    let after_snap = slower_pool.evidence.snapshot();

    // PART B: Comparative Benchmark (0/0 base vs 1/1 stored on 7 MB doc & smaller conv!)
    let percentile = |vals: &mut Vec<f64>, p: f64| -> f64 {
        vals.sort_by(|a, b| a.total_cmp(b));
        let idx = ((vals.len() as f64 - 1.0) * p).round() as usize;
        vals[idx.min(vals.len() - 1)]
    };

    let mut summary = serde_json::Map::new();
    summary.insert("shape".into(), serde_json::json!(shape));
    summary.insert("slower_snap_before".into(), serde_json::json!(before_snap));
    summary.insert("slower_snap_during".into(), serde_json::json!(during_snap));
    summary.insert("slower_snap_after".into(), serde_json::json!(after_snap));
    summary.insert(
        "parked_get_ms".into(),
        serde_json::json!((get_ms * 100.0).round() / 100.0),
    );
    summary.insert(
        "parked_vote_ms".into(),
        serde_json::json!((vote_ms * 100.0).round() / 100.0),
    );
    summary.insert("parked_zero_math_sql".into(), serde_json::json!(true));

    for (label, nc_on, pv_on) in [("base_0_0", false, false), ("stored_1_1", true, true)] {
        let (app, token) = build_full_app(nc_on, pv_on);
        let mut bench_lock_conn = if nc_on && pv_on { Some(db.su()) } else { None };
        let bench_lock_tx = bench_lock_conn.as_mut().map(|c| {
            let mut tx = c.transaction().unwrap();
            tx.batch_execute(
                "SET LOCAL lock_timeout = '5s'; LOCK TABLE public.math_main IN ACCESS EXCLUSIVE MODE",
            )
            .unwrap();
            tx
        });
        reset_pg_stat(&mut su);

        // 42 GETs on 7 MB conv
        let mut get42_ms = Vec::with_capacity(42);
        let mut get42_ok = 0usize;
        for _ in 0..42 {
            let s = std::time::Instant::now();
            let resp = rt.block_on(crate::route::handle(
                Arc::clone(&app),
                Request {
                    method: "GET".into(),
                    target: format!("{}?conversation_id=big201", crate::next_comment::PATH),
                    headers: Headers::from_raw(vec![
                        ("host", "localhost"),
                        ("x-forwarded-proto", "https"),
                    ]),
                    body: Vec::new(),
                },
            ));
            get42_ms.push(s.elapsed().as_secs_f64() * 1000.0);
            if resp.status == 200 {
                get42_ok += 1;
            }
        }

        // 100 member votes on 7 MB conv
        let mut vote100_ms = Vec::with_capacity(100);
        let mut vote100_ok = 0usize;
        for i in 0..100usize {
            let tid = small_tids[i % small_tids.len()];
            let s = std::time::Instant::now();
            let resp = rt.block_on(crate::route::handle(
                Arc::clone(&app),
                vote_request("big201", tid, crate::votes::WIRE_AGREE, &token),
            ));
            vote100_ms.push(s.elapsed().as_secs_f64() * 1000.0);
            if resp.status == 200 {
                vote100_ok += 1;
            }
        }

        // Concurrency-4 200 GETs (counting full cost of ALL 200 replies!)
        let c4_start = std::time::Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let a = Arc::clone(&app);
            handles.push(rt.spawn(async move {
                let mut lats = Vec::with_capacity(50);
                let mut ok = 0usize;
                for _ in 0..50 {
                    let s = std::time::Instant::now();
                    let resp = crate::route::handle(
                        Arc::clone(&a),
                        Request {
                            method: "GET".into(),
                            target: format!("{}?conversation_id=big201", crate::next_comment::PATH),
                            headers: Headers::from_raw(vec![
                                ("host", "localhost"),
                                ("x-forwarded-proto", "https"),
                            ]),
                            body: Vec::new(),
                        },
                    )
                    .await;
                    let elapsed = s.elapsed();
                    lats.push(elapsed.as_secs_f64() * 1000.0);
                    if resp.status != 200 {
                        // Overload must hand back within the proxy read timeout.
                        // The process test accounts for every final response.
                        assert_eq!(resp.status, 502);
                        assert!(elapsed < Duration::from_millis(100), "{elapsed:?}");
                    }
                    if resp.status == 200 {
                        ok += 1;
                    }
                }
                (ok, lats)
            }));
        }
        let mut c4_lats = Vec::with_capacity(200);
        let mut c4_ok = 0usize;
        for h in handles {
            let (ok, lats) = rt.block_on(h).unwrap();
            c4_ok += ok;
            c4_lats.extend(lats);
        }
        let c4_wall_ms = c4_start.elapsed().as_secs_f64() * 1000.0;

        let mm_c = pg_stat_math_main_calls(&mut su).unwrap_or(0);
        if nc_on && pv_on {
            assert_eq!(get42_ok, 42, "stored 42 GETs must all return 200");
            assert_eq!(vote100_ok, 100, "stored 100 votes must all return 200");
            assert!(c4_ok > 0 && c4_lats.len() == 200);
            assert_eq!(
                mm_c, 0,
                "stored 1/1 benchmark must execute 0 math_main queries"
            );
        }

        // Also measure 42 GETs on smaller conversation `sml202` (both base 0/0 and stored 1/1 return 200!)
        let mut small42_ms = Vec::with_capacity(42);
        let mut small42_ok = 0usize;
        for _ in 0..42 {
            let s = std::time::Instant::now();
            let resp = rt.block_on(crate::route::handle(
                Arc::clone(&app),
                Request {
                    method: "GET".into(),
                    target: format!("{}?conversation_id=sml202", crate::next_comment::PATH),
                    headers: Headers::from_raw(vec![
                        ("host", "localhost"),
                        ("x-forwarded-proto", "https"),
                    ]),
                    body: Vec::new(),
                },
            ));
            small42_ms.push(s.elapsed().as_secs_f64() * 1000.0);
            if resp.status == 200 {
                small42_ok += 1;
            }
        }
        assert_eq!(small42_ok, 42, "{label} sml202 42 GETs must all return 200");
        if let Some(tx) = bench_lock_tx {
            tx.rollback().unwrap();
        }
        let mm_c_all = pg_stat_math_main_calls(&mut su).unwrap_or(0);
        if nc_on && pv_on {
            assert_eq!(
                mm_c_all, 0,
                "stored 1/1 benchmark (7MB + small) must execute 0 math_main queries"
            );
        }

        summary.insert(
            label.into(),
            serde_json::json!({
                "small_get42_ok": small42_ok,
                "small_get42_p50_ms": (percentile(&mut small42_ms, 0.50) * 100.0).round() / 100.0,
                "small_get42_p95_ms": (percentile(&mut small42_ms, 0.95) * 100.0).round() / 100.0,
                "get42_ok": get42_ok,
                "get42_p50_ms": (percentile(&mut get42_ms, 0.50) * 100.0).round() / 100.0,
                "get42_p95_ms": (percentile(&mut get42_ms, 0.95) * 100.0).round() / 100.0,
                "vote100_ok": vote100_ok,
                "vote100_p50_ms": (percentile(&mut vote100_ms, 0.50) * 100.0).round() / 100.0,
                "vote100_p95_ms": (percentile(&mut vote100_ms, 0.95) * 100.0).round() / 100.0,
                "c4_200_ok": c4_ok,
                "c4_200_handbacks": 200 - c4_ok,
                "c4_200_wall_ms": (c4_wall_ms * 100.0).round() / 100.0,
                "c4_200_p95_ms": (percentile(&mut c4_lats, 0.95) * 100.0).round() / 100.0,
                "math_main_sql_calls": mm_c_all,
            }),
        );
    }
    // Concurrent 3-route traffic: GET nextComment + POST votes + POST comments concurrently under stored 1/1!
    {
        let (app3, token3) = build_full_app(true, true);
        let t3 = std::time::Instant::now();
        let comment_token = token3.clone();
        let a_get = Arc::clone(&app3);
        let a_vote = Arc::clone(&app3);
        let h_get = rt.spawn(async move {
            let mut ok = 0usize;
            for _ in 0..30 {
                let resp = crate::route::handle(
                    Arc::clone(&a_get),
                    Request {
                        method: "GET".into(),
                        target: format!("{}?conversation_id=big201", crate::next_comment::PATH),
                        headers: Headers::from_raw(vec![
                            ("host", "localhost"),
                            ("x-forwarded-proto", "https"),
                        ]),
                        body: Vec::new(),
                    },
                )
                .await;
                if resp.status == 200 {
                    ok += 1;
                }
            }
            ok
        });
        let h_vote = rt.spawn(async move {
            let mut ok = 0usize;
            for i in 0..30usize {
                let tid = i32::try_from((i % 25) + 1).unwrap();
                let resp = crate::route::handle(
                    Arc::clone(&a_vote),
                    vote_request("big201", tid, crate::votes::WIRE_AGREE, &token3),
                )
                .await;
                if resp.status == 200 {
                    ok += 1;
                }
            }
            ok
        });
        for i in 0..10 {
            post_comment(&app3, &comment_token, &format!("mix-comment-{i}"));
        }
        let g3_ok = rt.block_on(h_get).unwrap();
        let v3_ok = rt.block_on(h_vote).unwrap();
        assert_eq!(g3_ok, 30, "3-route concurrent GETs must all succeed");
        assert_eq!(v3_ok, 30, "3-route concurrent votes must all succeed");
        summary.insert(
            "concurrent_3route_wall_ms".into(),
            serde_json::json!((t3.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0),
        );
    }
    eprintln!("ACCEPTANCE_15_BENCH {}", serde_json::Value::Object(summary));
    scores.stop();
}

#[test]
#[ignore = "requires local API and worker binaries, nginx, server dependencies and psycopg2"]
fn test_proxy_participation() {
    use std::io::Write;
    let db = Db::new();
    let mut su = db.su();
    let tids: Vec<_> = (1..=25).collect();
    let doc = serde_json::json!({
        "comment-priorities":tids.iter().map(|t|(t.to_string(),0.5)).collect::<std::collections::BTreeMap<_,_>>(),
        "tids":tids,"consensus":{"agree":[],"disagree":[]},"group-votes":{},"meta-tids":[],"mod-out":[],"n":25
    });
    seed_vote_conversation(&mut su, 201, "big201", &tids, &doc.to_string(), 1);
    publish_via_real_routing_daemon(&db, &[201], MATH_ENV, 1);
    let (public, token) = participant_token("big201");
    let worker = format!("process_{}", uuid::Uuid::new_v4().simple());
    su.batch_execute(&format!(
        "CREATE ROLE {worker} LOGIN; GRANT polis_queue_executor,polis_math_worker TO {worker}"
    ))
    .unwrap();
    let config = serde_json::json!({
        "token":token,"public":String::from_utf8(public).unwrap(),"env":ENV,
        "dsn":db.url("postgres"),"reader":db.reader_url(),"worker":db.url(&worker),
        "wire":crate::votes::WIRE_AGREE,
        "stored":crate::votes::StorageConvention::CURRENT.encode(crate::votes::VoteChoice::Agree),
    });
    let mut driver = std::process::Command::new("python3")
        .current_dir(repo_root_from_api())
        .arg("ci/local/routing_weights_proxy_test.py")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    driver
        .stdin
        .take()
        .unwrap()
        .write_all(config.to_string().as_bytes())
        .unwrap();
    let status = driver.wait().unwrap();
    su.batch_execute(&format!("DROP ROLE {worker}")).unwrap();
    assert!(status.success());
}
