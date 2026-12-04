//! `polis delphi access list | grant <EMAIL|UID> | revoke <EMAIL|UID>` against a
//! local fixture site, as a site administrator (tests/site_admin.rs has everyone
//! else): the request each command sends, its human and --json output,
//! and the exit for each answer the permission route can give. The token comes
//! from POLIS_TOKEN_LOCAL; no saved sign-in or Keychain is read. Account
//! numbers, emails and the host are made up.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::{Command, Stdio},
};

#[allow(dead_code)]
#[path = "common/site_admin.rs"]
mod site_admin;

const TOKEN: &str = "fixture-token-5b1c";
const PATH: &str = "/api/v3/delphi/entitlements";
const RERUN: &str = "Re-run the same command; giving and removing are safe to repeat.";

enum Reply {
    Json(u16, String),
    /// What Node answers for a path it has no route for (the route is off).
    NodeNotFound,
    /// Read the request, then close the connection without an answer.
    Drop,
}

struct Out {
    exit: i32,
    stdout: String,
    stderr: String,
}

fn run(dir: &std::path::Path, args: &[&str]) -> Out {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_polis"));
    for (key, _) in std::env::vars() {
        if key.starts_with("POLIS_TOKEN") || key == "POLIS_SITE" {
            cmd.env_remove(key);
        }
    }
    let o = cmd
        .env("POLIS_CONFIG_DIR", dir)
        .env("POLIS_TOKEN_LOCAL", TOKEN)
        .env("POLIS_KEYCHAIN", "off")
        .args(args)
        .arg("--no-interactive")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let out = Out {
        exit: o.status.code().unwrap(),
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    };
    assert!(!out.stdout.contains(TOKEN), "token printed: {}", out.stdout);
    assert!(!out.stderr.contains(TOKEN), "token printed: {}", out.stderr);
    out
}

fn json_run(dir: &std::path::Path, args: &[&str]) -> (i32, Value) {
    let mut all = args.to_vec();
    all.push("--json");
    let out = run(dir, &all);
    (out.exit, serde_json::from_str(&out.stdout).unwrap())
}

fn profile(dir: &std::path::Path, listener: &TcpListener) {
    let origin = format!("http://{}", listener.local_addr().unwrap());
    std::fs::write(
        dir.join("profiles.json"),
        json!({"default":"local","sites":{"local":origin}}).to_string(),
    )
    .unwrap();
    site_admin::mark(dir, "local", &origin, TOKEN);
}

fn server(dir: &std::path::Path, replies: Vec<Reply>) -> std::thread::JoinHandle<Vec<String>> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    profile(dir, &listener);
    std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let start = std::time::Instant::now();
            let mut socket = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(start.elapsed().as_secs() < 10, "missing request");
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
            requests.push(String::from_utf8(bytes).unwrap());
            match reply {
                Reply::Json(status, body) => {
                    write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                }
                Reply::NodeNotFound => {
                    let body = format!("<!DOCTYPE html><pre>Cannot GET {PATH}</pre>");
                    write!(socket,"HTTP/1.1 404 Not Found\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
                }
                Reply::Drop => drop(socket),
            }
        }
        requests
    })
}

/// The body the route writes for a refusal (fail_json: error, message, status).
fn refusal(status: u16, code: &str) -> Reply {
    Reply::Json(
        status,
        json!({"error":code,"message":code,"status":status}).to_string(),
    )
}

fn ok(body: Value) -> Reply {
    Reply::Json(200, body.to_string())
}

fn row(uid: i64, by: Option<i64>, source: &str, email: Option<&str>) -> Value {
    json!({"uid":uid,"granted_at":1_700_000_000_000_i64,"granted_by":by,"source":source,"email":email})
}

fn body_of(request: &str) -> Value {
    let body = &request[request.find("\r\n\r\n").unwrap() + 4..];
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    }
}

fn assert_line(request: &str, method: &str) {
    assert!(
        request.starts_with(&format!("{method} {PATH} HTTP/1.1\r\n")),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {TOKEN}")),
        "{request}"
    );
}

#[test]
fn list_prints_one_line_per_account_and_the_count() {
    let t = tempfile::tempdir().unwrap();
    let list = json!({"rows":[
        row(7, None, "auth0_role", Some("first@example.test")),
        row(1234, Some(7), "site_admin", None),
    ],"truncated":false});
    let s = server(t.path(), vec![ok(list)]);
    let out = run(t.path(), &["delphi", "access", "list"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{}", out.stdout);
    for word in ["uid", "granted (UTC)", "by", "source", "email"] {
        assert!(lines[0].contains(word), "{}", lines[0]);
    }
    assert!(lines[1].starts_with("7 "), "{}", lines[1]);
    for cell in ["2023-11-14T22:13:20Z", "auth0_role", "first@example.test"] {
        assert!(lines[1].contains(cell), "{}", lines[1]);
    }
    assert!(lines[2].starts_with("1234 "), "{}", lines[2]);
    for cell in ["2023-11-14T22:13:20Z", " 7 ", "site_admin"] {
        assert!(lines[2].contains(cell), "{}", lines[2]);
    }
    assert_eq!(lines[3], "2 accounts");
    let requests = s.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert_line(&requests[0], "GET");
    assert_eq!(body_of(&requests[0]), Value::Null, "no body on GET");
}

#[test]
fn list_json_returns_the_sites_answer_unchanged() {
    let t = tempfile::tempdir().unwrap();
    let list = json!({"rows":[row(42, Some(7), "site_admin", Some("someone@example.test"))],"truncated":true});
    let s = server(t.path(), vec![ok(list.clone())]);
    let (exit, v) = json_run(t.path(), &["delphi", "access", "list"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["data"], list);
    s.join().unwrap();
}

#[test]
fn a_truncated_list_says_so() {
    let t = tempfile::tempdir().unwrap();
    let list = json!({"rows":[row(42, None, "site_admin", None)],"truncated":true});
    let s = server(t.path(), vec![ok(list)]);
    let out = run(t.path(), &["delphi", "access", "list"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout.lines().last().unwrap(),
        "1 account (first 10000 shown)"
    );
    s.join().unwrap();
}

#[test]
fn grant_sends_the_account_number_and_reports_the_change() {
    let t = tempfile::tempdir().unwrap();
    let change = json!({"uid":1234,"changed":true,"row":row(1234, Some(7), "site_admin", None)});
    let s = server(t.path(), vec![ok(change.clone()), ok(change.clone())]);
    let out = run(t.path(), &["delphi", "access", "grant", "1234"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(out.stdout, "Account 1234 now has the Polis 2 permission.\n");
    let (exit, v) = json_run(t.path(), &["delphi", "access", "grant", "1234"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["data"], change);
    let requests = s.join().unwrap();
    for request in &requests {
        assert_line(request, "POST");
        assert_eq!(body_of(request), json!({"uid":1234}), "source omitted");
    }
}

#[test]
fn an_email_is_sent_as_it_is_typed_and_the_site_finds_the_account() {
    let t = tempfile::tempdir().unwrap();
    let email = "Person@example.test";
    let held = row(1234, Some(7), "site_admin", Some("person@example.test"));
    let change = json!({"uid":1234,"changed":true,"row":held});
    let none = json!({"uid":1234,"changed":false,"row":null});
    let s = server(
        t.path(),
        vec![ok(change.clone()), ok(change.clone()), ok(change), ok(none)],
    );
    let out = run(t.path(), &["delphi", "access", "grant", email]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 (person@example.test) now has the Polis 2 permission.\n"
    );
    let (exit, v) = json_run(t.path(), &["delphi", "access", "grant", email]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["data"]["uid"], 1234);
    let out = run(t.path(), &["delphi", "access", "revoke", email]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 (person@example.test) no longer has the Polis 2 permission.\n"
    );
    let out = run(t.path(), &["delphi", "access", "revoke", email]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 did not have the Polis 2 permission; nothing changed.\n"
    );
    let requests = s.join().unwrap();
    for (request, method) in requests.iter().zip(["POST", "POST", "DELETE", "DELETE"]) {
        assert_line(request, method);
        assert_eq!(body_of(request), json!({"email":email}), "no uid, no query");
    }
}

#[test]
fn an_email_the_site_refuses_is_said_plainly() {
    for (status, code, message) in [
        (
            404,
            "polis_err_delphi_entitlements_no_account_email",
            "No account has that email on this site.",
        ),
        (
            409,
            "polis_err_delphi_entitlements_email_ambiguous",
            "More than one account has that email on this site.",
        ),
    ] {
        for command in ["grant", "revoke"] {
            let t = tempfile::tempdir().unwrap();
            let s = server(t.path(), vec![refusal(status, code)]);
            let out = run(
                t.path(),
                &["delphi", "access", command, "person@example.test"],
            );
            assert_eq!(out.exit, 4, "{command}: {}", out.stderr);
            assert!(out.stderr.contains(message), "{}", out.stderr);
            assert!(out.stderr.contains(code), "{}", out.stderr);
            assert!(!out.stderr.contains("person@"), "{}", out.stderr);
            assert_eq!(s.join().unwrap().len(), 1, "no retry");
        }
    }
}

#[test]
fn an_answer_about_another_email_is_not_believed() {
    for email in [Some("other@example.test"), None] {
        let t = tempfile::tempdir().unwrap();
        let change =
            json!({"uid":1234,"changed":true,"row":row(1234, Some(7), "site_admin", email)});
        let s = server(t.path(), vec![ok(change)]);
        let (exit, v) = json_run(
            t.path(),
            &["delphi", "access", "grant", "person@example.test"],
        );
        assert_eq!(exit, 1, "{v}");
        assert_eq!(v["error"]["code"], "invalid_response");
        s.join().unwrap();
    }
}

#[test]
fn grant_with_a_source_sends_it() {
    let t = tempfile::tempdir().unwrap();
    let change = json!({"uid":1234,"changed":true,"row":row(1234, Some(7), "auth0_role", None)});
    let s = server(t.path(), vec![ok(change)]);
    let out = run(
        t.path(),
        &[
            "delphi",
            "access",
            "grant",
            "1234",
            "--source",
            "auth0_role",
        ],
    );
    assert_eq!(out.exit, 0, "{}", out.stderr);
    let requests = s.join().unwrap();
    assert_eq!(
        body_of(&requests[0]),
        json!({"uid":1234,"source":"auth0_role"})
    );
}

#[test]
fn grant_of_a_held_permission_changes_nothing_and_names_its_source() {
    let t = tempfile::tempdir().unwrap();
    let change = json!({"uid":1234,"changed":false,"row":row(1234, None, "auth0_role", None)});
    let s = server(t.path(), vec![ok(change)]);
    let out = run(t.path(), &["delphi", "access", "grant", "1234"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 already had the Polis 2 permission (source auth0_role); nothing changed.\n"
    );
    s.join().unwrap();
}

#[test]
fn revoke_reports_a_removal_and_a_no_op() {
    let t = tempfile::tempdir().unwrap();
    let removed = json!({"uid":1234,"changed":true,"row":row(1234, Some(7), "site_admin", None)});
    let none = json!({"uid":1234,"changed":false,"row":null});
    let s = server(
        t.path(),
        vec![ok(removed.clone()), ok(none.clone()), ok(none.clone())],
    );
    let out = run(t.path(), &["delphi", "access", "revoke", "1234"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 no longer has the Polis 2 permission.\n"
    );
    let out = run(t.path(), &["delphi", "access", "revoke", "1234"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "Account 1234 did not have the Polis 2 permission; nothing changed.\n"
    );
    let (exit, v) = json_run(t.path(), &["delphi", "access", "revoke", "1234"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["data"], none);
    for request in s.join().unwrap() {
        assert_line(&request, "DELETE");
        assert_eq!(body_of(&request), json!({"uid":1234}));
    }
}

#[test]
fn each_refusal_keeps_the_sites_code_and_its_exit() {
    // (command, status, site code, exit, CLI error code)
    let cases: &[(&str, u16, &str, i32, &str)] = &[
        (
            "list",
            400,
            "polis_err_delphi_entitlements_bad_request",
            4,
            "invalid_input",
        ),
        (
            "grant",
            400,
            "polis_err_delphi_entitlements_bad_request",
            4,
            "invalid_input",
        ),
        (
            "list",
            401,
            "polis_err_delphi_entitlements_auth_required",
            3,
            "auth_required",
        ),
        (
            "revoke",
            401,
            "polis_err_delphi_entitlements_auth_required",
            3,
            "auth_required",
        ),
        (
            "list",
            403,
            "polis_err_delphi_entitlements_not_site_admin",
            4,
            "forbidden",
        ),
        (
            "grant",
            403,
            "polis_err_delphi_entitlements_not_site_admin",
            4,
            "forbidden",
        ),
        (
            "revoke",
            403,
            "polis_err_delphi_entitlements_not_site_admin",
            4,
            "forbidden",
        ),
        (
            "grant",
            404,
            "polis_err_delphi_entitlements_no_account",
            4,
            "account_not_found",
        ),
        (
            "grant",
            405,
            "polis_err_delphi_entitlements_method",
            4,
            "invalid_input",
        ),
        (
            "list",
            500,
            "polis_err_delphi_entitlements_read",
            1,
            "server_error",
        ),
        (
            "grant",
            500,
            "polis_err_delphi_entitlements_read",
            1,
            "server_error",
        ),
        (
            "list",
            503,
            "polis_err_delphi_entitlements_busy",
            1,
            "server_busy",
        ),
        (
            "grant",
            500,
            "polis_err_delphi_entitlements_write",
            7,
            "server_error",
        ),
        (
            "revoke",
            500,
            "polis_err_delphi_entitlements_write",
            7,
            "server_error",
        ),
        (
            "grant",
            503,
            "polis_err_delphi_entitlements_busy",
            7,
            "server_busy",
        ),
        (
            "revoke",
            503,
            "polis_err_delphi_entitlements_busy",
            7,
            "server_busy",
        ),
    ];
    for &(command, status, code, exit, kind) in cases {
        let t = tempfile::tempdir().unwrap();
        let s = server(t.path(), vec![refusal(status, code)]);
        let mut args = vec!["delphi", "access", command];
        if command != "list" {
            args.push("1234");
        }
        let (got, v) = json_run(t.path(), &args);
        let case = format!("{command} {status} {code}: {v}");
        assert_eq!(got, exit, "{case}");
        assert_eq!(v["ok"], false, "{case}");
        assert_eq!(v["error"]["code"], kind, "{case}");
        assert_eq!(v["error"]["upstream"]["status"], status, "{case}");
        assert_eq!(v["error"]["upstream"]["code"], code, "{case}");
        if exit == 7 {
            assert_eq!(v["error"]["outcome"], "unknown", "{case}");
            assert_eq!(v["error"]["action"], RERUN, "{case}");
        } else {
            assert_eq!(v["error"]["outcome"], "rejected", "{case}");
        }
        assert_eq!(s.join().unwrap().len(), 1, "no retry: {case}");
    }
}

#[test]
fn a_human_refusal_shows_the_sites_code_and_a_sentence() {
    let t = tempfile::tempdir().unwrap();
    let s = server(
        t.path(),
        vec![refusal(403, "polis_err_delphi_entitlements_not_site_admin")],
    );
    let out = run(t.path(), &["delphi", "access", "grant", "1234"]);
    assert_eq!(out.exit, 4);
    assert_eq!(out.stdout, "");
    assert!(
        out.stderr
            .contains("Only a site administrator can list, give or remove the Polis 2 permission."),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr
            .contains("Server code: polis_err_delphi_entitlements_not_site_admin"),
        "{}",
        out.stderr
    );
    s.join().unwrap();
}

#[test]
fn the_route_off_is_capability_unavailable_and_changes_nothing() {
    for command in ["list", "grant", "revoke"] {
        for reply in [
            Reply::NodeNotFound,
            Reply::Json(404, json!({"error":"not found"}).to_string()),
        ] {
            let t = tempfile::tempdir().unwrap();
            let s = server(t.path(), vec![reply]);
            let mut args = vec!["delphi", "access", command];
            if command != "list" {
                args.push("1234");
            }
            let (exit, v) = json_run(t.path(), &args);
            assert_eq!(exit, 8, "{command}: {v}");
            assert_eq!(v["error"]["code"], "capability_unavailable", "{v}");
            assert_eq!(
                v["error"]["message"],
                "The Polis 2 permission route is not enabled on this site."
            );
            assert_eq!(
                v["error"]["action"],
                "Ask the site operator; nothing was changed."
            );
            assert_eq!(s.join().unwrap().len(), 1);
        }
    }
}

#[test]
fn a_dropped_connection_on_a_change_is_uncertain_and_safe_to_repeat() {
    for command in ["grant", "revoke"] {
        let t = tempfile::tempdir().unwrap();
        let s = server(t.path(), vec![Reply::Drop]);
        let (exit, v) = json_run(t.path(), &["delphi", "access", command, "1234"]);
        assert_eq!(exit, 7, "{command}: {v}");
        assert_eq!(v["error"]["outcome"], "unknown", "{v}");
        assert_eq!(v["error"]["action"], RERUN, "{v}");
        assert_eq!(s.join().unwrap().len(), 1, "no retry");
    }
}

#[test]
fn an_incomplete_answer_is_refused_not_filled_in() {
    let cases: &[(&str, Value)] = &[
        // Each row needs every field.
        (
            "list",
            json!({"rows":[{"uid":7,"source":"site_admin"}],"truncated":false}),
        ),
        ("list", json!({"rows":[]})),
        // A grant always returns the row now held.
        ("grant", json!({"uid":1234,"changed":true})),
        // The answer is about another account.
        (
            "grant",
            json!({"uid":99,"changed":true,"row":row(99, None, "site_admin", None)}),
        ),
        ("revoke", json!({"uid":1234,"changed":true,"row":null})),
        (
            "revoke",
            json!({"uid":1234,"changed":false,"row":row(1234, None, "site_admin", None)}),
        ),
        (
            "revoke",
            json!({"uid":1234,"changed":false,"row":null,"extra":1}),
        ),
    ];
    for &(command, ref body) in cases {
        let t = tempfile::tempdir().unwrap();
        let s = server(t.path(), vec![ok(body.clone())]);
        let mut args = vec!["delphi", "access", command];
        if command != "list" {
            args.push("1234");
        }
        let (exit, v) = json_run(t.path(), &args);
        assert_eq!(exit, 1, "{command} {body}: {v}");
        assert_eq!(v["error"]["code"], "invalid_response", "{v}");
        s.join().unwrap();
    }
}

#[test]
fn a_bad_account_number_or_email_sends_nothing() {
    let t = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    profile(t.path(), &listener);
    for command in ["grant", "revoke"] {
        for uid in [
            "0",
            "01",
            "-1",
            "abc",
            "1.5",
            "2147483648",
            "someone@",
            "@example.test",
            "some one@example.test",
        ] {
            let out = run(t.path(), &["delphi", "access", command, uid]);
            assert_eq!(out.exit, 2, "{command} {uid}: {}", out.stderr);
            let (exit, v) = json_run(t.path(), &["delphi", "access", command, uid]);
            assert_eq!(exit, 2, "{command} {uid}: {v}");
            assert_eq!(v["ok"], false);
        }
    }
    let unknown = run(
        t.path(),
        &["delphi", "access", "grant", "1234", "--source", "email"],
    );
    assert_eq!(unknown.exit, 2, "{}", unknown.stderr);
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "a request was sent"
    );
}

#[test]
fn a_token_in_a_refusal_is_never_printed() {
    let t = tempfile::tempdir().unwrap();
    let body = json!({"error":"polis_err_delphi_entitlements_not_site_admin","message":format!("caller {TOKEN}"),"status":403});
    let s = server(
        t.path(),
        vec![
            Reply::Json(403, body.to_string()),
            Reply::Json(403, body.to_string()),
        ],
    );
    // run() asserts the token is absent from stdout and stderr.
    assert_eq!(run(t.path(), &["delphi", "access", "list"]).exit, 4);
    assert_eq!(json_run(t.path(), &["delphi", "access", "list"]).0, 4);
    s.join().unwrap();
}

#[test]
fn help_names_the_three_commands() {
    let t = tempfile::tempdir().unwrap();
    profile(t.path(), &TcpListener::bind("127.0.0.1:0").unwrap());
    let out = run(t.path(), &["delphi", "access", "--help"]);
    assert_eq!(out.exit, 0);
    for word in ["list", "grant", "revoke"] {
        assert!(out.stdout.contains(word), "{}", out.stdout);
    }
    let out = run(t.path(), &["help", "delphi", "access", "grant"]);
    assert_eq!(out.exit, 0, "{}", out.stderr);
    assert!(out.stdout.contains("--source"), "{}", out.stdout);
    assert!(out.stdout.contains("account number"), "{}", out.stdout);
    assert!(out.stdout.contains("email"), "{}", out.stdout);
}
