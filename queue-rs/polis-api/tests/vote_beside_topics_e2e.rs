//! End-to-end deciding test through real nginx, real compiled `polis-api`,
//! real Node `server`, real PostgreSQL 17, and a local DynamoDB topic responder
//! at `TOPICAL_COMMENT_RATIO=1` (and `SHOULD_USE_TRANSLATION_API=false`):
//!
//! Run the fixture in `vote_beside_topics_e2e.md` from the repository root.
//!
//! 1. Listed member WITH saved `topic_agenda_selections` row + eligible topic
//!    comment remaining -> Node alone writes (1 stored vote), Rust `served` stays
//!    unchanged, reply carries Node's topical shape (`tid`/`txt`, no `remaining`/`total`/`randomN`).
//! 2. Listed member WITHOUT row -> Rust alone writes (1 stored vote, `served` +1),
//!    Node writes 0, reply carries Rust's priority shape (`remaining`/`total` + `followOn`).
//! 3. Rust-only `topic_agenda_selections` read failure (revoking SELECT from Rust's
//!    dedicated login after startup while Node keeps full rights) under concurrent
//!    `POST /api/v3/votes`, `POST /api/v3/comments`, and `GET /api/v3/nextComment`
//!    -> prompt Node fallback, unchanged bounds, exactly 1 stored vote per request.
//! 4. First-insert parity-limit race: pause Rust after negative admission read
//!    (row lock with `POLIS_API_POST_VOTES_WAIT=1`), insert member's first agenda
//!    row, release lock -> Rust returns priority shape where Node on the same
//!    post-insert state returns the topical shape.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/votes.rs"]
mod votes;
use votes::{StorageConvention, VoteChoice};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::{
    env,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn env_req(key: &str) -> String {
    env::var(key).unwrap_or_else(|_| panic!("missing required env var {key}"))
}

fn mint(key: &EncodingKey, uid: i32, pid: u32, code: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    encode(
        &Header::new(Algorithm::RS256),
        &json!({
            "uid": uid,
            "pid": pid,
            "conversation_id": code,
            "sub": format!("anon:{uid}"),
            "iss": "e2e-issuer",
            "aud": "e2e-audience",
            "exp": now + 3600,
            "iat": now,
            "anonymous_participant": true,
        }),
        key,
    )
    .unwrap()
}

/// Minimal local DynamoDB JSON responder for `getNextTopicalComment`:
/// maps `(zid=1, topic_key="topic-alpha")` -> `(layer=0, cluster=0)` -> `tid=2`.
fn start_local_dynamo(port: u16, stop: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = vec![0u8; 16384];
            let mut total = 0usize;
            while total < buf.len() {
                match stream.read(&mut buf[total..]) {
                    Ok(0) => break,
                    Ok(n) => {
                        total += n;
                        let s = String::from_utf8_lossy(&buf[..total]);
                        if let Some(hdr_end) = s.find("\r\n\r\n") {
                            let cl: usize = s[..hdr_end]
                                .lines()
                                .find_map(|l| {
                                    let (k, v) = l.split_once(':')?;
                                    k.eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse().ok())?
                                })
                                .unwrap_or(0);
                            if total >= hdr_end + 4 + cl {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let req = String::from_utf8_lossy(&buf[..total]);
            let body = if req.contains("Delphi_CommentClustersLLMTopicNames") {
                r#"{"Items":[{"conversation_id":{"S":"1"},"topic_key":{"S":"topic-alpha"},"layer_id":{"S":"0"},"cluster_id":{"S":"0"}}]}"#
            } else if req.contains("Delphi_CommentHierarchicalClusterAssignments") {
                r#"{"Items":[{"conversation_id":{"S":"1"},"comment_id":{"N":"2"},"layer0_cluster_id":{"N":"0"}}]}"#
            } else {
                r#"{"Items":[]}"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-amz-json-1.0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    })
}

async fn rust_health(client: &reqwest::Client, rust_url: &str) -> Value {
    client
        .get(format!("{rust_url}/health"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .map(|s| serde_json::from_str(&s).unwrap())
        .unwrap()
}

async fn cast_vote(
    client: &reqwest::Client,
    base_url: &str,
    tok: &str,
    tid: i32,
    choice: VoteChoice,
) -> (u16, Value) {
    let body = json!({
        "conversation_id": "2topicdemo",
        "tid": tid,
        "vote": choice.wire(),
        "agid": 1,
        "pid": "mypid",
    })
    .to_string();
    let resp = client
        .post(format!("{base_url}/api/v3/votes"))
        .header("Content-Type", "application/json")
        .header("X-Forwarded-Proto", "https")
        .header("Authorization", format!("Bearer {tok}"))
        .body(body)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let txt = resp.text().await.unwrap();
    let val: Value = serde_json::from_str(&txt)
        .unwrap_or_else(|e| panic!("non-JSON status={status} body={txt}: {e}"));
    (status, val)
}

#[test]
#[ignore = "requires live nginx + compiled polis-api + Node + Postgres stack (E2E_* env)"]
fn vote_writer_beside_topical_selection_end_to_end() {
    let nginx_url = env_req("E2E_NGINX_URL");
    let node_url = env_req("E2E_NODE_URL");
    let rust_url = env_req("E2E_RUST_URL");
    let db_url = env_req("E2E_DB_URL");
    let rust_role = env_req("E2E_RUST_ROLE");
    let dynamo_port: u16 = env_req("E2E_DYNAMO_PORT").parse().unwrap();
    let priv_pem = std::fs::read(env_req("E2E_JWT_PRIVATE_PEM")).unwrap();
    let key = EncodingKey::from_rsa_pem(&priv_pem).unwrap();

    let stop_dynamo = Arc::new(AtomicBool::new(false));
    let dynamo_handle = start_local_dynamo(dynamo_port, stop_dynamo.clone());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let tok_agenda = mint(&key, 10, 0, "2topicdemo");
    let tok_plain = mint(&key, 11, 1, "2topicdemo");
    let tok_race = mint(&key, 12, 2, "2topicdemo");

    let h0 = rt.block_on(rust_health(&http, &rust_url));
    assert_eq!(h0["postVotes"]["enabled"], true, "{h0}");
    assert_eq!(h0["postVotes"]["handBackTopicSelections"], true, "{h0}");
    assert_eq!(h0["postVotes"]["startupCheck"], "passed", "{h0}");
    let served0 = h0["postVotes"]["served"].as_u64().unwrap();

    // 1. Listed member WITH saved topic_agenda_selections row -> Node alone writes & returns topical shape!
    let (st_a, body_a) = rt.block_on(cast_vote(
        &http,
        &nginx_url,
        &tok_agenda,
        0,
        VoteChoice::Pass,
    ));
    assert_eq!(st_a, 200, "{body_a}");
    assert!(
        body_a.get("followOn").is_none(),
        "agenda vote must be answered by Node, not Rust: {body_a}"
    );
    let nc_a = &body_a["nextComment"];
    assert_eq!(
        nc_a["tid"], 2,
        "Node must draw eligible topic comment tid=2: {body_a}"
    );
    assert_eq!(nc_a["txt"], "Topic alpha statement", "{body_a}");
    assert!(
        nc_a.get("remaining").is_none()
            && nc_a.get("total").is_none()
            && nc_a.get("randomN").is_none(),
        "Node topical shape must omit priority counts: {nc_a}"
    );
    let h1 = rt.block_on(rust_health(&http, &rust_url));
    assert_eq!(
        h1["postVotes"]["served"].as_u64().unwrap(),
        served0,
        "Rust must NOT write for member with topic selections"
    );
    assert!(
        h1["postVotes"]["handedBack"].as_u64().unwrap() >= 1,
        "agenda vote must increment handedBack: {h1}"
    );

    // 2. Listed member WITHOUT topic_agenda_selections row -> Rust alone writes & returns priority counts!
    let (st_p, body_p) = rt.block_on(cast_vote(
        &http,
        &nginx_url,
        &tok_plain,
        0,
        VoteChoice::Pass,
    ));
    assert_eq!(st_p, 200, "{body_p}");
    assert!(
        body_p.get("followOn").is_some(),
        "plain vote must be written by Rust: {body_p}"
    );
    let nc_p = &body_p["nextComment"];
    assert!(
        nc_p.get("remaining").is_some()
            && nc_p.get("total").is_some()
            && nc_p.get("randomN").is_some(),
        "Rust priority shape must carry counts: {nc_p}"
    );
    let h2 = rt.block_on(rust_health(&http, &rust_url));
    assert_eq!(
        h2["postVotes"]["served"].as_u64().unwrap(),
        served0 + 1,
        "Rust served must increment by 1"
    );

    let mut admin = Client::connect(&db_url, NoTls).unwrap();
    let voters: Vec<i32> = admin
        .query(
            "SELECT pid FROM votes WHERE zid=1 AND tid=0 ORDER BY pid",
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(voters, [0, 1]);
    assert_eq!(body_p["vote"]["replayed"], false);

    // 3. Rust-only agenda read failure under concurrent votes, comments, and GET /nextComment!
    admin
        .batch_execute(&format!(
            "REVOKE SELECT ON topic_agenda_selections FROM {rust_role};"
        ))
        .unwrap();
    let served_before_outage = h2["postVotes"]["served"].as_u64().unwrap();
    let outage_start = Instant::now();
    rt.block_on(async {
        let mut tasks = Vec::new();
        for tid in 3..=8 {
            let http = http.clone();
            let url = nginx_url.clone();
            let tok = tok_plain.clone();
            tasks.push(tokio::spawn(async move {
                let (st, body) = cast_vote(&http, &url, &tok, tid, VoteChoice::Pass).await;
                assert_eq!(st, 200, "vote fallback tid={tid}: {body}");
                assert!(
                    body.get("followOn").is_none(),
                    "failed Rust read must fall back to Node for tid={tid}: {body}"
                );
            }));
        }
        for idx in 0..2 {
            let http = http.clone();
            let url = nginx_url.clone();
            let tok = tok_plain.clone();
            tasks.push(tokio::spawn(async move {
                let resp = http
                    .post(format!("{url}/api/v3/comments"))
                    .header("Content-Type", "application/json")
                    .header("X-Forwarded-Proto", "https")
                    .header("Authorization", format!("Bearer {tok}"))
                    .body(
                        json!({
                            "conversation_id": "2topicdemo",
                            "txt": format!("Concurrent comment {idx}"),
                            "vote": VoteChoice::Pass.wire(),
                            "agid": 1,
                            "pid": "mypid",
                        })
                        .to_string(),
                    )
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status().as_u16(),
                    200,
                    "concurrent POST /comments failed"
                );
            }));
        }
        for _ in 0..4 {
            let http = http.clone();
            let url = nginx_url.clone();
            let tok = tok_plain.clone();
            tasks.push(tokio::spawn(async move {
                let resp = http
                    .get(format!(
                        "{url}/api/v3/nextComment?conversation_id=2topicdemo"
                    ))
                    .header("X-Forwarded-Proto", "https")
                    .header("Authorization", format!("Bearer {tok}"))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status().as_u16(),
                    200,
                    "concurrent GET /nextComment failed"
                );
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
    });
    assert!(
        outage_start.elapsed() < Duration::from_secs(5),
        "concurrent fallback exceeded bound: {:?}",
        outage_start.elapsed()
    );
    let h3 = rt.block_on(rust_health(&http, &rust_url));
    assert_eq!(
        h3["postVotes"]["served"].as_u64().unwrap(),
        served_before_outage,
        "Rust must write 0 votes while its agenda SELECT fails"
    );
    let distinct_outage: Vec<(i32, i64)> = admin
        .query(
            "SELECT tid, count(*) FROM votes WHERE zid=1 AND pid=1 AND tid BETWEEN 3 AND 8 GROUP BY tid ORDER BY tid",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        distinct_outage,
        vec![(3, 1), (4, 1), (5, 1), (6, 1), (7, 1), (8, 1)],
        "exactly 1 stored vote per distinct fallback request"
    );

    // Restore Rust's SELECT right on topic_agenda_selections (zid, pid).
    admin
        .batch_execute(&format!(
            "GRANT SELECT (zid, pid) ON topic_agenda_selections TO {rust_role};"
        ))
        .unwrap();

    // 4. First-insert race demonstration:
    // Seed pid_race's initial vote on tid=0 (via Rust, no agenda row yet).
    let (st_r0, body_r0) =
        rt.block_on(cast_vote(&http, &nginx_url, &tok_race, 0, VoteChoice::Pass));
    assert_eq!(st_r0, 200, "{body_r0}");
    assert!(body_r0.get("followOn").is_some(), "{body_r0}");

    assert_eq!(body_r0["vote"]["replayed"], false);
    let history = |db: &mut Client| {
        db.query(
            "SELECT vote::int4 FROM votes WHERE zid=1 AND pid=2 AND tid=0 ORDER BY created",
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| StorageConvention::CURRENT.decode(row.get(0)).unwrap())
        .collect::<Vec<_>>()
    };
    assert_eq!(history(&mut admin), [VoteChoice::Pass]);

    // Hold FOR UPDATE on pid_race's votes_latest_unique row for tid=0 so Rust passes
    // admission (sees no agenda row), dispatches to writer pool, and pauses on the lock.
    let mut locker = Client::connect(&db_url, NoTls).unwrap();
    locker
        .batch_execute(
            "BEGIN; SELECT 1 FROM votes_latest_unique WHERE zid=1 AND pid=2 AND tid=0 FOR UPDATE;",
        )
        .unwrap();

    let race_http = http.clone();
    let race_nginx = nginx_url.clone();
    let race_tok = tok_race.clone();
    let race_join = thread::spawn(move || {
        let rt2 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt2.block_on(cast_vote(
            &race_http,
            &race_nginx,
            &race_tok,
            0,
            VoteChoice::Agree,
        ))
    });

    // Wait until Rust's writer connection is actively waiting on the row lock.
    let wait_start = Instant::now();
    let mut observed_wait = false;
    while wait_start.elapsed() < Duration::from_secs(4) {
        let waiting: i64 = admin
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name='polis-api-post-votes/1' AND wait_event_type='Lock'",
                &[],
            )
            .unwrap()
            .get(0);
        if waiting > 0 {
            observed_wait = true;
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        observed_wait,
        "expected Rust writer to pause on votes_latest_unique lock after negative admission"
    );

    // Insert pid_race's FIRST topic_agenda_selections row mid-vote, then release the lock!
    admin
        .batch_execute(
            "INSERT INTO topic_agenda_selections(zid, pid, archetypal_selections) VALUES (1, 2, '[{\"topic_key\":\"topic-alpha\"}]'::jsonb);",
        )
        .unwrap();
    locker.batch_execute("COMMIT;").unwrap();

    let (st_race, body_race) = race_join.join().unwrap();
    assert_eq!(st_race, 200, "{body_race}");
    assert!(
        body_race.get("followOn").is_some()
            && body_race["nextComment"].get("remaining").is_some()
            && body_race["nextComment"].get("total").is_some()
            && body_race["nextComment"].get("randomN").is_some(),
        "mid-vote first agenda insert exposes exact known parity limit (Rust returns priority counts): {body_race}"
    );
    assert_eq!(body_race["vote"]["replayed"], false);
    assert_eq!(history(&mut admin), [VoteChoice::Pass, VoteChoice::Agree]);
    // This separate comparison POST appends its own history row.
    let (st_node_cmp, body_node_cmp) =
        rt.block_on(cast_vote(&http, &node_url, &tok_race, 0, VoteChoice::Agree));
    assert_eq!(st_node_cmp, 200, "{body_node_cmp}");
    assert_eq!(body_node_cmp["nextComment"]["tid"], 2, "{body_node_cmp}");
    assert!(
        body_node_cmp["nextComment"].get("remaining").is_none()
            && body_node_cmp["nextComment"].get("total").is_none()
            && body_node_cmp["nextComment"].get("randomN").is_none(),
        "Node on same post-insert state returns topical shape: {body_node_cmp}"
    );
    assert_eq!(
        history(&mut admin),
        [VoteChoice::Pass, VoteChoice::Agree, VoteChoice::Agree]
    );
    // And pid_race's very next vote through nginx now hands back to Node (topical shape)!
    let (st_after, body_after) =
        rt.block_on(cast_vote(&http, &nginx_url, &tok_race, 1, VoteChoice::Pass));
    assert_eq!(st_after, 200, "{body_after}");
    assert!(body_after.get("followOn").is_none(), "{body_after}");
    assert_eq!(body_after["nextComment"]["tid"], 2, "{body_after}");

    println!(
        "E2E_DECIDING_TEST_OK: agenda->Node(topical), plain->Rust(counts), rust-only-outage->6 vote fallbacks, 2 comments, 4 reads, first-insert-race->verified"
    );
    stop_dynamo.store(true, Ordering::Relaxed);
    let _ = dynamo_handle.join();
}
