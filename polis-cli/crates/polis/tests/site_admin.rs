//! The site administrator's commands, for everyone: who sees them, when the site
//! is asked, and what is kept. A fixture site on loopback; the file store only,
//! never a Keychain. Tokens, emails and hosts are made up.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

#[allow(dead_code)]
#[path = "common/site_admin.rs"]
mod kept;

const TOKEN: &str = "fixture-token-77aa";
const OTHER: &str = "fixture-token-88bb";
const HIDDEN: &[&str] = &[
    "conversation activity",
    "conversation started",
    "delphi access grant",
    "delphi access list",
    "delphi access revoke",
    "ops conversations list",
];
const ASKED: &str = "GET /api/v3/delphi/entitlements?caller=me HTTP/1.1";
/// Asked next only where the site does not know the first question.
const ASKED_OLDER: &str =
    "GET /api/v3/conversations/recently_started?sinceUnixTimestamp=4102444800 HTTP/1.1";

struct Out {
    exit: i32,
    text: String,
    stdout: String,
}

fn run(dir: &Path, env: &[(&str, &str)], args: &[&str], stdin: Option<&str>) -> Out {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_polis"));
    for (key, _) in std::env::vars() {
        if key.starts_with("POLIS_") {
            cmd.env_remove(key);
        }
    }
    let mut child = cmd
        .env("POLIS_CONFIG_DIR", dir)
        .env("POLIS_KEYCHAIN", "off")
        .envs(env.iter().copied())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A command that reads no input may have ended already.
    let _ = child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.unwrap_or("").as_bytes());
    let o = child.wait_with_output().unwrap();
    let stdout = String::from_utf8(o.stdout).unwrap();
    let text = stdout.clone() + &String::from_utf8(o.stderr).unwrap();
    assert!(!text.contains(TOKEN) && !text.contains(OTHER), "{text}");
    Out {
        exit: o.status.code().unwrap(),
        text,
        stdout,
    }
}

/// A site that answers /users and, as told, the administrator question. `None`
/// closes the connection without an answer. Every request line is recorded.
struct Site {
    origin: String,
    seen: mpsc::Receiver<String>,
    answer: Slot,
    older: Slot,
}
type Slot = std::sync::Arc<std::sync::Mutex<Option<(u16, String)>>>;

impl Site {
    fn new(answer: Option<(u16, Value)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let answer = std::sync::Arc::new(std::sync::Mutex::new(
            answer.map(|(status, body)| (status, body.to_string())),
        ));
        let (tx, seen) = mpsc::channel();
        // Until told otherwise the older route refuses, as it does most accounts.
        let older: Slot = std::sync::Arc::new(std::sync::Mutex::new(Some((403, "{}".into()))));
        let (shared, shared_older) = (answer.clone(), older.clone());
        // Ends with the test process.
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf) {
                        Ok(n) if n > 0 => bytes.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let head = String::from_utf8_lossy(&bytes).into_owned();
                let line = head.lines().next().unwrap_or("").to_owned();
                let reply = if line == ASKED {
                    shared.lock().unwrap().clone()
                } else if line == ASKED_OLDER {
                    shared_older.lock().unwrap().clone()
                } else {
                    Some((200, "{}".to_owned()))
                };
                let _ = tx.send(line);
                if let Some((status, body)) = reply {
                    let _ = write!(socket, "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                }
            }
        });
        Self {
            origin,
            seen,
            answer,
            older,
        }
    }
    fn older(&self, answer: Option<(u16, Value)>) {
        *self.older.lock().unwrap() = answer.map(|(status, body)| (status, body.to_string()));
    }
    fn now(&self, answer: Option<(u16, Value)>) {
        *self.answer.lock().unwrap() = answer.map(|(status, body)| (status, body.to_string()));
    }
    fn requests(&self) -> Vec<String> {
        self.seen.try_iter().collect()
    }
}

fn yes() -> Option<(u16, Value)> {
    Some((200, json!({"site_admin":true})))
}
fn no() -> Option<(u16, Value)> {
    Some((200, json!({"site_admin":false})))
}

fn profiles(dir: &Path, sites: &[(&str, &Site)]) {
    let map: serde_json::Map<String, Value> = sites
        .iter()
        .map(|(name, site)| ((*name).to_owned(), json!(site.origin)))
        .collect();
    std::fs::write(
        dir.join("profiles.json"),
        json!({"default":sites[0].0,"sites":map}).to_string(),
    )
    .unwrap();
}

fn login(dir: &Path, token: &str) -> Value {
    let out = run(
        dir,
        &[],
        &["auth", "login", "--with-token", "--json"],
        Some(token),
    );
    assert_eq!(out.exit, 0, "{}", out.text);
    serde_json::from_str::<Value>(&out.stdout).unwrap()["data"].clone()
}

/// Every command in the schema this run prints.
fn commands(dir: &Path, env: &[(&str, &str)], site: Option<&str>) -> Vec<String> {
    fn walk(node: &Value, into: &mut Vec<String>) {
        into.push(
            node["command"]
                .as_str()
                .unwrap()
                .trim_start_matches("polis ")
                .to_owned(),
        );
        for child in node["commands"].as_array().unwrap() {
            walk(child, into);
        }
    }
    let mut args = vec!["schema"];
    args.extend(site.iter().flat_map(|s| ["--site", s]));
    let out = run(dir, env, &args, None);
    assert_eq!(out.exit, 0, "{}", out.text);
    let v: Value = serde_json::from_str(&out.stdout).unwrap();
    let mut all = Vec::new();
    walk(&v["data"], &mut all);
    all
}

fn shown(dir: &Path, env: &[(&str, &str)], site: Option<&str>) -> bool {
    let all = commands(dir, env, site);
    let present = HIDDEN
        .iter()
        .filter(|c| all.iter().any(|have| have == *c))
        .count();
    assert!(
        present == 0 || present == HIDDEN.len(),
        "some but not all: {all:?}"
    );
    // A group left with nothing in it goes too.
    for parent in ["delphi access", "ops conversations"] {
        assert_eq!(all.iter().any(|c| c == parent), present > 0, "{parent}");
    }
    present > 0
}

#[test]
fn without_the_answer_nothing_names_them_and_nothing_is_sent() {
    let t = tempfile::tempdir().unwrap();
    let site = Site::new(yes());
    profiles(t.path(), &[("local", &site)]);
    assert!(!shown(t.path(), &[], None));
    let mut pages = vec![
        vec!["--help"],
        vec!["help"],
        vec!["help", "--all"],
        vec!["delphi", "--help"],
        vec!["help", "delphi"],
        vec!["ops", "--help"],
        vec!["questions"],
        vec!["agent", "guide"],
        vec!["tutorial"],
        vec!["schema"],
    ];
    for shell in ["bash", "zsh", "fish", "powershell", "elvish"] {
        pages.push(vec!["completion", shell]);
    }
    for page in pages {
        let out = run(t.path(), &[], &page, None);
        let text = out.text.to_lowercase();
        for word in [
            "delphi access",
            "grant",
            "ops conversations",
            "conversation started",
            "conversation activity",
            "site administrator",
            "entitlement",
        ] {
            assert!(!text.contains(word), "{page:?} names {word}");
        }
    }
    let conversation = run(t.path(), &[], &["conversation", "--help"], None);
    for word in ["  started", "  activity"] {
        assert!(!conversation.text.contains(word), "{}", conversation.text);
    }
    assert_eq!(site.requests(), Vec::<String>::new());
}

#[test]
fn without_the_answer_they_fail_as_any_unknown_word_does() {
    let t = tempfile::tempdir().unwrap();
    let site = Site::new(yes());
    profiles(t.path(), &[("local", &site)]);
    for hidden in HIDDEN {
        let words: Vec<&str> = hidden.split(' ').collect();
        let mut made_up = words.clone();
        made_up[1] = "qqqqqqqq";
        for extra in [&[][..], &["person@example.test"], &["--help"]] {
            let call = |words: &[&str]| {
                let mut args = words.to_vec();
                args.extend(extra);
                run(t.path(), &[("POLIS_TOKEN_LOCAL", TOKEN)], &args, None)
            };
            let (real, unknown) = (call(&words), call(&made_up));
            assert_eq!(real.exit, 2, "{hidden}: {}", real.text);
            assert_eq!(
                real.text.lines().next().unwrap(),
                unknown
                    .text
                    .lines()
                    .next()
                    .unwrap()
                    .replace("qqqqqqqq", words[1]),
            );
            assert!(
                real.text.contains("unrecognized subcommand"),
                "{}",
                real.text
            );
            assert!(!real.text.contains(hidden), "{}", real.text);
            assert!(!real.text.contains("person@"), "{}", real.text);
        }
        let mut args = vec!["help"];
        args.extend(&words);
        let help = run(t.path(), &[], &args, None);
        assert_eq!(help.exit, 2, "{}", help.text);
        assert!(help.text.contains("Unknown command"), "{}", help.text);
        let mut args = words.clone();
        args.push("--json");
        let machine = run(t.path(), &[], &args, None);
        assert_eq!(machine.exit, 2);
        assert!(!machine.text.contains(words[1]), "{}", machine.text);
    }
    assert_eq!(site.requests(), Vec::<String>::new());
}

#[test]
fn signing_in_asks_once_and_the_answer_stays_with_the_sign_in() {
    let t = tempfile::tempdir().unwrap();
    let (site, elsewhere) = (Site::new(yes()), Site::new(yes()));
    profiles(t.path(), &[("local", &site), ("other", &elsewhere)]);
    let receipt = login(t.path(), TOKEN);
    assert_eq!(receipt["site_administrator"], true);
    assert_eq!(receipt["site_administrator_commands"], json!(HIDDEN));
    assert_eq!(
        site.requests(),
        vec!["GET /api/v3/users HTTP/1.1".to_owned(), ASKED.to_owned()]
    );
    // Help, schema and completion now carry them, and ask nothing.
    assert!(shown(t.path(), &[], None));
    let help = run(t.path(), &[], &["delphi", "access", "--help"], None);
    assert_eq!(help.exit, 0, "{}", help.text);
    assert!(run(t.path(), &[], &["completion", "bash"], None)
        .text
        .contains("grant"));
    // Per site: the other site has given no answer.
    assert!(!shown(t.path(), &[], Some("other")));
    assert_eq!(elsewhere.requests(), Vec::<String>::new());
    assert_eq!(site.requests(), Vec::<String>::new());
    // Owner-only.
    for entry in std::fs::read_dir(kept::credentials(t.path())).unwrap() {
        let mode = entry.unwrap().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
    // Another account signs in: its own answer, whatever the last one was.
    site.now(no());
    let receipt = login(t.path(), OTHER);
    assert!(receipt.get("site_administrator").is_none(), "{receipt}");
    assert!(!shown(t.path(), &[], None));
    // Signing out forgets.
    site.now(yes());
    login(t.path(), TOKEN);
    assert!(shown(t.path(), &[], None));
    assert_eq!(run(t.path(), &[], &["auth", "logout"], None).exit, 0);
    assert!(!shown(t.path(), &[], None));
}

#[test]
fn a_site_that_cannot_answer_never_fails_the_sign_in() {
    for answer in [
        None,
        Some((500, json!({"error":"polis_err_delphi_entitlements_read"}))),
        Some((404, json!({}))),
        Some((
            400,
            json!({"error":"polis_err_delphi_entitlements_bad_request"}),
        )),
        Some((200, json!({"site_admin":"true"}))),
        Some((200, json!({}))),
    ] {
        let t = tempfile::tempdir().unwrap();
        let site = Site::new(answer);
        profiles(t.path(), &[("local", &site)]);
        let receipt = login(t.path(), TOKEN);
        assert_eq!(receipt["state"], "authenticated");
        assert!(receipt.get("site_administrator").is_none(), "{receipt}");
        assert!(!shown(t.path(), &[], None));
    }
}

#[test]
fn a_site_without_the_permission_route_is_asked_another_way() {
    for missing in [400, 404] {
        for (older, shows) in [
            (Some((200, json!([]))), true),
            (Some((200, json!([{"topic":"x"}]))), true),
            (
                Some((403, json!({"error":"polis_err_no_access_for_this_user"}))),
                false,
            ),
            (Some((401, json!({}))), false),
            (Some((404, json!({}))), false),
            // Not what the route answers.
            (Some((200, json!({}))), false),
            (None, false),
        ] {
            let t = tempfile::tempdir().unwrap();
            let site = Site::new(Some((missing, json!({}))));
            site.older(older.clone());
            profiles(t.path(), &[("local", &site)]);
            let receipt = login(t.path(), TOKEN);
            assert_eq!(receipt["state"], "authenticated");
            assert_eq!(
                receipt.get("site_administrator").is_some(),
                shows,
                "{missing} then {older:?}: {receipt}"
            );
            assert_eq!(shown(t.path(), &[], None), shows);
            let requests = site.requests();
            assert_eq!(requests[1..], [ASKED.to_owned(), ASKED_OLDER.to_owned()]);
        }
    }
    // A site that answers the first question is never asked the second.
    for answer in [
        yes(),
        no(),
        Some((403, json!({}))),
        Some((500, json!({}))),
        None,
    ] {
        let t = tempfile::tempdir().unwrap();
        let site = Site::new(answer);
        site.older(Some((200, json!([]))));
        profiles(t.path(), &[("local", &site)]);
        login(t.path(), TOKEN);
        assert!(!site.requests().iter().any(|r| r == ASKED_OLDER));
    }
}

#[test]
fn status_renews_the_answer_and_an_outage_keeps_it() {
    let t = tempfile::tempdir().unwrap();
    let site = Site::new(no());
    profiles(t.path(), &[("local", &site)]);
    login(t.path(), TOKEN);
    let status = || {
        let out = run(t.path(), &[], &["auth", "status", "--json"], None);
        assert_eq!(out.exit, 0, "{}", out.text);
        shown(t.path(), &[], None)
    };
    assert!(!status());
    site.now(yes());
    assert!(status());
    // No answer is not an answer.
    site.now(None);
    assert!(status());
    site.now(Some((503, json!({}))));
    assert!(status());
    // A refusal is.
    for refused in [
        no(),
        Some((
            403,
            json!({"error":"polis_err_delphi_entitlements_not_site_admin"}),
        )),
        Some((404, json!({}))),
    ] {
        site.now(yes());
        assert!(status());
        site.now(refused);
        assert!(!status());
    }
}

#[test]
fn an_environment_tokens_answer_is_for_that_token_alone() {
    let t = tempfile::tempdir().unwrap();
    let site = Site::new(yes());
    profiles(t.path(), &[("local", &site)]);
    let (mine, another) = (
        [("POLIS_TOKEN_LOCAL", TOKEN)],
        [("POLIS_TOKEN_LOCAL", OTHER)],
    );
    assert!(!shown(t.path(), &mine, None));
    let out = run(t.path(), &mine, &["auth", "status"], None);
    assert_eq!(out.exit, 0, "{}", out.text);
    assert!(shown(t.path(), &mine, None));
    // Not for another token, and not for the saved sign-in, which there is none of.
    assert!(!shown(t.path(), &another, None));
    assert!(!shown(t.path(), &[], None));
    // The token itself is not what is kept.
    for entry in std::fs::read_dir(kept::credentials(t.path())).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains(TOKEN));
    }
    // The helper other tests use writes the same record.
    let u = tempfile::tempdir().unwrap();
    profiles(u.path(), &[("local", &site)]);
    kept::mark(u.path(), "local", &site.origin, TOKEN);
    assert!(shown(u.path(), &mine, None));
    assert!(!shown(u.path(), &another, None));
}

#[test]
fn an_unreadable_answer_is_no_and_help_still_works() {
    let t = tempfile::tempdir().unwrap();
    let site = Site::new(yes());
    profiles(t.path(), &[("local", &site)]);
    login(t.path(), TOKEN);
    assert!(shown(t.path(), &[], None));
    let record = kept::record_path(t.path(), "local", &site.origin);
    let good = std::fs::read(&record).unwrap();
    // Readable by others: not trusted.
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!shown(t.path(), &[], None));
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(shown(t.path(), &[], None));
    std::fs::write(&record, b"{").unwrap();
    assert!(!shown(t.path(), &[], None));
    std::fs::write(&record, &good).unwrap();
    // A broken profile file, or none at all.
    std::fs::write(t.path().join("profiles.json"), b"{").unwrap();
    assert!(!shown(t.path(), &[], None));
    let empty = tempfile::tempdir().unwrap();
    assert!(!shown(empty.path(), &[], None));
    assert!(std::fs::read_dir(empty.path()).unwrap().next().is_none());
}
