//! Integration tests proving `POLIS_API_PARTICIPANT_READS=1` scopes both the
//! participant verifier and its Treevite revocation snapshot strictly to
//! `GET`/`HEAD /api/v3/comments`:
//! - `GET /api/v3/delphi/topicMap` never consults the participant verifier
//!   (no full moderator map for participant tokens, no 503 on stalled auth DB),
//! - `pca2`, `delphiTopicMap`, `version`, `delphiEntitlements`, and
//!   `delphiTopicReport` never receive new Treevite revocation 401s,
//! - plain `GET /api/v3/comments` keeps OIDC account routing unchanged from
//!   switch-off (`502` handback without DB work),
//! - `GET`/`HEAD /api/v3/comments` serves all eligible participant tokens,
//!   hands back ineligible ones, and enforces Treevite revocation both at
//!   entry and on late `502` handback after a mid-request refresh,
//! - independent writer revocation (`post_votes`, `post_comments`) stays intact
//!   with `POLIS_API_PARTICIPANT_READS` both off and on.
use super::*;
use crate::{
    delphi_topic_map::tests::{
        database_tests::{map_family, stored},
        migrated_database_tests::Migrated,
    },
    http::{Body, Headers, Outgoing, Request},
    votes::VoteChoice,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use openssl::rsa::Rsa;
use polis_queue_adapter::jobs::transport::Connector;
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

const CHILD_ENV: &str = "POLIS_API_COMMENT_ONLY_CHILD";
const PART_ISS: &str = "https://pol.is/";
const PART_AUD: &str = "participants";
const OIDC_ISS: &str = "https://idp.example.invalid/";
const OIDC_AUD: &str = "polis-api";

fn body_bytes(out: &Outgoing) -> Vec<u8> {
    match &out.body {
        Body::Empty => vec![],
        Body::Fixed(b) => b.clone(),
        Body::Chunked(chunks) => chunks.concat(),
    }
}

fn headers_keep_etag(out: &Outgoing) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = out
        .headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("date"))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    h.sort();
    h
}

fn etag_of(out: &Outgoing) -> Option<String> {
    out.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
        .map(|(_, v)| v.clone())
}

fn strip_etag(rec: &Value) -> Value {
    let mut cloned = rec.clone();
    if let Some(arr) = cloned.get_mut("headers").and_then(Value::as_array_mut) {
        arr.retain(|h| h[0] != json!("etag"));
    }
    cloned
}

fn get_req(method: &str, target: &str, auth: Option<&str>, extra: &[(&str, &str)]) -> Request {
    let mut hdrs = vec![("host", "localhost"), ("x-forwarded-proto", "https")];
    if let Some(a) = auth {
        hdrs.push(("authorization", a));
    }
    hdrs.extend_from_slice(extra);
    Request {
        method: method.into(),
        target: target.into(),
        headers: Headers::from_raw(hdrs),
        body: vec![],
    }
}

fn sign_rs256(key: &EncodingKey, kid: Option<&str>, claims: &Value) -> String {
    let mut h = Header::new(Algorithm::RS256);
    h.kid = kid.map(str::to_owned);
    format!("Bearer {}", encode(&h, claims, key).unwrap())
}

/// Three-comment map fixture (`polis-topic-map/1`): tid 0, 1 visible; tid 2 held back (banned).
fn three_comment_map_doc() -> Value {
    json!({
        "schema": "polis-topic-map/1",
        "title": "",
        "attribution": "",
        "run": {"jobId": "j", "topicModel": null, "createdAt": null},
        "bounds": [-1.0, 1.0, -1.0, 1.0],
        "pointRadius": 0.11,
        "levels": [{"level": 0, "topics": 1, "unclustered": 0, "cmapPalette": false}],
        "topics": [
            {
                "id": "0_0",
                "level": 0,
                "cluster": 0,
                "key": null,
                "name": "0_0: one topic",
                "count": 3,
                "x": 0.2,
                "y": 0.5,
                "weight": 1.316,
                "parent": null,
                "parentShare": null,
                "color": "#dd6a94",
                "labelColor": "#734252",
                "colorAll": "#dd6a94",
                "labelColorAll": "#734252"
            }
        ],
        "points": {
            "id": [0, 1, 2],
            "x": [0.1, 0.2, 0.3],
            "y": [0.4, 0.5, 0.6],
            "topic": [[0, 0, 0]],
            "text": []
        },
        "provenance": {"schema": "polis-topic-map.provenance/1"}
    })
}

fn seed_migrated_fixture(db: &Migrated) {
    let mut c = db.connect(&db.app);
    let banned_mod: i32 = 0 - 1;
    let store_vote = |choice: VoteChoice| -> i16 {
        i16::try_from(crate::votes::StorageConvention::CURRENT.encode(choice)).unwrap()
    };
    // Users:
    //   10: owner of convA (zid=1) & convOther (zid=2), site_id='site_a'
    //   11: non-owner site moderator on site_a
    //   12: wrong-site owner (site_id='site_b')
    //   13: null-site owner (site_id=NULL)
    //   21: ordinary anonymous participant on convA & convStrict
    //   22: ordinary standard participant + mapped OIDC subject
    //   23: participant on convOther
    //   24: participant with revoked Treevite session on convA (pid=3)
    //   99: site admin (ADMIN_UIDS=[99]), site_id='site_admin'
    c.batch_execute(
        "INSERT INTO public.users(uid, site_id) VALUES
           (10, 'site_a'),
           (11, 'site_a'),
           (12, 'site_b'),
           (13, ''),
           (21, 'site_other'),
           (22, 'site_other'),
           (23, 'site_other'),
           (24, 'site_other'),
           (99, 'site_admin');
         INSERT INTO public.oidc_user_mappings(uid, oidc_sub) VALUES
           (10, 'https://idp.example.invalid/|owner10'),
           (22, 'https://idp.example.invalid/|std22');
         INSERT INTO public.conversations(
           zid, owner, topic, strict_moderation, is_active,
           xid_required, use_xid_whitelist, treevite_enabled
         ) VALUES
           (1424, 10, 'convA',      false, true, false, false, false),
           (1425, 10, 'convOther',  false, true, false, false, false),
           (1426, 10, 'convStrict', true,  true, false, false, false),
           (1427, 10, 'convTv',     false, true, false, false, true),
           (1428, 13, 'convNull',   false, true, false, false, false);
         INSERT INTO public.zinvites(zid, zinvite) VALUES
           (1424, '2convA'),
           (1425, '2convOther'),
           (1426, '2convStrict'),
           (1427, '2convTv'),
           (1428, '2convNull');
         INSERT INTO public.reports(report_id, zid) VALUES
           ('r2convA', 1424),
           ('r2convNull', 1428);
         ALTER TABLE public.participants DISABLE TRIGGER USER;
         INSERT INTO public.participants(zid, pid, uid, nsli) VALUES
           (1424, 0, 10, 0),
           (1424, 1, 21, 0),
           (1424, 2, 22, 0),
           (1424, 3, 24, 0),
           (1425, 0, 10, 0),
           (1425, 1, 23, 0),
           (1425, 2, 11, 0),
           (1425, 3, 99, 0),
           (1425, 4, 12, 0),
           (1425, 5, 13, 0),
           (1426, 0, 10, 0),
           (1426, 1, 21, 0),
           (1427, 1, 21, 0),
           (1428, 0, 13, 0);
         ALTER TABLE public.participants ENABLE TRIGGER USER;
         INSERT INTO public.treevite_login_codes(
           zid, pid, login_code_hash, login_code_fingerprint, revoked
         ) VALUES (1424, 3, 'revoked_hash_fixture', 'revoked_fp_fixture', true);
         INSERT INTO public.math_main(zid, math_env, math_tick, data, last_vote_timestamp, caching_tick, modified)
         VALUES (1424, 'python', 1, '{\"n\":1,\"lastVoteTimestamp\":1000,\"comment-priorities\":{}}'::jsonb, 1000, 1, 1000);",
    )
    .unwrap();
    // Comments on convA (zid=1424): tid 0 approved, tid 1 pending, tid 2 banned
    // Comments on convStrict (zid=1426): tid 0 approved, tid 1 pending
    // Comments on convNull (zid=1428): tid 0 approved, tid 2 banned
    for (zid, tid, txt, m) in [
        (1424i32, 0i32, "visible-zero", 1i32),
        (1424, 1, "pending-one", 0),
        (1424, 2, "banned-two", banned_mod),
        (1426, 0, "strict-visible", 1),
        (1426, 1, "strict-pending", 0),
        (1428, 0, "null-visible", 1),
        (1428, 2, "null-banned", banned_mod),
    ] {
        c.execute(
            "INSERT INTO public.comments(
               zid, tid, pid, uid, txt, created, is_seed, is_meta, lang, active, velocity, mod
             ) VALUES($1, $2, 0, 10, $3, 1000 + $2, false, false, 'en', true, 1.0, $4)",
            &[&zid, &tid, &txt, &m],
        )
        .unwrap();
    }
    // Asymmetric vote tally on convA written strictly through StorageConvention::CURRENT
    // (2 Agree, 1 Disagree, 1 Pass -> total 4) so reversed signs always fail the assertion.
    for (pid, tid, choice) in [
        (0i32, 0i32, VoteChoice::Agree),
        (1, 0, VoteChoice::Agree),
        (2, 0, VoteChoice::Disagree),
        (3, 0, VoteChoice::Pass),
    ] {
        let v = store_vote(choice);
        c.execute(
            "INSERT INTO public.votes(zid, pid, tid, vote, weight_x_32767, high_priority, created)
             VALUES(1424, $1, $2, $3, 0, false, 1500)",
            &[&pid, &tid, &v],
        )
        .unwrap();
    }
    // Publish served topic map on zid=1424 (r2convA) using Migrated's real writer helper.
    let wire = map_family(1424, &stored(three_comment_map_doc().to_string()));
    db.writer_families(
        "delphi:all_comments",
        json!({"schema": "polis-delphi.config/1", "selection": "all_comments/1"}),
        &[("Delphi_TopicMapDocument", wire.as_str())],
    );
}

fn spawn_child(
    scenario: &str,
    db_url: &str,
    pub_pem: &str,
    priv_pem: &str,
    jwks_path: &Path,
    extra_env: &[(&str, &str)],
) -> String {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "comment_list_participant_reads_tests::comment_list_only_participant_reads_child_runner",
        "--nocapture",
        "--test-threads=1",
    ])
    .env_clear()
    .env(CHILD_ENV, scenario)
    .env("DATABASE_URL", db_url)
    .env("READ_ONLY_DATABASE_URL", db_url)
    .env("POLIS_API_COMMENTS_DATABASE_URL", db_url)
    .env("POLIS_API_DELPHI_TOPIC_MAP_DATABASE_URL", db_url)
    .env("POLIS_API_DELPHI_TOPIC_MAP_AUTH_DATABASE_URL", db_url)
    .env("POLIS_API_DELPHI_ENTITLEMENT_DATABASE_URL", db_url)
    .env("POLIS_API_DELPHI_TOPIC_REPORT_DATABASE_URL", db_url)
    .env("POLIS_API_REVOCATION_DATABASE_URL", db_url)
    .env("POLIS_API_POST_VOTES_DATABASE_URL", db_url)
    .env("POLIS_API_POST_COMMENTS_DATABASE_URL", db_url)
    .env("POLIS_API_DB_TRANSPORT", "loopback")
    .env("POLIS_API_LISTEN", "127.0.0.1:0")
    .env("MATH_ENV", "python")
    .env("NODE_ENV", "production")
    .env("DEV_MODE", "true")
    .env("TZ", "UTC")
    .env("ADMIN_UIDS", "[99]")
    .env("JWT_PUBLIC_KEY", pub_pem)
    .env("JWT_PRIVATE_KEY", priv_pem)
    .env("POLIS_JWT_ISSUER", PART_ISS)
    .env("POLIS_JWT_AUDIENCE", PART_AUD)
    .env("AUTH_ISSUER", OIDC_ISS)
    .env("AUTH_AUDIENCE", OIDC_AUD)
    .env("POLIS_API_READ_JWKS_FILE", jwks_path)
    .env("DELPHI_RESULT_BACKEND", "postgres")
    .env("DELPHI_RESULT_ENV", "test")
    .env(crate::delphi_topic_report::ENV, "shadow-test")
    .env("POLIS_API_COMMENT_READS", "1")
    .env("POLIS_API_DELPHI_TOPIC_MAP_READS", "1")
    .env("POLIS_API_VERSION_READS", "1")
    .env("POLIS_API_DELPHI_ENTITLEMENT_WRITES", "1")
    .env("POLIS_API_DELPHI_TOPIC_REPORT_READS", "1")
    .env(
        "RUST_API_ROUTES",
        "comments,pca2,delphiTopicMap,version,delphiEntitlements,delphiTopicReport",
    );
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "child scenario '{scenario}' failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
        .lines()
        .find_map(|l| l.strip_prefix("SCENARIO_JSON "))
        .unwrap_or_else(|| panic!("missing SCENARIO_JSON in {scenario}:\n{stdout}\n{stderr}"))
        .to_owned()
}

fn down_pool() -> Arc<db::Pool> {
    let mut down = postgres::Config::new();
    down.host("127.0.0.1")
        .port(1)
        .user("postgres")
        .dbname("absent")
        .connect_timeout(Duration::from_millis(50));
    db::Pool::new(
        Connector::Plain(Box::new(down)),
        crate::delphi_topic_map::auth_pool_limits(),
    )
}

#[test]
fn comment_list_only_participant_reads_child_runner() {
    let Ok(scenario) = std::env::var(CHILD_ENV) else {
        return;
    };
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_stack_size(16 * 1024 * 1024)
                .build()
                .unwrap();
            rt.block_on(Box::pin(run_child_scenario(scenario)));
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn run_child_scenario(scenario: String) {
    let Startup {
        mut app,
        owner,
        refresh_task,
        ..
    } = startup(None).await.unwrap();
    if let Some(task) = refresh_task {
        task.abort();
        let _ = task.await;
    }
    let part_priv = std::env::var("JWT_PRIVATE_KEY").unwrap();
    let part_key = EncodingKey::from_rsa_pem(part_priv.as_bytes()).unwrap();
    let oidc_priv = std::env::var("TEST_OIDC_PRIVATE_KEY").unwrap();
    let oidc_key = EncodingKey::from_rsa_pem(oidc_priv.as_bytes()).unwrap();
    let other_rsa = Rsa::generate(2048).unwrap();
    let other_key = EncodingKey::from_rsa_pem(&other_rsa.private_key_to_pem().unwrap()).unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;

    let tok_anon = sign_rs256(
        &part_key,
        None,
        &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
    );
    let tok_anon_strict = sign_rs256(
        &part_key,
        None,
        &json!({"uid":21,"pid":1,"conversation_id":"2convStrict","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
    );
    let tok_anon_tv = sign_rs256(
        &part_key,
        None,
        &json!({"uid":21,"pid":1,"conversation_id":"2convTv","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
    );
    let tok_std_nonmod = sign_rs256(
        &part_key,
        None,
        &json!({"uid":22,"pid":2,"conversation_id":"2convA","sub":"user:https://idp.example.invalid/|std22","oidc_sub":"https://idp.example.invalid/|std22","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_owner_same = sign_rs256(
        &part_key,
        None,
        &json!({"uid":10,"pid":0,"conversation_id":"2convA","sub":"user:https://idp.example.invalid/|owner10","oidc_sub":"https://idp.example.invalid/|owner10","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_owner_other = sign_rs256(
        &part_key,
        None,
        &json!({"uid":10,"pid":0,"conversation_id":"2convOther","sub":"user:https://idp.example.invalid/|owner10","oidc_sub":"https://idp.example.invalid/|owner10","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_sitemod_other = sign_rs256(
        &part_key,
        None,
        &json!({"uid":11,"pid":2,"conversation_id":"2convOther","sub":"user:https://idp.example.invalid/|sitemod11","oidc_sub":"https://idp.example.invalid/|sitemod11","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_admin_other = sign_rs256(
        &part_key,
        None,
        &json!({"uid":99,"pid":3,"conversation_id":"2convOther","sub":"user:https://idp.example.invalid/|admin99","oidc_sub":"https://idp.example.invalid/|admin99","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_wrongsite_other = sign_rs256(
        &part_key,
        None,
        &json!({"uid":12,"pid":4,"conversation_id":"2convOther","sub":"user:https://idp.example.invalid/|wrong12","oidc_sub":"https://idp.example.invalid/|wrong12","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_nullsite_other = sign_rs256(
        &part_key,
        None,
        &json!({"uid":13,"pid":5,"conversation_id":"2convOther","sub":"user:https://idp.example.invalid/|null13","oidc_sub":"https://idp.example.invalid/|null13","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"standard_user_participant":true}),
    );
    let tok_other_conv = sign_rs256(
        &part_key,
        None,
        &json!({"uid":23,"pid":1,"conversation_id":"2convOther","sub":"anon:23","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
    );
    let tok_revoked = sign_rs256(
        &part_key,
        None,
        &json!({"uid":24,"pid":3,"conversation_id":"2convA","sub":"anon:24","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
    );
    let tok_oidc_owner = sign_rs256(
        &oidc_key,
        Some("oidc-k1"),
        &json!({"sub":"https://idp.example.invalid/|owner10","email":"owner10@example.invalid","iss":OIDC_ISS,"aud":OIDC_AUD,"iat":now-10,"exp":now+3600}),
    );
    let tok_oidc_mapped = sign_rs256(
        &oidc_key,
        Some("oidc-k1"),
        &json!({"sub":"https://idp.example.invalid/|std22","email":"std22@example.invalid","iss":OIDC_ISS,"aud":OIDC_AUD,"iat":now-10,"exp":now+3600}),
    );
    let tok_oidc_unmapped = sign_rs256(
        &oidc_key,
        Some("oidc-k1"),
        &json!({"sub":"https://idp.example.invalid/|unmapped999","email":"new999@example.invalid","iss":OIDC_ISS,"aud":OIDC_AUD,"iat":now-10,"exp":now+3600}),
    );

    let tok_expired = sign_rs256(
        &part_key,
        None,
        &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-600,"exp":now-60,"anonymous_participant":true}),
    );

    let record = |out: &Outgoing| {
        json!({
            "status": out.status,
            "headers": headers_keep_etag(out),
            "body": String::from_utf8_lossy(&body_bytes(out)).into_owned(),
        })
    };

    let result = match scenario.as_str() {
        "matrix" => {
            // Verify /health shape and switch scoping
            let health_out = health(&app).await;
            let health_json: Value = serde_json::from_slice(&body_bytes(&health_out)).unwrap();
            assert!(
                app.participant_verifier.is_none(),
                "main startup must leave shared participant_verifier unset"
            );

            // 1. Topic map: participant tokens must NEVER touch auth_db or unlock full map
            let auth_pool = app.delphi_topic_map_auth_db.as_ref().unwrap().clone();
            let auth_before = auth_pool.evidence.snapshot();
            let mut map_cases = serde_json::Map::new();
            for (name, tok) in [
                ("anon", None),
                ("participant_anon", Some(tok_anon.as_str())),
                ("owner_same_conv", Some(tok_owner_same.as_str())),
                ("owner_other_conv", Some(tok_owner_other.as_str())),
                ("sitemod_other_conv", Some(tok_sitemod_other.as_str())),
                ("admin_other_conv", Some(tok_admin_other.as_str())),
                ("wrongsite_other_conv", Some(tok_wrongsite_other.as_str())),
                ("nullsite_other_conv", Some(tok_nullsite_other.as_str())),
                ("revoked_participant", Some(tok_revoked.as_str())),
            ] {
                let out = dispatch(
                    app.clone(),
                    owner.clone(),
                    get_req(
                        "GET",
                        "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                        tok,
                        &[],
                    ),
                )
                .await;
                map_cases.insert(name.into(), record(&out));
            }
            let auth_after_part = auth_pool.evidence.snapshot();
            assert_eq!(
                auth_after_part, auth_before,
                "participant tokens on topicMap must never touch delphi_topic_map_auth_db"
            );
            // OIDC account moderator on topicMap remains unchanged
            let oidc_map_out = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                    Some(&tok_oidc_owner),
                    &[],
                ),
            )
            .await;
            map_cases.insert("oidc_owner".into(), record(&oidc_map_out));

            // 2. Full 9-caller matrix (including expired & withdrawn) across ALL 5 other live main
            //    routes, keeping ETags and revalidating every process-keyed topicMap ETag with 304!
            let caller_matrix: [(&str, Option<&str>); 9] = [
                ("none", None),
                ("anon", Some(tok_anon.as_str())),
                ("std", Some(tok_std_nonmod.as_str())),
                ("owner", Some(tok_owner_same.as_str())),
                ("other", Some(tok_other_conv.as_str())),
                ("sitemod_other", Some(tok_sitemod_other.as_str())),
                ("owner_other", Some(tok_owner_other.as_str())),
                ("expired", Some(tok_expired.as_str())),
                ("withdrawn", Some(tok_revoked.as_str())),
            ];
            let mut other_routes_matrix = serde_json::Map::new();
            for (route_name, target) in [
                ("pca2", "/api/v3/math/pca2?conversation_id=2convA"),
                (
                    "delphiTopicMap",
                    "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                ),
                ("version", "/api/v3/version"),
                (
                    "delphiEntitlements",
                    "/api/v3/delphi/entitlements?caller=me",
                ),
                (
                    "delphiTopicReport",
                    "/api/v3/delphi/topicReport?report_id=r2convA",
                ),
            ] {
                let mut per_caller = serde_json::Map::new();
                for (cname, ctok) in caller_matrix {
                    let out = dispatch(
                        app.clone(),
                        owner.clone(),
                        get_req("GET", target, ctok, &[]),
                    )
                    .await;
                    let mut entry = record(&out);
                    if let Some(tag) = etag_of(&out) {
                        let reval = dispatch(
                            app.clone(),
                            owner.clone(),
                            get_req("GET", target, ctok, &[("if-none-match", tag.as_str())]),
                        )
                        .await;
                        entry["revalidated_status"] = json!(reval.status);
                    }
                    per_caller.insert(cname.into(), entry);
                }
                other_routes_matrix.insert(route_name.into(), Value::Object(per_caller));
            }

            // 3. Comment list: revoked token at entry (GET, HEAD, other conv, moderation=true, bad query)
            let mut revoked_comments = serde_json::Map::new();
            for (name, method, target) in [
                (
                    "get_plain",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                ),
                (
                    "head_plain",
                    "HEAD",
                    "/api/v3/comments?conversation_id=2convA",
                ),
                (
                    "get_other_conv",
                    "GET",
                    "/api/v3/comments?conversation_id=2convOther",
                ),
                (
                    "get_moderation",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true",
                ),
                (
                    "get_moderation_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0",
                ),
                (
                    "get_bad_query",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&pid=1",
                ),
            ] {
                let out = dispatch(
                    app.clone(),
                    owner.clone(),
                    get_req(method, target, Some(&tok_revoked), &[]),
                )
                .await;
                revoked_comments.insert(name.into(), record(&out));
            }

            // 4. Comment list: plain OIDC routing (must hand back 502 with 0 DB work!) + moderation OIDC
            let c_pool = app.comments_db.as_ref().unwrap().clone();
            let cc_pool = app.comments_count_db.as_ref().unwrap().clone();
            let before_oidc = [c_pool.evidence.snapshot(), cc_pool.evidence.snapshot()];
            let oidc_plain_mapped = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(&tok_oidc_mapped),
                    &[],
                ),
            )
            .await;
            let oidc_plain_unmapped = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(&tok_oidc_unmapped),
                    &[],
                ),
            )
            .await;
            let after_oidc = [c_pool.evidence.snapshot(), cc_pool.evidence.snapshot()];
            assert_eq!(
                after_oidc, before_oidc,
                "plain comment list OIDC handback must not touch comment pools"
            );
            let oidc_mod_mapped = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true",
                    Some(&tok_oidc_owner),
                    &[],
                ),
            )
            .await;

            // 5. Comment list: full participant token matrix (including mod_gt=0
            //    unpaginated, paginated, explicit mod precedence, and conditional 304 checks).
            let tok_future_nbf = sign_rs256(
                &part_key,
                None,
                &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"nbf":now+300,"exp":now+3600,"anonymous_participant":true}),
            );
            let tok_wrong_iss = sign_rs256(
                &part_key,
                None,
                &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":"https://other.invalid/","aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
            );
            let tok_wrong_aud = sign_rs256(
                &part_key,
                None,
                &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":"wrong-aud","iat":now-10,"exp":now+3600,"anonymous_participant":true}),
            );
            let tok_wrong_sig = sign_rs256(
                &other_key,
                None,
                &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
            );
            let tok_bad_pid = sign_rs256(
                &part_key,
                None,
                &json!({"uid":21,"pid":999,"conversation_id":"2convA","sub":"anon:21","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"anonymous_participant":true}),
            );
            let tok_xid = sign_rs256(
                &part_key,
                None,
                &json!({"uid":21,"pid":1,"conversation_id":"2convA","sub":"xid:ext1","xid":"ext1","iss":PART_ISS,"aud":PART_AUD,"iat":now-10,"exp":now+3600,"xid_participant":true}),
            );
            let mut comment_cases = serde_json::Map::new();
            let mut comment_conditionals = serde_json::Map::new();
            for (name, method, target, tok, extra) in [
                (
                    "anon_plain",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    None,
                    &[][..],
                ),
                (
                    "tok_anon_plain",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_anon_voting_patterns",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&include_voting_patterns=true",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_anon_mod_nonmod",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_true",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_voting_patterns",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&include_voting_patterns=true",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "anon_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0",
                    None,
                    &[],
                ),
                (
                    "tok_anon_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "tok_anon_mod_gt_zero_paginated",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0&limit=2&offset=0",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_gt_zero_paginated",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod_gt=0&limit=2&offset=0",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "tok_anon_mod_overrides_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod=0&mod_gt=0",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_overrides_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod=0&mod_gt=0",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "tok_anon_mod_banned_overrides_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod=-1&mod_gt=0",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_owner_mod_banned_overrides_mod_gt_zero",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&moderation=true&mod=-1&mod_gt=0",
                    Some(tok_owner_same.as_str()),
                    &[],
                ),
                (
                    "tok_std_plain",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_std_nonmod.as_str()),
                    &[],
                ),
                (
                    "tok_anon_strict",
                    "GET",
                    "/api/v3/comments?conversation_id=2convStrict",
                    Some(tok_anon_strict.as_str()),
                    &[],
                ),
                (
                    "tok_anon_tids",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&tids=0,1",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_anon_paginated",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA&limit=1&offset=0",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_anon_head",
                    "HEAD",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_anon.as_str()),
                    &[],
                ),
                (
                    "tok_anon_cookie",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_anon.as_str()),
                    &[("cookie", "_ga=GA1.2.12345")],
                ),
                (
                    "other_conv",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_other_conv.as_str()),
                    &[],
                ),
                (
                    "expired",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_expired.as_str()),
                    &[],
                ),
                (
                    "future_nbf",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_future_nbf.as_str()),
                    &[],
                ),
                (
                    "wrong_iss",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_wrong_iss.as_str()),
                    &[],
                ),
                (
                    "wrong_aud",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_wrong_aud.as_str()),
                    &[],
                ),
                (
                    "wrong_sig",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_wrong_sig.as_str()),
                    &[],
                ),
                (
                    "malformed",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some("Bearer not-a-jwt"),
                    &[],
                ),
                (
                    "basic_auth",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some("Basic dGVzdDp0ZXN0"),
                    &[],
                ),
                (
                    "xid_token",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_xid.as_str()),
                    &[],
                ),
                (
                    "bad_pid",
                    "GET",
                    "/api/v3/comments?conversation_id=2convA",
                    Some(tok_bad_pid.as_str()),
                    &[],
                ),
                (
                    "treevite_conv",
                    "GET",
                    "/api/v3/comments?conversation_id=2convTv",
                    Some(tok_anon_tv.as_str()),
                    &[],
                ),
            ] {
                let out = dispatch(
                    app.clone(),
                    owner.clone(),
                    get_req(method, target, tok, extra),
                )
                .await;
                if matches!(
                    name,
                    "tok_anon_plain" | "tok_anon_head" | "tok_owner_mod_gt_zero"
                ) && out.status == 200
                    && let Some(tag) = etag_of(&out)
                {
                    let mut cond_extra = extra.to_vec();
                    cond_extra.push(("if-none-match", tag.as_str()));
                    let reval = dispatch(
                        app.clone(),
                        owner.clone(),
                        get_req(method, target, tok, &cond_extra),
                    )
                    .await;
                    comment_conditionals.insert(name.into(), record(&reval));
                }
                comment_cases.insert(name.into(), record(&out));
            }

            // 6. Late handback revocation test (snapshot refreshes right before 502 returns!)
            let late_handback = if let Some(refresh) = app.revocations.clone() {
                let db_url = std::env::var("DATABASE_URL").unwrap();
                let loaded = tokio::task::spawn_blocking(move || {
                    let mut c = postgres::Client::connect(&db_url, postgres::NoTls).unwrap();
                    polis_auth::revocation::Snapshot::load(&mut c).unwrap()
                })
                .await
                .unwrap();
                assert!(loaded.contains(1424, 3));
                refresh
                    .snapshot
                    .replace(polis_auth::revocation::Snapshot::default());
                let replacement = Arc::new(Mutex::new(Some(loaded)));
                let snap = refresh.snapshot.clone();
                let publish = {
                    let (snap, replacement) = (snap.clone(), replacement.clone());
                    move |status: u16, _reason: Option<&'static str>| {
                        assert_eq!(status, 502, "inner serve must have produced 502 handback");
                        if let Some(loaded) = replacement.lock().unwrap().take() {
                            snap.replace(loaded);
                        }
                    }
                };
                // Revoked token requesting OTHER conversation: entry sees empty snapshot,
                // comments::handle returns 502 (conversation scope mismatch), AFTER_SERVE
                // publishes the revoked snapshot, and revoked_rewrite turns 502 -> terminal 401!
                let out_comments_late = crate::route::AFTER_SERVE
                    .scope(
                        Box::new(publish),
                        route::handle(
                            app.clone(),
                            get_req(
                                "GET",
                                "/api/v3/comments?conversation_id=2convOther",
                                Some(&tok_revoked),
                                &[],
                            ),
                        ),
                    )
                    .await;
                // Same late-handback path on a non-comment route (e.g., disabled nextComment 502):
                // comment_participant_verifier must NOT rewrite it to 401!
                let out_other_late = route::handle(
                    app.clone(),
                    get_req(
                        "GET",
                        "/api/v3/nextComment?conversation_id=2convA",
                        Some(&tok_revoked),
                        &[],
                    ),
                )
                .await;
                json!({
                    "comments_late": record(&out_comments_late),
                    "other_route_late": record(&out_other_late),
                })
            } else {
                json!(null)
            };

            // 7. Stalled delphi_topic_map_auth_db on the EXACT SAME down endpoint for BOTH off and on
            Arc::get_mut(&mut app).unwrap().delphi_topic_map_auth_db = Some(down_pool());
            let stall_part = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                    Some(&tok_owner_same),
                    &[],
                ),
            )
            .await;
            let stall_oidc = dispatch(
                app.clone(),
                owner.clone(),
                get_req(
                    "GET",
                    "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                    Some(&tok_oidc_owner),
                    &[],
                ),
            )
            .await;

            json!({
                "health": health_json,
                "map_cases": map_cases,
                "other_routes_matrix": other_routes_matrix,
                "revoked_comments": revoked_comments,
                "oidc_plain_mapped": record(&oidc_plain_mapped),
                "oidc_plain_unmapped": record(&oidc_plain_unmapped),
                "oidc_mod_mapped": record(&oidc_mod_mapped),
                "comment_cases": comment_cases,
                "comment_conditionals": comment_conditionals,
                "late_handback": late_handback,
                "stall_part": record(&stall_part),
                "stall_oidc": record(&stall_oidc),
            })
        }
        "public_map" => {
            // After all comments are visible (no held-back comment), the topic
            // map carries a stable public ETag identical across =0 and =1.
            let caller_matrix: [(&str, Option<&str>); 9] = [
                ("none", None),
                ("anon", Some(tok_anon.as_str())),
                ("std", Some(tok_std_nonmod.as_str())),
                ("owner", Some(tok_owner_same.as_str())),
                ("other", Some(tok_other_conv.as_str())),
                ("sitemod_other", Some(tok_sitemod_other.as_str())),
                ("owner_other", Some(tok_owner_other.as_str())),
                ("expired", Some(tok_expired.as_str())),
                ("withdrawn", Some(tok_revoked.as_str())),
            ];
            let mut per_caller = serde_json::Map::new();
            for (cname, ctok) in caller_matrix {
                let out = dispatch(
                    app.clone(),
                    owner.clone(),
                    get_req(
                        "GET",
                        "/api/v3/delphi/topicMap?report_id=r2convA&selection=all_comments",
                        ctok,
                        &[],
                    ),
                )
                .await;
                per_caller.insert(cname.into(), record(&out));
            }
            Value::Object(per_caller)
        }
        "writers" => {
            // Independent writer revocation must remain active whether
            // POLIS_API_PARTICIPANT_READS is 0 or 1.
            assert!(app.post_votes.is_some());
            assert!(app.post_comments.is_some());
            assert!(app.revocations.is_some());
            let vote_req = Request {
                method: "POST".into(),
                target: crate::post_votes::PATH.into(),
                headers: Headers::from_raw([
                    ("host", "localhost"),
                    ("x-forwarded-proto", "https"),
                    ("authorization", tok_revoked.as_str()),
                    ("content-type", "application/json"),
                ]),
                body: format!(
                    r#"{{"conversation_id":"2convA","tid":0,"vote":{}}}"#,
                    VoteChoice::Agree.wire()
                )
                .into_bytes(),
            };
            let cmt_req = Request {
                method: "POST".into(),
                target: crate::post_comments::PATH.into(),
                headers: Headers::from_raw([
                    ("host", "localhost"),
                    ("x-forwarded-proto", "https"),
                    ("authorization", tok_revoked.as_str()),
                    ("content-type", "application/json"),
                ]),
                body: br#"{"conversation_id":"2convA","txt":"hello"}"#.to_vec(),
            };
            let out_vote = route::handle(app.clone(), vote_req).await;
            let out_cmt = route::handle(app.clone(), cmt_req).await;
            json!({
                "post_votes_revoked": record(&out_vote),
                "post_comments_revoked": record(&out_cmt),
            })
        }
        other => panic!("unknown child scenario {other}"),
    };
    println!("SCENARIO_JSON {}", serde_json::to_string(&result).unwrap());
}

#[test]
fn participant_reads_switch_affects_comment_list_only() {
    let db = Migrated::new();
    seed_migrated_fixture(&db);
    let db_url = db.url(&db.app);

    let part_rsa = Rsa::generate(2048).unwrap();
    let part_pub = String::from_utf8(part_rsa.public_key_to_pem().unwrap()).unwrap();
    let part_priv = String::from_utf8(part_rsa.private_key_to_pem().unwrap()).unwrap();
    let oidc_rsa = Rsa::generate(2048).unwrap();
    let oidc_priv = String::from_utf8(oidc_rsa.private_key_to_pem().unwrap()).unwrap();

    let dir = std::env::temp_dir().join(format!("polis-comment-only-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let jwks_path = dir.join("oidc-jwks.json");
    std::fs::write(
        &jwks_path,
        serde_json::to_vec(&json!({
            "keys": [{
                "kty": "RSA",
                "kid": "oidc-k1",
                "use": "sig",
                "alg": "RS256",
                "n": URL_SAFE_NO_PAD.encode(oidc_rsa.n().to_vec()),
                "e": URL_SAFE_NO_PAD.encode(oidc_rsa.e().to_vec())
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let off: Value = serde_json::from_str(&spawn_child(
        "matrix",
        &db_url,
        &part_pub,
        &part_priv,
        &jwks_path,
        &[
            ("POLIS_API_PARTICIPANT_READS", "0"),
            ("TEST_OIDC_PRIVATE_KEY", &oidc_priv),
        ],
    ))
    .unwrap();
    let on: Value = serde_json::from_str(&spawn_child(
        "matrix",
        &db_url,
        &part_pub,
        &part_priv,
        &jwks_path,
        &[
            ("POLIS_API_PARTICIPANT_READS", "1"),
            ("TEST_OIDC_PRIVATE_KEY", &oidc_priv),
        ],
    ))
    .unwrap();

    // 1. /health verification
    assert_eq!(off["health"]["participantKeysLoaded"], json!(true));
    assert_eq!(on["health"]["participantKeysLoaded"], json!(true));
    assert_eq!(
        off["health"]["participantPublicKeyFingerprint"],
        on["health"]["participantPublicKeyFingerprint"]
    );
    assert!(
        on["health"]["participantPublicKeyFingerprint"]
            .as_str()
            .is_some_and(|s| s.len() == 64)
    );
    let switches_on: Vec<&str> = on["health"]["routing"]["enabledSwitches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(switches_on.contains(&"POLIS_API_PARTICIPANT_READS"));
    let switches_off: Vec<&str> = off["health"]["routing"]["enabledSwitches"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(!switches_off.contains(&"POLIS_API_PARTICIPANT_READS"));
    assert_eq!(off["health"]["treeviteRevocations"]["loaded"], json!(false));
    assert_eq!(on["health"]["treeviteRevocations"]["loaded"], json!(true));
    assert_eq!(on["health"]["treeviteRevocations"]["revoked"], json!(1));

    // 2. Topic map: EVERY participant token case (owner same/other conv, site mod,
    //    site admin, wrong-site, null-site, anon, revoked) must stay stripped reader
    //    map byte-for-byte identical between =0 and =1.
    for name in [
        "anon",
        "participant_anon",
        "owner_same_conv",
        "owner_other_conv",
        "sitemod_other_conv",
        "admin_other_conv",
        "wrongsite_other_conv",
        "nullsite_other_conv",
        "revoked_participant",
    ] {
        assert_eq!(
            strip_etag(&on["map_cases"][name]),
            strip_etag(&off["map_cases"][name]),
            "topicMap case '{name}' differed with POLIS_API_PARTICIPANT_READS=1"
        );
        assert_eq!(on["map_cases"][name]["status"], json!(200), "{name}");
        let doc: Value =
            serde_json::from_str(on["map_cases"][name]["body"].as_str().unwrap()).unwrap();
        assert_eq!(
            doc["points"]["id"][2],
            Value::Null,
            "{name} leaked banned id"
        );
        assert_eq!(doc["points"]["moderatedOut"], json!(1), "{name}");
        assert_eq!(doc["topics"][0]["count"], json!(2), "{name}");
        assert_eq!(doc["topics"][0]["name"], json!("Topic 0"), "{name}");
        let hdrs = on["map_cases"][name]["headers"].as_array().unwrap();
        assert!(
            !hdrs
                .iter()
                .any(|h| h[0] == "cache-control"
                    && h[1].as_str().is_some_and(|v| v.contains("private"))),
            "{name} must keep public reader Cache-Control"
        );
    }
    // OIDC account owner STILL gets full moderator map identically on =0 and =1!
    assert_eq!(
        strip_etag(&on["map_cases"]["oidc_owner"]),
        strip_etag(&off["map_cases"]["oidc_owner"])
    );
    assert_eq!(on["map_cases"]["oidc_owner"]["status"], json!(200));
    let mod_doc: Value =
        serde_json::from_str(on["map_cases"]["oidc_owner"]["body"].as_str().unwrap()).unwrap();
    assert_eq!(mod_doc["points"]["id"][2], json!(2));
    assert_eq!(mod_doc["topics"][0]["count"], json!(3));

    // 3. Stalled delphi_topic_map_auth_db on the SAME down endpoint:
    //    participant token -> 200 reader map (NO 503!) on both =0 and =1;
    //    OIDC account token -> 503 Retry-After: 1 identically on both =0 and =1.
    assert_eq!(
        strip_etag(&on["stall_part"]),
        strip_etag(&off["stall_part"])
    );
    assert_eq!(on["stall_part"]["status"], json!(200));
    assert_eq!(on["stall_part"]["body"], off["map_cases"]["anon"]["body"]);
    assert_eq!(on["stall_oidc"], off["stall_oidc"]);
    assert_eq!(on["stall_oidc"]["status"], json!(503));
    assert!(
        on["stall_oidc"]["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h[0] == "retry-after" && h[1] == "1")
    );
    assert!(
        on["stall_oidc"]["body"]
            .as_str()
            .unwrap()
            .contains("polis_err_topic_map_busy")
    );

    // 4. Full 9-caller matrix (including expired & withdrawn) across ALL 5 other
    //    live main routes: exact headers INCLUDING ETag on pca2, version,
    //    delphiEntitlements, delphiTopicReport; private ETag 304 revalidation on
    //    the issuing process for delphiTopicMap (with held-back comment).
    let callers = [
        "none",
        "anon",
        "std",
        "owner",
        "other",
        "sitemod_other",
        "owner_other",
        "expired",
        "withdrawn",
    ];
    for (route_name, expected_status, private_etag) in [
        ("pca2", 200, false),
        ("delphiTopicMap", 200, true),
        ("version", 200, false),
        ("delphiEntitlements", 401, false),
        ("delphiTopicReport", 200, false),
    ] {
        for cname in callers {
            let r_off = &off["other_routes_matrix"][route_name][cname];
            let r_on = &on["other_routes_matrix"][route_name][cname];
            assert_eq!(
                r_on["status"],
                json!(expected_status),
                "{route_name}/{cname}"
            );
            assert!(
                !r_on["body"]
                    .as_str()
                    .unwrap()
                    .contains("polis_err_treevite_session_revoked"),
                "{route_name}/{cname} must not emit Treevite revocation error"
            );
            if private_etag {
                assert_eq!(
                    strip_etag(r_on),
                    strip_etag(r_off),
                    "{route_name}/{cname} body or non-ETag header differed"
                );
                assert_eq!(
                    r_off["revalidated_status"],
                    json!(304),
                    "{route_name}/{cname} off private ETag must revalidate 304"
                );
                assert_eq!(
                    r_on["revalidated_status"],
                    json!(304),
                    "{route_name}/{cname} on private ETag must revalidate 304"
                );
            } else {
                assert_eq!(
                    r_on, r_off,
                    "{route_name}/{cname} full response (including ETag) differed"
                );
            }
        }
    }

    // 5. GET/HEAD /api/v3/comments enforces Treevite revocation at entry (including
    //    moderation=true&mod_gt=0!) AND on late handback!
    for case in [
        "get_plain",
        "head_plain",
        "get_other_conv",
        "get_moderation",
        "get_moderation_mod_gt_zero",
        "get_bad_query",
    ] {
        assert_eq!(
            off["revoked_comments"][case]["status"],
            json!(502),
            "{case} off"
        );
        assert_eq!(
            on["revoked_comments"][case]["status"],
            json!(401),
            "{case} on"
        );
        if case != "head_plain" {
            assert!(
                on["revoked_comments"][case]["body"]
                    .as_str()
                    .unwrap()
                    .contains("polis_err_treevite_session_revoked"),
                "{case} on body"
            );
        }
    }
    assert_eq!(
        on["late_handback"]["comments_late"]["status"],
        json!(401),
        "late refresh must rewrite 502 handback on comments to terminal 401"
    );
    assert!(
        on["late_handback"]["comments_late"]["body"]
            .as_str()
            .unwrap()
            .contains("polis_err_treevite_session_revoked")
    );
    assert_eq!(
        on["late_handback"]["other_route_late"]["status"],
        json!(502),
        "late refresh on non-comment route must not use comment_participant_verifier"
    );

    // 6. Plain GET /api/v3/comments OIDC account routing stays 502 on both =0 and =1;
    //    moderation=true OIDC account stays 200 identically on both =0 and =1.
    assert_eq!(off["oidc_plain_mapped"]["status"], json!(502));
    assert_eq!(on["oidc_plain_mapped"]["status"], json!(502));
    assert_eq!(off["oidc_plain_unmapped"]["status"], json!(502));
    assert_eq!(on["oidc_plain_unmapped"]["status"], json!(502));
    assert_eq!(on["oidc_mod_mapped"], off["oidc_mod_mapped"]);
    assert_eq!(on["oidc_mod_mapped"]["status"], json!(200));

    // 7. Comment list participant token matrix: full body, headers, ETag, and 304 assertions
    assert_eq!(
        off["comment_cases"]["anon_plain"],
        on["comment_cases"]["anon_plain"]
    );
    assert_eq!(on["comment_cases"]["anon_plain"]["status"], json!(200));
    assert_eq!(
        off["comment_cases"]["anon_mod_gt_zero"], on["comment_cases"]["anon_mod_gt_zero"],
        "anonymous moderation=true&mod_gt=0 must stay unchanged between =0 and =1"
    );
    for served in [
        "tok_anon_plain",
        "tok_anon_voting_patterns",
        "tok_anon_mod_nonmod",
        "tok_owner_mod_true",
        "tok_owner_mod_voting_patterns",
        "tok_anon_mod_gt_zero",
        "tok_owner_mod_gt_zero",
        "tok_anon_mod_gt_zero_paginated",
        "tok_owner_mod_gt_zero_paginated",
        "tok_anon_mod_overrides_mod_gt_zero",
        "tok_owner_mod_overrides_mod_gt_zero",
        "tok_anon_mod_banned_overrides_mod_gt_zero",
        "tok_owner_mod_banned_overrides_mod_gt_zero",
        "tok_std_plain",
        "tok_anon_strict",
        "tok_anon_tids",
        "tok_anon_paginated",
        "tok_anon_head",
        "tok_anon_cookie",
    ] {
        assert_eq!(
            off["comment_cases"][served]["status"],
            json!(502),
            "{served} off"
        );
        assert_eq!(
            on["comment_cases"][served]["status"],
            json!(200),
            "{served} on"
        );
        let hdrs = on["comment_cases"][served]["headers"].as_array().unwrap();
        assert!(
            hdrs.iter().any(|h| h[0] == "content-type"
                && h[1]
                    .as_str()
                    .is_some_and(|v| v.starts_with("application/json"))),
            "{served} missing json content-type"
        );
        assert!(hdrs.iter().any(|h| h[0] == "etag"), "{served} missing etag");
    }
    // Plain participant lists match anonymous plain list byte-for-byte (including ETag!).
    for same_as_anon in [
        "tok_anon_plain",
        "tok_anon_voting_patterns",
        "tok_std_plain",
        "tok_anon_tids",
        "tok_anon_cookie",
    ] {
        assert_eq!(
            on["comment_cases"][same_as_anon], on["comment_cases"]["anon_plain"],
            "{same_as_anon} must match anonymous plain list in full headers and body"
        );
    }
    // `dispatch` returns the pre-wire Outgoing (the HTTP writer omits the body
    // on HEAD); its headers (including ETag and Content-Length) must match GET.
    assert_eq!(
        on["comment_cases"]["tok_anon_head"]["headers"],
        on["comment_cases"]["anon_plain"]["headers"],
        "HEAD headers (including ETag & Content-Length) must match GET"
    );
    let tids_of = |body_str: &str| -> Vec<i64> {
        let v: Value = serde_json::from_str(body_str).unwrap();
        v.as_array()
            .unwrap()
            .iter()
            .map(|row| row["tid"].as_i64().unwrap())
            .collect()
    };
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_anon_strict"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![0]
    );
    let paged: Value = serde_json::from_str(
        on["comment_cases"]["tok_anon_paginated"]["body"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(paged["comments"].as_array().unwrap().len(), 1);
    assert_eq!(paged["comments"][0]["tid"], json!(0));
    assert_eq!(
        paged["pagination"],
        json!({"limit": 1, "offset": 0, "total": 2, "hasMore": true})
    );

    // Regression assertions: moderation=true&mod_gt=0 for both callers
    // (ordinary participant & owner), unpaginated AND paginated, plus explicit mod precedence!
    let zero_anon_raw = on["comment_cases"]["tok_anon_mod_gt_zero"]["body"]
        .as_str()
        .unwrap();
    let zero_anon: Value = serde_json::from_str(zero_anon_raw).unwrap();
    assert_eq!(tids_of(zero_anon_raw), vec![0]);
    assert!(zero_anon[0].get("mod").is_none());
    assert!(zero_anon[0].get("conversation_id").is_none());
    assert_eq!(zero_anon[0]["txt"], json!("visible-zero"));

    let zero_owner_raw = on["comment_cases"]["tok_owner_mod_gt_zero"]["body"]
        .as_str()
        .unwrap();
    let zero_owner: Value = serde_json::from_str(zero_owner_raw).unwrap();
    assert_eq!(tids_of(zero_owner_raw), vec![0]);
    assert_eq!(zero_owner[0]["mod"], json!(1));
    assert_eq!(zero_owner[0]["active"], json!(true));
    assert_eq!(zero_owner[0]["conversation_id"], json!("2convA"));
    assert_eq!(zero_owner[0]["txt"], json!("visible-zero"));

    for (label, is_mod) in [
        ("tok_anon_mod_gt_zero_paginated", false),
        ("tok_owner_mod_gt_zero_paginated", true),
    ] {
        let pdoc: Value =
            serde_json::from_str(on["comment_cases"][label]["body"].as_str().unwrap()).unwrap();
        assert_eq!(
            pdoc["pagination"],
            json!({"limit": 2, "offset": 0, "total": 1, "hasMore": false}),
            "{label} pagination"
        );
        let rows = pdoc["comments"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{label} must return only tid 0");
        assert_eq!(rows[0]["tid"], json!(0), "{label}");
        assert_eq!(rows[0]["txt"], json!("visible-zero"), "{label}");
        assert_eq!(rows[0].get("mod").is_some(), is_mod, "{label}");
    }
    // Explicit mod takes precedence over mod_gt=0.
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_anon_mod_overrides_mod_gt_zero"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![1]
    );
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_owner_mod_overrides_mod_gt_zero"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![1]
    );
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_anon_mod_banned_overrides_mod_gt_zero"]["body"]
                .as_str()
                .unwrap()
        ),
        Vec::<i64>::new()
    );
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_owner_mod_banned_overrides_mod_gt_zero"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![2]
    );

    // Conditional If-None-Match 304 revalidation on GET, HEAD, and mod_gt=0.
    for cond_name in ["tok_anon_plain", "tok_anon_head", "tok_owner_mod_gt_zero"] {
        assert_eq!(
            on["comment_conditionals"][cond_name]["status"],
            json!(304),
            "{cond_name} conditional 304"
        );
        assert_eq!(
            on["comment_conditionals"][cond_name]["body"],
            json!(""),
            "{cond_name} 304 empty body"
        );
    }

    // Asymmetric vote tally assertion (2 Agree, 1 Disagree, 1 Pass -> total 4):
    // fails immediately if storage signs are flipped!
    let vp: Value = serde_json::from_str(
        on["comment_cases"]["tok_owner_mod_voting_patterns"]["body"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let tid0 = vp
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["tid"] == json!(0))
        .unwrap();
    assert_eq!(tid0["agree_count"], json!(2));
    assert_eq!(tid0["disagree_count"], json!(1));
    assert_eq!(tid0["pass_count"], json!(1));
    assert_eq!(tid0["count"], json!(4));

    // Owner moderator on moderation=true sees all 3 tids; non-mod sees only visible tids [0, 1]
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_owner_mod_true"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![0, 1, 2]
    );
    assert_eq!(
        tids_of(
            on["comment_cases"]["tok_anon_mod_nonmod"]["body"]
                .as_str()
                .unwrap()
        ),
        vec![0, 1]
    );

    for handed in [
        "other_conv",
        "expired",
        "future_nbf",
        "wrong_iss",
        "wrong_aud",
        "wrong_sig",
        "malformed",
        "basic_auth",
        "xid_token",
        "bad_pid",
        "treevite_conv",
    ] {
        assert_eq!(
            off["comment_cases"][handed]["status"],
            json!(502),
            "{handed} off"
        );
        assert_eq!(
            on["comment_cases"][handed]["status"],
            json!(502),
            "{handed} on"
        );
    }

    // 7b. Public topic map (no held-back comments): stable ETag & full headers match 9/9 byte-for-byte!
    {
        let mut c = db.connect(&db.app);
        c.execute(
            "UPDATE public.comments SET mod = 1 WHERE zid = 1424 AND tid = 2",
            &[],
        )
        .unwrap();
    }
    let pub_off: Value = serde_json::from_str(&spawn_child(
        "public_map",
        &db_url,
        &part_pub,
        &part_priv,
        &jwks_path,
        &[
            ("POLIS_API_PARTICIPANT_READS", "0"),
            ("TEST_OIDC_PRIVATE_KEY", &oidc_priv),
        ],
    ))
    .unwrap();
    let pub_on: Value = serde_json::from_str(&spawn_child(
        "public_map",
        &db_url,
        &part_pub,
        &part_priv,
        &jwks_path,
        &[
            ("POLIS_API_PARTICIPANT_READS", "1"),
            ("TEST_OIDC_PRIVATE_KEY", &oidc_priv),
        ],
    ))
    .unwrap();
    for cname in callers {
        assert_eq!(
            pub_on[cname], pub_off[cname],
            "public topicMap (including stable ETag) differed for caller '{cname}'"
        );
        assert_eq!(pub_on[cname]["status"], json!(200), "{cname}");
        assert!(
            pub_on[cname]["headers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|h| h[0] == "etag"),
            "{cname} missing stable public etag"
        );
    }

    // 8. Independent writer revocation (post_votes + post_comments) stays active for BOTH =0 and =1
    for sw in ["0", "1"] {
        let w: Value = serde_json::from_str(&spawn_child(
            "writers",
            &db_url,
            &part_pub,
            &part_priv,
            &jwks_path,
            &[
                ("POLIS_API_PARTICIPANT_READS", sw),
                ("POLIS_API_POST_VOTES", "1"),
                ("POLIS_API_POST_COMMENTS", "1"),
                ("TOPICAL_COMMENT_RATIO", "0"),
                ("SHOULD_USE_TRANSLATION_API", "false"),
                ("TEST_OIDC_PRIVATE_KEY", &oidc_priv),
            ],
        ))
        .unwrap();
        assert_eq!(w["post_votes_revoked"]["status"], json!(401), "sw={sw}");
        assert!(
            w["post_votes_revoked"]["body"]
                .as_str()
                .unwrap()
                .contains("polis_err_treevite_session_revoked"),
            "sw={sw}"
        );
        assert_eq!(w["post_comments_revoked"]["status"], json!(401), "sw={sw}");
        assert!(
            w["post_comments_revoked"]["body"]
                .as_str()
                .unwrap()
                .contains("polis_err_treevite_session_revoked"),
            "sw={sw}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
