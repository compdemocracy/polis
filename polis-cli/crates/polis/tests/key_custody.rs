//! `polis delphi key add | list | revoke` against a local fixture site. A
//! model key is never an argument and never printed; a site without a sealing
//! key reads nothing; the routes are not live anywhere yet, so list and revoke
//! exit 8 on a site that has no such route. With the provider-fixture feature
//! (tests only), the same listener stands in for the provider, and the sealed
//! envelope the CLI sends is opened with a test RSA key pair made here. Every
//! key, token, account and host is made up.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Stdio},
};

const TOKEN: &str = "fixture-token-k381";
// The shape of a model key, never a key.
const FAKE: &str = "sk-fixture-not-a-real-key-0000000000000000-wxyz";
const PATH: &str = "/api/v3/delphi/narrative/keys";
const ID: &str = "0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a04";

struct Out {
    exit: i32,
    stdout: String,
    stderr: String,
}

fn run(dir: &Path, args: &[&str], stdin: &str, env: &[(&str, &str)]) -> Out {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_polis"));
    for (key, _) in std::env::vars() {
        if key.starts_with("POLIS_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("POLIS_CONFIG_DIR", dir)
        .env("POLIS_TOKEN_LOCAL", TOKEN)
        .env("POLIS_KEYCHAIN", "off")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    // The CLI may exit before reading standard input; a closed pipe is fine.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    let out = Out {
        exit: o.status.code().unwrap(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    };
    for text in [&out.stdout, &out.stderr] {
        assert!(!text.contains(FAKE), "the model key was printed: {text}");
        assert!(
            !text.contains(TOKEN),
            "the sign-in token was printed: {text}"
        );
    }
    out
}

fn profile(dir: &Path, listener: &TcpListener, sealing: Option<Value>) {
    let mut p = json!({"default":"local","sites":{"local":format!("http://{}",listener.local_addr().unwrap())}});
    if let Some(s) = sealing {
        p["sealing"] = json!({ "local": s });
    }
    std::fs::write(dir.join("profiles.json"), p.to_string()).unwrap();
}

type Reply = Box<dyn FnOnce(&str) -> (u16, String) + Send>;

fn json_reply(status: u16, body: Value) -> Reply {
    Box::new(move |_| (status, body.to_string()))
}

/// Serve one reply per connection, in order; return every request and the
/// listener, so a test can show no further connection was made.
fn server(
    listener: TcpListener,
    replies: Vec<Reply>,
) -> std::thread::JoinHandle<(Vec<String>, TcpListener)> {
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let start = std::time::Instant::now();
            let mut socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if start.elapsed().as_secs() >= 20 {
                            return (requests, listener);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 8192];
            loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|x| x == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| {
                            l.strip_prefix("content-length: ")
                                .and_then(|s| s.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let request = String::from_utf8(bytes).unwrap();
            let (status, body) = reply(&request);
            let kind = if body.starts_with('<') {
                "text/html; charset=utf-8"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 {status} Fixture\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            requests.push(request);
        }
        (requests, listener)
    })
}

fn no_more_connections(listener: &TcpListener) {
    match listener.accept() {
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Ok(_) => panic!("the CLI made a request it should not have"),
        Err(e) => panic!("{e}"),
    }
}

/// What Node answers for a path it has no route for.
fn node_not_found() -> Reply {
    Box::new(|_| (404, format!("<!DOCTYPE html><pre>Cannot GET {PATH}</pre>")))
}

fn body_of(request: &str) -> Value {
    let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    }
}

fn json_out(out: &Out) -> Value {
    serde_json::from_str(&out.stdout).unwrap_or_else(|_| panic!("{} {}", out.stdout, out.stderr))
}

#[test]
fn the_key_is_never_an_argument() {
    let t = tempfile::tempdir().unwrap();
    for json in [false, true] {
        for args in [
            vec!["delphi", "key", "add", FAKE],
            vec![
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                "20",
                FAKE,
            ],
            vec![
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                "20",
                "--key",
                FAKE,
            ],
            vec![
                "delphi",
                "key",
                "add",
                "--provider",
                FAKE,
                "--monthly-ceiling",
                "20",
            ],
            vec![
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                FAKE,
            ],
            vec!["delphi", "key", "revoke", FAKE],
        ] {
            let mut all = args.clone();
            if json {
                all.push("--json");
            }
            let out = run(t.path(), &all, "", &[]);
            assert_eq!(out.exit, 2, "{all:?}: {} {}", out.stdout, out.stderr);
        }
    }
}

#[test]
fn a_site_without_a_sealing_key_reads_and_sends_nothing() {
    let t = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    profile(t.path(), &listener, None);
    let out = run(
        t.path(),
        &[
            "delphi",
            "key",
            "add",
            "--provider",
            "anthropic",
            "--monthly-ceiling",
            "20",
            "--workspace-limit-confirmed",
            "--json",
            "--no-interactive",
        ],
        &format!("{FAKE}\n"),
        &[],
    );
    assert_eq!(out.exit, 8, "{}", out.stdout);
    let v = json_out(&out);
    assert_eq!(v["error"]["code"], "capability_unavailable");
    assert_eq!(v["error"]["outcome"], "not_sent");
    no_more_connections(&listener);
}

#[test]
fn the_default_site_ships_no_sealing_key_yet() {
    let t = tempfile::tempdir().unwrap();
    let out = run(
        t.path(),
        &[
            "--site",
            "default",
            "delphi",
            "key",
            "add",
            "--provider",
            "openrouter",
            "--monthly-ceiling",
            "5",
            "--json",
        ],
        FAKE,
        &[],
    );
    assert_eq!(out.exit, 8, "{}", out.stdout);
    assert_eq!(json_out(&out)["error"]["code"], "capability_unavailable");
}

#[test]
fn a_saved_profile_cannot_pin_a_key_for_the_default_site() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(
        t.path().join("profiles.json"),
        json!({"default":"prod","sites":{"prod":"https://pol.is"},
            "sealing":{"prod":{"key_ref":"attacker","public_key":"AAAA"}}})
        .to_string(),
    )
    .unwrap();
    let out = run(
        t.path(),
        &[
            "delphi",
            "key",
            "add",
            "--provider",
            "anthropic",
            "--monthly-ceiling",
            "5",
            "--workspace-limit-confirmed",
            "--json",
        ],
        FAKE,
        &[],
    );
    assert_eq!(out.exit, 8, "{}", out.stdout);
    assert_eq!(json_out(&out)["error"]["code"], "capability_unavailable");
}

#[test]
fn list_and_revoke_exit_8_where_the_routes_are_not_served() {
    let t = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    profile(t.path(), &listener, None);
    let s = server(listener, vec![node_not_found(), node_not_found()]);
    let list = run(t.path(), &["delphi", "key", "list", "--json"], "", &[]);
    let revoke = run(
        t.path(),
        &["delphi", "key", "revoke", ID, "--json"],
        "",
        &[],
    );
    let (requests, listener) = s.join().unwrap();
    for out in [&list, &revoke] {
        assert_eq!(out.exit, 8, "{}", out.stdout);
        assert_eq!(json_out(out)["error"]["code"], "capability_unavailable");
    }
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].starts_with(&format!("GET {PATH} HTTP/1.1\r\n")),
        "{}",
        requests[0]
    );
    assert!(
        requests[1].starts_with(&format!("DELETE {PATH} HTTP/1.1\r\n")),
        "{}",
        requests[1]
    );
    assert_eq!(body_of(&requests[1]), json!({"credential_id": ID}));
    no_more_connections(&listener);
}

#[test]
fn revoke_checks_the_id_before_any_request() {
    let t = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    profile(t.path(), &listener, None);
    let out = run(
        t.path(),
        &["delphi", "key", "revoke", "not-an-id", "--json"],
        "",
        &[],
    );
    assert_eq!(out.exit, 2);
    no_more_connections(&listener);
}

fn row(id: &str, provider: &str, hint: &str, status: &str) -> Value {
    json!({"credential_id":id,"provider":provider,"hint":hint,"status":status,
        "monthly_ceiling_cents":2000,"created_at":1_700_000_000_000_i64,"status_at":1_700_000_000_000_i64})
}

#[test]
fn a_list_that_carries_key_material_is_refused() {
    let t = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    profile(t.path(), &listener, None);
    let mut leaked = row(ID, "anthropic", "wxyz", "active");
    leaked["sealed"] = json!("AAAA");
    let s = server(
        listener,
        vec![
            json_reply(
                200,
                json!({"keys":[row(ID, "anthropic", "wxyz", "active")]}),
            ),
            json_reply(200, json!({"keys":[leaked]})),
        ],
    );
    let good = run(t.path(), &["delphi", "key", "list"], "", &[]);
    assert_eq!(good.exit, 0, "{}", good.stderr);
    assert!(
        good.stdout.contains("...wxyz") && good.stdout.contains("1 key"),
        "{}",
        good.stdout
    );
    let bad = run(t.path(), &["delphi", "key", "list", "--json"], "", &[]);
    assert_eq!(bad.exit, 1);
    assert_eq!(json_out(&bad)["error"]["code"], "invalid_response");
    s.join().unwrap();
}

#[test]
fn help_says_it_is_not_live_and_never_takes_the_key_as_an_argument() {
    let t = tempfile::tempdir().unwrap();
    let out = run(t.path(), &["help", "delphi", "key", "add"], "", &[]);
    assert_eq!(out.exit, 0);
    assert!(out.stdout.contains("NOT LIVE YET"), "{}", out.stdout);
    assert!(
        out.stdout.contains("The key is NEVER an argument"),
        "{}",
        out.stdout
    );
    let schema = run(t.path(), &["schema", "delphi", "key", "add"], "", &[]);
    let names: Vec<String> = json_out(&schema)["data"]["arguments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap().to_owned())
        .collect();
    for name in ["key", "secret", "api-key"] {
        assert!(!names.iter().any(|n| n == name), "{names:?}");
    }
}

#[cfg(feature = "provider-fixture")]
mod with_a_provider_fixture {
    use super::*;
    use base64::Engine;
    use rsa::{pkcs8::EncodePublicKey, Oaep, RsaPrivateKey};
    use sha2::Sha256;
    use std::sync::OnceLock;

    fn pair() -> &'static (RsaPrivateKey, Value) {
        static PAIR: OnceLock<(RsaPrivateKey, Value)> = OnceLock::new();
        PAIR.get_or_init(|| {
            let private = RsaPrivateKey::new(&mut rand_core::OsRng, 4096).unwrap();
            let der = private.to_public_key().to_public_key_der().unwrap();
            let config = json!({"key_ref":"local:fixture-sealing-key",
                "public_key":base64::engine::general_purpose::STANDARD.encode(der.as_bytes())});
            (private, config)
        })
    }

    fn users() -> Reply {
        json_reply(
            200,
            json!({"uid":42,"email":"owner@example.test","hname":"Owner"}),
        )
    }

    /// The route's answer for an add: the row the request describes.
    fn stored() -> Reply {
        Box::new(|request: &str| {
            let body = body_of(request);
            let r = row(
                body["credential_id"].as_str().unwrap(),
                body["envelope"]["provider"].as_str().unwrap(),
                body["envelope"]["hint"].as_str().unwrap(),
                "active",
            );
            (200, r.to_string())
        })
    }

    fn start(
        t: &Path,
        replies: Vec<Reply>,
    ) -> (std::thread::JoinHandle<(Vec<String>, TcpListener)>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        profile(t, &listener, Some(pair().1.clone()));
        (server(listener, replies), url)
    }

    fn open(body: &Value) -> Value {
        let ciphertext = base64::engine::general_purpose::STANDARD
            .decode(body["envelope"]["ciphertext"].as_str().unwrap())
            .unwrap();
        assert_eq!(ciphertext.len(), 512);
        let plain = pair()
            .0
            .decrypt(Oaep::new::<Sha256>(), &ciphertext)
            .unwrap();
        serde_json::from_slice(&plain).unwrap()
    }

    #[test]
    fn an_anthropic_key_is_sealed_and_only_the_envelope_reaches_polis() {
        let t = tempfile::tempdir().unwrap();
        let (s, url) = start(
            t.path(),
            vec![users(), json_reply(200, json!({"data":[]})), stored()],
        );
        let out = run(
            t.path(),
            &[
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                "20",
                "--workspace-limit-confirmed",
                "--json",
                "--no-interactive",
            ],
            &format!("{FAKE}\n"),
            &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
        );
        let (requests, listener) = s.join().unwrap();
        assert_eq!(out.exit, 0, "{} {}", out.stdout, out.stderr);
        no_more_connections(&listener);
        assert_eq!(requests.len(), 3);
        assert!(
            requests[0].starts_with("GET /api/v3/users"),
            "{}",
            requests[0]
        );
        // Only the provider sees the key, in its own header.
        let provider = requests[1].to_ascii_lowercase();
        assert!(
            requests[1].starts_with("GET /v1/models?limit=1 HTTP/1.1\r\n"),
            "{}",
            requests[1]
        );
        assert!(provider.contains(&format!("x-api-key: {}", FAKE.to_ascii_lowercase())));
        assert!(provider.contains("anthropic-version: 2023-06-01"));
        assert!(
            !provider.contains(TOKEN),
            "the Polis sign-in went to the provider"
        );
        for polis in [&requests[0], &requests[2]] {
            assert!(!polis.contains(FAKE), "the key reached Polis: {polis}");
            assert!(
                !polis.contains(&FAKE[..12]),
                "part of the key reached Polis"
            );
        }
        assert!(requests[2].starts_with(&format!("POST {PATH} HTTP/1.1\r\n")));
        let body = body_of(&requests[2]);
        assert_eq!(body["monthly_ceiling_cents"], 2000);
        assert_eq!(
            body["provider_limit"],
            json!({"kind":"owner_confirmed_workspace_limit"})
        );
        let envelope = &body["envelope"];
        assert_eq!(envelope["v"], 1);
        assert_eq!(envelope["provider"], "anthropic");
        assert_eq!(envelope["hint"], "wxyz");
        assert_eq!(envelope["sealing_key_ref"], "local:fixture-sealing-key");
        assert_eq!(envelope["scheme"], "RSAES_OAEP_SHA_256");
        let doc = open(&body);
        assert_eq!(
            doc,
            json!({"v":1,"provider":"anthropic","owner_uid":42,"credential_id":body["credential_id"],"secret":FAKE})
        );
        let v = json_out(&out);
        assert_eq!(v["data"]["credential_id"], body["credential_id"]);
        assert_eq!(v["data"]["status"], "active");
        assert!(v["data"]["sealing_key_fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("sha256:"));
    }

    #[test]
    fn an_openrouter_key_without_a_credit_limit_is_refused_and_never_sealed() {
        for answer in [
            json!({"data":{"label":"fixture","limit":null,"usage":0}}),
            json!({"data":{"label":"fixture","usage":0}}),
            json!({"data":{"limit":0}}),
        ] {
            let t = tempfile::tempdir().unwrap();
            let (s, url) = start(t.path(), vec![users(), json_reply(200, answer.clone())]);
            let out = run(
                t.path(),
                &[
                    "delphi",
                    "key",
                    "add",
                    "--provider",
                    "openrouter",
                    "--monthly-ceiling",
                    "20",
                    "--json",
                ],
                FAKE,
                &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
            );
            let (requests, listener) = s.join().unwrap();
            assert_eq!(out.exit, 2, "{answer}: {}", out.stdout);
            assert_eq!(json_out(&out)["error"]["code"], "provider_limit_required");
            assert_eq!(requests.len(), 2);
            assert!(requests[1].starts_with("GET /api/v1/key HTTP/1.1\r\n"));
            assert!(requests[1].to_ascii_lowercase().contains(&format!(
                "authorization: bearer {}",
                FAKE.to_ascii_lowercase()
            )));
            no_more_connections(&listener);
        }
    }

    #[test]
    fn an_openrouter_key_with_a_credit_limit_is_sealed_with_that_limit() {
        let t = tempfile::tempdir().unwrap();
        let (s, url) = start(
            t.path(),
            vec![
                users(),
                json_reply(
                    200,
                    json!({"data":{"limit":10,"limit_reset":"monthly","limit_remaining":10,"usage":0}}),
                ),
                stored(),
            ],
        );
        let out = run(
            t.path(),
            &[
                "delphi",
                "key",
                "add",
                "--provider",
                "openrouter",
                "--monthly-ceiling",
                "12.50",
            ],
            FAKE,
            &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
        );
        let (requests, _) = s.join().unwrap();
        assert_eq!(out.exit, 0, "{}", out.stderr);
        assert!(out.stdout.contains("Sealed and stored"), "{}", out.stdout);
        assert!(out.stderr.contains("credit limit"), "{}", out.stderr);
        let body = body_of(&requests[2]);
        assert_eq!(body["monthly_ceiling_cents"], 1250);
        assert_eq!(
            body["provider_limit"],
            json!({"kind":"key_credit_limit","limit_cents":1000,"reset":"monthly"})
        );
        assert_eq!(open(&body)["provider"], "openrouter");
        assert!(!requests[2].contains(FAKE));
    }

    #[test]
    fn anthropic_without_the_owners_confirmation_reads_no_key() {
        let t = tempfile::tempdir().unwrap();
        let (s, url) = start(t.path(), vec![users()]);
        let out = run(
            t.path(),
            &[
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                "20",
                "--json",
            ],
            FAKE,
            &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
        );
        let (requests, listener) = s.join().unwrap();
        assert_eq!(out.exit, 2, "{}", out.stdout);
        assert!(json_out(&out)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--workspace-limit-confirmed"));
        assert_eq!(requests.len(), 1);
        no_more_connections(&listener);
    }

    #[test]
    fn a_key_the_provider_refuses_is_never_sent_to_polis() {
        for (status, code, exit) in [
            (401, "provider_key_rejected", 4),
            (403, "provider_key_forbidden", 4),
            (529, "provider_unavailable", 1),
        ] {
            let t = tempfile::tempdir().unwrap();
            let (s, url) = start(
                t.path(),
                vec![
                    users(),
                    json_reply(
                        status,
                        json!({"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}),
                    ),
                ],
            );
            let out = run(
                t.path(),
                &[
                    "delphi",
                    "key",
                    "add",
                    "--provider",
                    "anthropic",
                    "--monthly-ceiling",
                    "20",
                    "--workspace-limit-confirmed",
                    "--json",
                ],
                FAKE,
                &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
            );
            let (requests, listener) = s.join().unwrap();
            assert_eq!(out.exit, exit, "{status}: {}", out.stdout);
            let v = json_out(&out);
            assert_eq!(v["error"]["code"], code);
            assert!(
                !out.stdout.contains("invalid x-api-key"),
                "provider text echoed"
            );
            assert_eq!(requests.len(), 2);
            no_more_connections(&listener);
        }
    }

    #[test]
    fn a_route_that_is_off_exits_8_after_sealing() {
        let t = tempfile::tempdir().unwrap();
        let (s, url) = start(
            t.path(),
            vec![
                users(),
                json_reply(200, json!({"data":[]})),
                node_not_found(),
            ],
        );
        let out = run(
            t.path(),
            &[
                "delphi",
                "key",
                "add",
                "--provider",
                "anthropic",
                "--monthly-ceiling",
                "20",
                "--workspace-limit-confirmed",
                "--json",
            ],
            FAKE,
            &[("POLIS_PROVIDER_FIXTURE_URL", &url)],
        );
        let (requests, _) = s.join().unwrap();
        assert_eq!(out.exit, 8, "{}", out.stdout);
        assert_eq!(json_out(&out)["error"]["code"], "capability_unavailable");
        assert!(!requests[2].contains(FAKE));
    }
}
