#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::http::Headers;
#[cfg(feature = "db-tests")]
use crate::post_comments_decision::{AfterInsert, Outcome, Store};
use serde_json::{Value, json};

const CID: &str = "2p027generated";
/// The participant number the jQuery participation client puts in every
/// request body: "not known".
const NO_PID: i32 = -1;

pub(crate) fn req(body: &str) -> Request {
    typed(body, Some("application/json"))
}

fn typed(body: &str, content_type: Option<&str>) -> Request {
    let mut headers = vec![("x-forwarded-proto", "https")];
    if let Some(content_type) = content_type {
        headers.push(("content-type", content_type));
    }
    Request {
        method: "POST".into(),
        target: PATH.into(),
        headers: Headers::from_raw(headers),
        body: body.as_bytes().to_vec(),
    }
}

fn comment(extra: Value) -> String {
    let mut body = json!({"conversation_id": CID, "txt": "Generated ordinary comment"});
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    body.to_string()
}

fn reason(body: &str) -> Option<&'static str> {
    request_reasoned(&req(body)).err()
}

/// Every refusal of the request's shape has its own reason, and each is
/// decided without the token or the database.
#[test]
fn every_shape_refusal_has_its_own_reason() {
    let agree = crate::votes::WIRE_AGREE;
    for (body, expected) in [
        ("{}".to_owned(), Some("shape_conversation_id")),
        ("[]".to_owned(), Some("shape_json")),
        ("{".to_owned(), Some("shape_json")),
        (comment(json!({})), None),
        (comment(json!({"vote": agree})), None),
        (comment(json!({"vote": null, "is_seed": null})), None),
        (comment(json!({"is_seed": false})), None),
        (comment(json!({"is_seed": "OFF"})), None),
        (
            comment(json!({"conversation_id": "a/b"})),
            Some("shape_conversation_id"),
        ),
        (
            comment(json!({"conversation_id": null})),
            Some("shape_conversation_id"),
        ),
        (
            comment(json!({"conversation_id": ""})),
            Some("shape_conversation_id"),
        ),
        // What Node answers 400 for stays Node's.
        (
            json!({"conversation_id": CID}).to_string(),
            Some("txt_invalid"),
        ),
        (comment(json!({"txt": null})), Some("txt_invalid")),
        (comment(json!({"txt": 7})), Some("txt_invalid")),
        (
            comment(json!({"txt": "x".repeat(998)})),
            Some("txt_invalid"),
        ),
        (
            comment(json!({"txt": "😀".repeat(499)})),
            Some("txt_invalid"),
        ),
        (comment(json!({"txt": ""})), Some("txt_empty")),
        (comment(json!({"txt": "   "})), Some("txt_empty")),
        (comment(json!({"txt": "a\u{0}b"})), Some("txt_nul")),
        (comment(json!({"vote": 2})), Some("vote_invalid")),
        (comment(json!({"vote": 0.5})), Some("vote_invalid")),
        (comment(json!({"vote": true})), Some("vote_invalid")),
        (
            comment(json!({"is_seed": " true "})),
            Some("is_seed_invalid"),
        ),
        // Node's order: the text, the vote, the seed flag, then the empty text.
        (
            comment(json!({"txt": 7, "vote": 2, "is_seed": "bad"})),
            Some("txt_invalid"),
        ),
        (
            comment(json!({"txt": "", "vote": 2, "is_seed": "bad"})),
            Some("vote_invalid"),
        ),
        (
            comment(json!({"txt": "", "is_seed": "bad"})),
            Some("is_seed_invalid"),
        ),
        (
            comment(json!({"txt": "", "is_seed": true})),
            Some("txt_empty"),
        ),
        (comment(json!({"is_seed": true})), Some("is_seed")),
        (comment(json!({"is_seed": 2})), Some("is_seed")),
        (comment(json!({"is_seed": "ON"})), Some("is_seed")),
    ] {
        assert_eq!(reason(&body), expected, "{body}");
    }
    let admitted = comment(json!({}));
    let mut r = req(&admitted);
    r.method = "GET".into();
    assert_eq!(request_reasoned(&r).err(), Some("shape_method"));
    let mut r = req(&admitted);
    r.target.push_str("?xid=external");
    assert_eq!(request_reasoned(&r).err(), Some("shape_query"));
    let mut r = req(&comment(json!({"txt": "x".repeat(900)})));
    r.body.extend(std::iter::repeat_n(b' ', MAX_BODY_BYTES));
    assert_eq!(request_reasoned(&r).err(), Some("shape_size"));
}

/// The text keeps Node's rule: at most 997 UTF-16 units, then leading and
/// trailing ASCII spaces removed and nothing else.
#[test]
fn text_length_and_trimming_are_nodes() {
    for (text, bytes) in [
        ("x".repeat(997), Some(997)),
        ("😀".repeat(498) + "x", Some(498 * 4 + 1)),
        ("  Generated trimmed text  ".to_owned(), Some(22)),
        ("\t".to_owned(), Some(1)),
        (" \u{a0}x ".to_owned(), Some(3)),
        ("x".repeat(998), None),
    ] {
        let parsed = request_reasoned(&req(&comment(json!({"txt": text}))));
        assert_eq!(
            parsed
                .as_ref()
                .ok()
                .map(|(_, comment)| comment.text.bytes()),
            bytes,
            "{} units",
            text.encode_utf16().count()
        );
    }
}

/// Each body key the browser clients send, one by one. `pid` and `agid` are
/// not parameters of this route in Node: whatever they hold, the request is
/// the request without them. `xid` selects another identity and is handed
/// back under its own reason; so are the profile keys that travel with it;
/// any other key is one no client sends.
#[test]
fn body_keys_the_clients_send_are_each_accounted_for() {
    let agree = crate::votes::WIRE_AGREE;
    let plain = comment(json!({"vote": agree}));
    let (cid, original) = request_reasoned(&req(&plain)).unwrap();
    for hint in [
        json!(0),
        json!(NO_PID),
        json!(999),
        json!("untrusted"),
        Value::Null,
        json!({"nested": [true]}),
    ] {
        for keys in [vec!["pid"], vec!["agid"], vec!["pid", "agid"]] {
            let mut body: Value = serde_json::from_str(&plain).unwrap();
            for key in keys {
                body[key] = hint.clone();
            }
            let (with_cid, with) = request_reasoned(&req(&body.to_string())).unwrap();
            assert_eq!(with_cid, cid);
            assert_eq!(with.vote, original.vote);
            assert_eq!(with.text.bytes(), original.text.bytes());
        }
    }
    // The jQuery client's body, and the alpha client's.
    for body in [
        json!({"txt": "Generated", "pid": NO_PID, "conversation_id": CID, "vote": agree, "agid": 1}),
        json!({"txt": "Generated", "conversation_id": CID, "pid": 4, "vote": agree}),
    ] {
        assert!(request_reasoned(&req(&body.to_string())).is_ok(), "{body}");
    }
    for (extra, expected) in [
        (json!({"xid": "external"}), "xid_key"),
        (json!({"xid": null}), "xid_key"),
        (json!({"xid": 3}), "xid_key"),
        (json!({"x_name": "Name"}), "xid_profile_key"),
        (
            json!({"x_profile_image_url": "https://example.invalid/a.png"}),
            "xid_profile_key",
        ),
        (json!({"x_email": "a@example.invalid"}), "xid_profile_key"),
        // The identity key decides the reason when the profile keys are there too.
        (
            json!({"xid": "external", "x_name": "Name", "unknown": 1}),
            "xid_key",
        ),
        (json!({"x_name": "Name", "unknown": 1}), "xid_profile_key"),
        (json!({"uid": 999}), "shape_keys"),
        (json!({"tid": 999}), "shape_keys"),
        (json!({"lang": "fr"}), "shape_keys"),
        (json!({"weight": 123}), "shape_keys"),
        (json!({"unknown": true}), "shape_keys"),
    ] {
        assert_eq!(reason(&comment(extra.clone())), Some(expected), "{extra}");
    }
}

/// The three forms the clients send (the command-line client, the `fetch`
/// client, and the jQuery client as XMLHttpRequest rewrites its charset) are
/// admitted; every other form stays Node's, and so does an encoded body.
#[test]
fn content_types_of_the_three_clients_are_admitted_and_no_other() {
    let body = comment(json!({}));
    for content_type in [
        "application/json",
        "application/json; charset=utf-8",
        "application/json; charset=UTF-8",
    ] {
        assert!(
            request_reasoned(&typed(&body, Some(content_type))).is_ok(),
            "{content_type}"
        );
        for encoding in ["gzip", "identity"] {
            let mut r = typed(&body, Some(content_type));
            r.headers = Headers::from_raw([
                ("x-forwarded-proto", "https"),
                ("content-type", content_type),
                ("content-encoding", encoding),
            ]);
            assert_eq!(request_reasoned(&r).err(), Some("shape_encoding"));
        }
    }
    for content_type in [
        Some("application/json;charset=UTF-8"),
        Some("application/json;charset=utf-8"),
        Some("application/json; charset=Utf-8"),
        Some("application/json; charset=\"utf-8\""),
        Some("Application/JSON"),
        Some("application/vnd.api+json"),
        Some("application/json; charset=utf-16"),
        Some("application/json; charset=utf-8; boundary=x"),
        Some("application/x-www-form-urlencoded"),
        Some("application/json; charset=iso-8859-1"),
        Some("application/json;"),
        Some("text/plain;charset=UTF-8"),
        Some(""),
        None,
    ] {
        assert_eq!(
            request_reasoned(&typed(&body, content_type)).err(),
            Some("shape_content_type"),
            "{content_type:?}"
        );
    }
}

/// Cookies neither authenticate nor disqualify: the jQuery client sends
/// whatever the browser holds for the site.
#[test]
fn a_cookie_changes_nothing_about_the_shape() {
    let body = comment(json!({}));
    let mut r = req(&body);
    r.headers = Headers::from_raw([
        ("x-forwarded-proto", "https"),
        ("content-type", "application/json"),
        ("cookie", "token2=generated; uid2=generated"),
    ]);
    assert!(request_reasoned(&r).is_ok());
}

/// Off for unset, empty and 0; live for 1; observe for observe; anything
/// else stops the process. Each role refuses the other's mode.
#[test]
fn the_switch_has_three_values_and_each_role_refuses_the_others_mode() {
    use crate::shadow::Role;
    for (value, expected) in [
        (None, Some(Switch::Off)),
        (Some(""), Some(Switch::Off)),
        (Some("0"), Some(Switch::Off)),
        (Some("1"), Some(Switch::Live)),
        (Some("observe"), Some(Switch::Observe)),
        (Some("true"), None),
        (Some("false"), None),
        (Some("on"), None),
        (Some("OBSERVE"), None),
        (Some(" 1"), None),
        (Some("2"), None),
    ] {
        assert_eq!(parse_switch(value).ok(), expected, "{value:?}");
    }
    for (role, switch, accepted) in [
        (Role::Main, Switch::Off, true),
        (Role::Main, Switch::Live, true),
        (Role::Main, Switch::Observe, false),
        (Role::Shadow, Switch::Off, true),
        (Role::Shadow, Switch::Live, false),
        (Role::Shadow, Switch::Observe, true),
    ] {
        assert_eq!(mode(role, switch).ok(), accepted.then_some(switch));
    }
}

/// The seed switch: off unless `1`, a startup error for any other value, and
/// refused beside `observe`, where seeds are observed without it.
#[test]
fn the_seed_switch_is_the_live_handlers_and_has_two_values() {
    for (value, expected) in [
        (None, Some(false)),
        (Some(""), Some(false)),
        (Some("0"), Some(false)),
        (Some("1"), Some(true)),
        (Some("true"), None),
        (Some("on"), None),
        (Some(" 1"), None),
        (Some("observe"), None),
    ] {
        assert_eq!(parse_seeds(value).ok(), expected, "{value:?}");
    }
    for (switch, seeds, expected) in [
        (Switch::Live, false, Some(false)),
        (Switch::Live, true, Some(true)),
        (Switch::Observe, false, Some(false)),
        (Switch::Observe, true, None),
    ] {
        assert_eq!(
            seeds_mode(switch, seeds).ok(),
            expected,
            "{switch:?} {seeds}"
        );
    }
}

/// A seed flag reaches admission only where seeds are accepted; elsewhere it
/// is handed back at the shape, as before.
#[test]
fn the_seed_flag_passes_the_shape_only_where_seeds_are_accepted() {
    let body = comment(json!({"is_seed": true}));
    assert_eq!(
        request_reasoned_with(&req(&body), false).err(),
        Some("is_seed")
    );
    let (_, parsed) = request_reasoned_with(&req(&body), true).unwrap();
    assert!(parsed.seed);
    let (_, plain) =
        request_reasoned_with(&req(&comment(json!({"is_seed": false}))), true).unwrap();
    assert!(!plain.seed);
    // The checks before it keep their order.
    assert_eq!(
        request_reasoned_with(&req(&comment(json!({"txt": "", "is_seed": true}))), true).err(),
        Some("txt_empty")
    );
}

/// `configure` in a process of its own, for each role and switch value: what
/// it builds, and that the shadow role's `observe` builds the observer, with
/// no pool that can write, under the live handler's own startup conditions
/// (`post_comments_observe_tests.rs` holds what the observer is).
#[test]
fn configure_builds_the_live_handler_only_in_the_main_role() {
    const CHILD: &str = "POLIS_COMMENT_CONFIGURE_TEST";
    if let Ok(role) = std::env::var(CHILD) {
        let role = if role == "shadow" {
            crate::shadow::Role::Shadow
        } else {
            crate::shadow::Role::Main
        };
        let before = db::WRITER_POOLS_BUILT.load(Ordering::SeqCst);
        let built = match configure(role, None) {
            Ok(Configured::Off) => "off".to_owned(),
            Ok(Configured::Live(_)) => "live".to_owned(),
            Ok(Configured::Observe(_)) => "observe".to_owned(),
            Err(error) => format!("error: {error}"),
        };
        println!(
            "configured={built};writers={}",
            db::WRITER_POOLS_BUILT.load(Ordering::SeqCst) - before
        );
        return;
    }
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let dir = std::env::temp_dir().join(format!("comment-configure-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("public.pem");
    std::fs::write(&key, rsa.public_key_to_pem().unwrap()).unwrap();
    let run = |role: &str, switch: Option<&str>, translation: Option<&str>, complete: bool| {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "post_comments::tests::configure_builds_the_live_handler_only_in_the_main_role",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, role);
        if let Some(switch) = switch {
            child.env("POLIS_API_POST_COMMENTS", switch);
        }
        if let Some(translation) = translation {
            child.env("SHOULD_USE_TRANSLATION_API", translation);
        }
        if complete {
            child
                .env(
                    "POLIS_API_POST_COMMENTS_DATABASE_URL",
                    "postgres://postgres@127.0.0.1:9/postgres",
                )
                .env("POLIS_API_DB_TRANSPORT", "loopback")
                .env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", &key)
                .env("POLIS_JWT_ISSUER", "fixture")
                .env("POLIS_JWT_AUDIENCE", "fixture")
                .env("POLIS_API_SHADOW_COMMENTS_MAX_PER_SECOND", "2");
        }
        let output = child.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        text.lines()
            .find(|line| line.contains("configured="))
            .map(|line| line[line.find("configured=").unwrap()..].to_owned())
            .unwrap_or(text)
    };
    for switch in [None, Some(""), Some("0")] {
        for role in ["main", "shadow"] {
            assert_eq!(run(role, switch, None, false), "configured=off;writers=0");
        }
    }
    // Live: the main role only, with every prerequisite stated.
    assert_eq!(
        run("main", Some("1"), Some("false"), true),
        "configured=live;writers=2"
    );
    for translation in [None, Some(""), Some("true"), Some("1")] {
        let built = run("main", Some("1"), translation, true);
        assert!(
            built.starts_with("configured=error: ")
                && built.contains("SHOULD_USE_TRANSLATION_API")
                && built.ends_with(";writers=0"),
            "{translation:?}: {built}"
        );
    }
    let built = run("main", Some("1"), Some("false"), false);
    assert!(
        built.starts_with("configured=error: ") && built.ends_with(";writers=0"),
        "{built}"
    );
    let built = run("shadow", Some("1"), Some("false"), true);
    assert!(
        built.contains("the shadow role never builds the live comment writer")
            && built.ends_with(";writers=0"),
        "{built}"
    );
    // Observe: the shadow role only, with every prerequisite of the live
    // handler stated, and no pool that can write.
    assert_eq!(
        run("shadow", Some("observe"), Some("false"), true),
        "configured=observe;writers=0"
    );
    for (translation, complete) in [(None, true), (Some("true"), true), (Some("false"), false)] {
        let built = run("shadow", Some("observe"), translation, complete);
        assert!(
            built.starts_with("configured=error: ") && built.ends_with(";writers=0"),
            "{translation:?} {complete}: {built}"
        );
    }
    let built = run("main", Some("observe"), Some("false"), true);
    assert!(
        built.contains("accepted only by the shadow role") && built.ends_with(";writers=0"),
        "{built}"
    );
    for role in ["main", "shadow"] {
        for other in ["true", "on", "2", "live", "OBSERVE"] {
            let built = run(role, Some(other), Some("false"), true);
            assert!(
                built.contains("must be unset, 0, 1 or observe") && built.ends_with(";writers=0"),
                "{role} {other}: {built}"
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn unsigned(claims: Value) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    format!(
        "Bearer e30.{}.signature",
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

/// A refused token's reason is a label read from its unverified payload.
#[test]
fn a_refused_token_is_named_by_its_kind() {
    for (claims, expected) in [
        (
            json!({"uid":3,"pid":2,"conversation_id":CID,"anonymous_participant":true}),
            "token_refused",
        ),
        (
            json!({"uid":3,"pid":2,"conversation_id":"2another","anonymous_participant":true}),
            "token_other_conversation",
        ),
        (
            json!({"uid":3,"pid":2,"conversation_id":"2another","standard_user_participant":true,"oidc_sub":"s"}),
            "token_other_conversation",
        ),
        (
            json!({"uid":3,"pid":2,"conversation_id":CID,"xid_participant":true,"xid":"x"}),
            "token_xid",
        ),
        (
            json!({"uid":3,"pid":2,"conversation_id":"2another","xid_participant":true,"xid":"x"}),
            "token_xid",
        ),
        (
            json!({"iss":"https://issuer.invalid/","sub":"account","aud":"users"}),
            "token_oidc",
        ),
    ] {
        assert_eq!(
            token_reason(&unsigned(claims.clone()), CID),
            expected,
            "{claims}"
        );
    }
    for raw in ["Bearer broken", "Basic secret", ""] {
        assert_eq!(token_reason(raw, CID), "token_refused");
    }
}

/// A text marker with characters JSON escapes and no word in it, to look
/// for in output.
pub(crate) const MARKER: &str = "kq7Xw93-zvJ4\"hT2q\\Lm8Rw-ZZ41pfe8";

/// True when `output` holds the marker, its JSON-escaped form, or any eight
/// consecutive characters of either.
pub(crate) fn leaks(output: &str) -> bool {
    let escaped = serde_json::to_string(MARKER).unwrap();
    [MARKER, escaped.as_str()].iter().any(|form| {
        form.as_bytes()
            .windows(8)
            .any(|window| output.contains(std::str::from_utf8(window).unwrap()))
    })
}

/// Set in a child process to make the write panic, formatting what it holds:
/// `panic` before anything is sent, `between` after the comment's insert and
/// before the author's vote.
const PANIC_IN_WRITE: &str = "POLIS_COMMENT_TEST_PANIC_IN_WRITE";

fn panic_requested(at: &str) -> bool {
    std::env::var(PANIC_IN_WRITE).is_ok_and(|requested| requested == at)
}

/// A panic in the dispatched write, formatting every value in scope the way
/// a careless `expect` or `dbg!` would.
pub(super) fn panic_point(writable: &Writable) {
    if panic_requested("panic") {
        panic!(
            "forced panic in the comment write: {writable:?} {:?} {:#?}",
            writable.row(),
            writable.row().text
        );
    }
}

/// A panic with the comment inserted and its author's vote not yet sent.
pub(super) fn panic_between(writable: &Writable) {
    if panic_requested("between") {
        panic!("forced panic between the comment and its vote: {writable:?}");
    }
}

/// Everything the handler holds of a request, formatted: the text is a byte
/// count in each.
#[test]
fn nothing_the_handler_holds_formats_the_text() {
    let body = comment(json!({"txt": MARKER, "vote": crate::votes::WIRE_AGREE}));
    let (_, parsed) = request_reasoned(&req(&body)).unwrap();
    let admitted = Admitted {
        seed: false,
        zid: 1,
        pid: 2,
        uid: 3,
        active: true,
        strict: false,
        existing: None,
    };
    let mut printed = format!("{parsed:?} {parsed:#?}");
    for strict in [false, true] {
        let decision = decide(
            &Admitted {
                seed: false,
                strict,
                ..admitted.clone()
            },
            parsed.text.clone(),
            parsed.vote,
        );
        printed.push_str(&format!("{decision:?} {decision:#?}"));
        let prepared = Prepared {
            decision: decision.clone(),
            person: Some(NewPerson::Anonymous),
            admission: Duration::ZERO,
        };
        printed.push_str(&format!("{prepared:?} {:?}", decision.live()));
    }
    assert!(!leaks(&printed), "{printed}");
    assert!(printed.contains(&format!("CommentText({} bytes)", MARKER.len())));
}

/// A panic that formats what the handler holds prints no payload: run in a
/// child process, with everything it writes captured.
#[test]
fn a_panic_while_holding_a_comment_prints_no_text() {
    const CHILD: &str = "POLIS_COMMENT_PANIC_TEST";
    if std::env::var_os(CHILD).is_some() {
        let body = comment(json!({"txt": MARKER}));
        let parsed = request_reasoned(&req(&body)).unwrap();
        // The default panic hook prints the message of `expect`: the Debug
        // form of the error it was given.
        let refused: Result<(), _> = std::hint::black_box(Err(parsed));
        refused.expect("forced panic while holding a parsed comment");
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "post_comments::tests::a_panic_while_holding_a_comment_prints_no_text",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "the child must have panicked");
    assert!(
        printed.contains("forced panic while holding a parsed comment")
            && printed.contains("CommentText("),
        "the panic was not captured: {printed}"
    );
    assert!(!leaks(&printed), "{printed}");
}

#[cfg(feature = "db-tests")]
pub(crate) mod database {
    use super::*;
    use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
    use polis_queue_adapter::jobs::transport::Connector;
    use postgres::NoTls;

    /// A database of this test's own, built from the migrations that make
    /// the tables a comment touches: the first, the vote rule, the vote
    /// priority column, the original id column and the comment-number
    /// trigger that holds its lock to commit. In the second pass of the suite the tables take the shape of
    /// an installation older than the migrations as they are created.
    pub(crate) struct Database {
        admin: Client,
        name: String,
        pub(crate) config: postgres::Config,
    }

    impl Database {
        pub(crate) fn new(label: &str) -> Self {
            let mut config: postgres::Config = std::env::var("POLIS_API_TEST_DATABASE_URL")
                .unwrap()
                .parse()
                .unwrap();
            let mut admin = config.connect(NoTls).unwrap();
            let name = format!("post_comments_{label}_{}", std::process::id());
            admin
                .batch_execute(&format!("CREATE DATABASE {name}"))
                .unwrap();
            config.dbname(&name);
            let db = Self {
                admin,
                name,
                config,
            };
            let mut c = db.connect();
            for migration in [
                include_str!("../../../server/postgres/migrations/000000_initial.sql"),
                include_str!("../../../server/postgres/migrations/000006_update_votes_rule.sql"),
                include_str!("../../../server/postgres/migrations/000008_add_comment_priority.sql"),
                include_str!("../../../server/postgres/migrations/000016_add_orig_id.sql"),
                include_str!(
                    "../../../server/postgres/migrations/000042_tid_auto_transaction_lock.sql"
                ),
            ] {
                c.batch_execute(migration).unwrap();
            }
            c.batch_execute(
                "ALTER TABLE conversations ADD treevite_enabled boolean DEFAULT false;
                 ALTER TABLE conversations ADD xid_required boolean NOT NULL DEFAULT false;
                 CREATE OR REPLACE FUNCTION now_as_millis() RETURNS bigint LANGUAGE sql
                 AS 'SELECT 1700000000000::bigint';",
            )
            .unwrap();
            db.seed(&mut c, 2);
            db
        }

        pub(crate) fn connect(&self) -> Client {
            self.config.connect(NoTls).unwrap()
        }

        /// The conversation of the recordings: its owner (uid 1, pid 0), a
        /// member on a site of their own (uid 2, pid 1), a participant (uid
        /// 3, pid 2), a user on the owner's site (uid 100004, pid 3), a user
        /// with no membership (uid 100005), and
        /// `comments` existing comments numbered from 0.
        pub(crate) fn seed(&self, c: &mut Client, comments: i32) {
            c.batch_execute(
                "TRUNCATE users, conversations, participants, comments, zinvites,
                     notification_tasks, votes, votes_latest_unique CASCADE;
                 INSERT INTO users(uid, site_id) VALUES (1, 'p027-owner'), (2, 'generated-admin'),
                     (3, 'generated-participant'), (100004, 'p027-owner'),
                     (100005, 'generated-first-standard');
                 INSERT INTO conversations(zid, owner, is_active) VALUES (1, 1, true), (2, 1, true);
                 INSERT INTO zinvites(zid, zinvite) VALUES (1, '2p027generated'), (2, '2p027foreign');
                 ALTER TABLE participants DISABLE TRIGGER USER;
                 INSERT INTO participants(zid, uid, pid) VALUES (1, 1, 0), (1, 2, 1), (1, 3, 2), (1, 100004, 3);
                 ALTER TABLE participants ENABLE TRIGGER USER;",
            )
            .unwrap();
            for tid in 0..comments {
                c.execute(
                    "INSERT INTO comments(zid, pid, uid, txt) VALUES (1, 2, 3, $1)",
                    &[&format!("Generated existing {tid}")],
                )
                .unwrap();
            }
        }
    }

    impl Drop for Database {
        fn drop(&mut self) {
            self.admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
                .unwrap();
        }
    }

    pub(crate) struct Fixture {
        pub(crate) app: Arc<App>,
        pub(crate) key: EncodingKey,
    }

    pub(crate) fn app_config() -> config::Config {
        config::Config {
            listen: String::new(),
            math_env: "generated".into(),
            cache_size: 10,
            pca_cache_size: 10,
            pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
            dev_mode: false,
            use_network_host: false,
            production: true,
            pool: read_limits(),
        }
    }

    /// The live comment handler on `db`, with a signing key of its own.
    pub(crate) fn writer(db: &Database, admins: Vec<i32>) -> (Writer, EncodingKey) {
        writer_with(db, admins, writer_limits())
    }

    /// As `writer`, with other bounds on the insert's pool.
    pub(crate) fn writer_with(
        db: &Database,
        admins: Vec<i32>,
        insert_limits: db::Limits,
    ) -> (Writer, EncodingKey) {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        (
            writer_on(
                &db.config,
                &rsa.public_key_to_pem().unwrap(),
                admins,
                insert_limits,
            ),
            EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap(),
        )
    }

    /// The live comment handler on any database, verifying tokens with
    /// `public_pem` (issuer and audience `fixture`).
    pub(crate) fn writer_on(
        config: &postgres::Config,
        public_pem: &[u8],
        admins: Vec<i32>,
        insert_limits: db::Limits,
    ) -> Writer {
        let connector = || Connector::Plain(Box::new(config.clone()));
        let mut writer = Writer {
            conversations: post_votes::Conversations::of(&[CID]),
            config_digest: String::new(),
            wait: false,
            budget: insert_limits.statement_timeout,
            pool: db::Pool::writer(connector(), insert_limits),
            reads: db::Pool::new(connector(), read_limits()),
            background: Background::new(db::Pool::writer(connector(), background_limits())),
            verifier: participant::Verifier::new(public_pem, "fixture", "fixture").unwrap(),
            admins,
            seeds: false,
            email: None,
            identity: false,
            first_contact: None,
            reasons: Mutex::default(),
        };
        writer.refresh_config_digest();
        writer
    }

    pub(crate) fn waiting_writer_on(config: &postgres::Config, public_pem: &[u8]) -> Writer {
        Writer::new(
            |_| Ok(Connector::Plain(Box::new(config.clone()))),
            participant::Verifier::new(public_pem, "fixture", "fixture").unwrap(),
            vec![],
            true,
            false,
        )
        .unwrap()
    }

    /// The insert pool's bounds with a statement bound no test reaches, for
    /// the tests that hold an insert at the comment-number lock.
    pub(crate) fn patient_insert_limits() -> db::Limits {
        db::Limits {
            statement_timeout: Duration::from_secs(60),
            ..writer_limits()
        }
    }

    /// Lets this database's comment inserts wait for the comment-number lock
    /// as long as it is held: the trigger runs before the comment-number
    /// trigger (by name) and lifts the pool's lock bound for the statement.
    pub(crate) const PATIENT_INSERTS: &str =
        "CREATE FUNCTION patient() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN PERFORM set_config('lock_timeout', '0', true); RETURN NEW; END $$;
         CREATE TRIGGER a_patient BEFORE INSERT ON comments
         FOR EACH ROW EXECUTE FUNCTION patient();";

    /// Another writer holding conversation `zid`'s comment-number lock.
    pub(crate) fn hold_comment_number_lock(config: &postgres::Config, zid: i32) -> Client {
        let mut holder = config.connect(NoTls).unwrap();
        holder
            .batch_execute(&format!(
                "BEGIN; SELECT pg_advisory_xact_lock(873791984, {zid});"
            ))
            .unwrap();
        holder
    }

    pub(crate) fn fixture_of(db: &Database, writer: Writer, key: EncodingKey) -> Fixture {
        let mut app = App::new(
            &app_config(),
            db::Pool::new(Connector::Plain(Box::new(db.config.clone())), read_limits()),
        );
        app.post_comments = Some(writer);
        Fixture {
            app: Arc::new(app),
            key,
        }
    }

    pub(crate) fn setup_with(db: &Database, admins: Vec<i32>) -> Fixture {
        let (writer, key) = writer(db, admins);
        fixture_of(db, writer, key)
    }

    pub(crate) fn setup(db: &Database) -> Fixture {
        setup_with(db, vec![])
    }

    /// The participant's token: uid 3, pid 2, this conversation.
    pub(crate) fn member() -> Value {
        json!({"uid":3,"pid":2,"conversation_id":CID,"sub":"anon:3","iss":"fixture",
            "aud":"fixture","iat":1600000000_u64,"exp":4100000000_u64,
            "anonymous_participant":true})
    }

    pub(crate) fn standard(uid: i32, pid: i32) -> Value {
        json!({"uid":uid,"pid":pid,"conversation_id":CID,"sub":"user:generated-standard",
            "iss":"fixture","aud":"fixture","iat":1600000000_u64,"exp":4100000000_u64,
            "standard_user_participant":true,"oidc_sub":"generated-standard"})
    }

    pub(crate) fn bearer(key: &EncodingKey, claims: &Value) -> String {
        format!(
            "Bearer {}",
            encode(&Header::new(Algorithm::RS256), claims, key).unwrap()
        )
    }

    pub(crate) fn signed(key: &EncodingKey, claims: &Value, body: &str) -> Request {
        let mut r = req(body);
        r.headers = Headers::from_raw([
            ("host", "localhost:5000"),
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            ("authorization", &bearer(key, claims)),
        ]);
        r
    }

    pub(crate) fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
    }

    pub(crate) fn body_of(out: &Outgoing) -> String {
        match &out.body {
            crate::http::Body::Empty => String::new(),
            crate::http::Body::Fixed(bytes) => String::from_utf8(bytes.clone()).unwrap(),
            crate::http::Body::Chunked(chunks) => String::from_utf8(chunks.concat()).unwrap(),
        }
    }

    /// The durable tables a comment can touch, as text, for "nothing was
    /// written" comparisons.
    pub(crate) fn snapshot(c: &mut Client) -> Vec<String> {
        [
            "users",
            "conversations",
            "participants",
            "participants_extended",
            "comments",
            "notification_tasks",
            "votes",
            "votes_latest_unique",
            "zinvites",
            "xids",
        ]
        .iter()
        .map(|table| {
            c.query_one(
                &format!("select coalesce(json_agg(t order by t::text),'[]')::text from {table} t"),
                &[],
            )
            .unwrap()
            .get(0)
        })
        .collect()
    }

    /// Waits for the notification lane to finish what it was given.
    pub(crate) fn settle(rt: &tokio::runtime::Runtime, app: &App) {
        let lane = &app.post_comments.as_ref().unwrap().background;
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while lane.admitted.available_permits() != BACKGROUND_MAX_PENDING {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("notification work did not finish");
        });
    }

    pub(crate) fn send(
        rt: &tokio::runtime::Runtime,
        fixture: &Fixture,
        claims: &Value,
        body: &str,
    ) -> Outgoing {
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(&fixture.key, claims, body),
        ));
        settle(rt, &fixture.app);
        out
    }

    fn count(c: &mut Client, sql: &str) -> i64 {
        c.query_one(sql, &[]).unwrap().get(0)
    }

    fn marked(out: &Outgoing, how: &str) -> bool {
        let marks: Vec<&str> = out
            .headers
            .iter()
            .filter(|(k, _)| k == "X-Polis-Comment-Dispatch")
            .map(|(_, v)| v.as_str())
            .collect();
        out.status == 502 && marks == [how]
    }

    /// Handed back before the write was dispatched.
    fn handed_back(out: &Outgoing) -> bool {
        marked(out, "not-started")
    }

    /// Handed back after the database refused the write: nothing is stored.
    fn refused_by_database(out: &Outgoing) -> bool {
        marked(out, "refused")
    }

    /// A moderator's seed with the seed switch on: Node's reply and Node's row
    /// (approved on arrival and marked a seed), the notification task, and
    /// the author's vote only when the request carries one. A member's seed
    /// flag is ignored, as Node ignores it. A moderator's comment without the
    /// flag, and a seed in a conversation with strict moderation, are handed
    /// back with nothing written; with the switch off, so is every seed.
    #[test]
    fn a_moderators_seed_is_stored_as_node_stores_it_behind_its_switch() {
        let db = Database::new("seeds");
        let mut c = db.connect();
        let rt = runtime();
        let (mut seeding, key) = writer(&db, vec![]);
        seeding.seeds = true;
        let fixture = fixture_of(&db, seeding, key);
        let mut owner = member();
        owner["uid"] = json!(1);
        owner["pid"] = json!(0);
        owner["sub"] = json!("anon:1");
        let columns = |c: &mut Client, tid: i32| {
            let row = c
                .query_one(
                    "select pid, uid, mod, active, is_seed, velocity, anon, lang
                     from comments where zid = 1 and tid = $1",
                    &[&tid],
                )
                .unwrap();
            (
                row.get::<_, i32>(0),
                row.get::<_, i32>(1),
                row.get::<_, i32>(2),
                row.get::<_, bool>(3),
                row.get::<_, bool>(4),
                row.get::<_, Option<f32>>(5),
                row.get::<_, bool>(6),
                row.get::<_, Option<String>>(7),
            )
        };
        // The owner's seed, with no vote: none is stored.
        let out = send(
            &rt,
            &fixture,
            &owner,
            &comment(json!({"txt": "Generated seed", "is_seed": true})),
        );
        assert_eq!(out.status, 200);
        assert_eq!(body_of(&out), r#"{"tid":2,"currentPid":0}"#);
        assert_eq!(
            columns(&mut c, 2),
            (0, 1, 1, true, true, Some(1.0), false, None)
        );
        assert_eq!(count(&mut c, "select count(*) from votes"), 0);
        assert_eq!(
            count(
                &mut c,
                "select count(*) from notification_tasks where zid = 1 and modified = 1700000000000"
            ),
            1
        );
        // A user on the owner's site moderates too; the vote it carries is
        // stored through the convention, as for any comment.
        let out = send(
            &rt,
            &fixture,
            &standard(100004, 3),
            &comment(
                json!({"txt": "Generated seed with a vote", "is_seed": true, "vote": crate::votes::WIRE_AGREE}),
            ),
        );
        assert_eq!(out.status, 200);
        assert_eq!(body_of(&out), r#"{"tid":3,"currentPid":3}"#);
        assert_eq!(
            columns(&mut c, 3),
            (3, 100004, 1, true, true, Some(1.0), false, None)
        );
        let stored: Vec<Option<VoteChoice>> = c
            .query(
                "select vote from votes where zid = 1 and pid = 3 and tid = 3",
                &[],
            )
            .unwrap()
            .iter()
            .map(|row| {
                StorageConvention::CURRENT.decode(row.get::<_, Option<i16>>(0).map(i32::from))
            })
            .collect();
        assert_eq!(stored, [Some(VoteChoice::Agree)]);
        // A member's flag is ignored: an ordinary comment.
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated ignored flag", "is_seed": true})),
        );
        assert_eq!(out.status, 200);
        assert_eq!(
            columns(&mut c, 4),
            (2, 3, 0, true, false, Some(1.0), false, None)
        );
        // A seed's text already stored is Node's 409, as for any comment.
        let again = send(
            &rt,
            &fixture,
            &owner,
            &comment(json!({"txt": "Generated seed", "is_seed": true})),
        );
        assert_eq!(again.status, 409);
        // Nothing written for what stays Node's.
        let before = snapshot(&mut c);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(
                &fixture.key,
                &owner,
                &comment(json!({"txt": "Generated moderator comment"})),
            ),
        ));
        assert!(handed_back(&out));
        assert_eq!(writer.counted("moderator"), 1);
        c.batch_execute("UPDATE conversations SET strict_moderation = true WHERE zid = 1")
            .unwrap();
        let before_strict = snapshot(&mut c);
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(
                &fixture.key,
                &owner,
                &comment(json!({"txt": "Generated strict seed", "is_seed": true})),
            ),
        ));
        assert!(handed_back(&out));
        assert_eq!(writer.counted("strict_moderation"), 1);
        assert_eq!(snapshot(&mut c), before_strict);
        c.batch_execute("UPDATE conversations SET strict_moderation = false WHERE zid = 1")
            .unwrap();
        assert_eq!(snapshot(&mut c), before);
        // The switch off: the owner's seed is handed back at its shape.
        let off = setup(&db);
        let out = rt.block_on(route::handle(
            off.app.clone(),
            signed(
                &off.key,
                &owner,
                &comment(json!({"txt": "Generated seed with the switch off", "is_seed": true})),
            ),
        ));
        assert!(handed_back(&out));
        assert_eq!(
            off.app.post_comments.as_ref().unwrap().counted("is_seed"),
            1
        );
        assert_eq!(snapshot(&mut c), before);
        drop(off);
        drop(fixture);
        drop(rt);
    }

    /// An ordinary comment by a member: Node's reply, Node's row, Node's two
    /// best-effort writes, and no vote the request did not carry.
    #[test]
    fn a_members_comment_is_stored_as_node_stores_it() {
        let db = Database::new("stored");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        c.batch_execute("UPDATE participants SET last_interaction = 5, nsli = 3 WHERE uid = 3")
            .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "  Generated stored comment  ", "pid": NO_PID, "agid": 1})),
        );
        assert_eq!(out.status, 200);
        assert_eq!(body_of(&out), r#"{"tid":2,"currentPid":2}"#);
        let row = c
            .query_one(
                "select pid, uid, txt, velocity, active, mod, anon, is_seed, lang,
                 lang_confidence, created, is_meta from comments where zid = 1 and tid = 2",
                &[],
            )
            .unwrap();
        assert_eq!(row.get::<_, i32>(0), 2);
        assert_eq!(row.get::<_, i32>(1), 3);
        assert_eq!(row.get::<_, String>(2), "Generated stored comment");
        assert_eq!(row.get::<_, Option<f32>>(3), Some(1.0));
        assert!(row.get::<_, bool>(4));
        assert_eq!(row.get::<_, i32>(5), 0);
        assert!(!row.get::<_, bool>(6));
        assert!(!row.get::<_, bool>(7));
        assert_eq!(row.get::<_, Option<String>>(8), None);
        assert_eq!(row.get::<_, Option<f32>>(9), None);
        assert_eq!(row.get::<_, Option<i64>>(10), Some(1700000000000));
        assert!(!row.get::<_, bool>(11));
        assert_eq!(count(&mut c, "select count(*) from votes"), 0);
        assert_eq!(count(&mut c, "select count(*) from votes_latest_unique"), 0);
        assert_eq!(
            count(
                &mut c,
                "select count(*) from notification_tasks where zid = 1 and modified = 1700000000000"
            ),
            1
        );
        let touched = c
            .query_one(
                "select last_interaction, nsli from participants where zid = 1 and uid = 3",
                &[],
            )
            .unwrap();
        assert_eq!(touched.get::<_, i64>(0), 1700000000000);
        assert_eq!(touched.get::<_, i16>(1), 0);
        // The same text again is Node's 409, and a closed conversation its
        // 403; the duplicate is answered first.
        let again = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated stored comment"})),
        );
        assert_eq!(again.status, 409);
        assert_eq!(
            body_of(&again),
            r#"{"error":"polis_err_post_comment_duplicate","message":"polis_err_post_comment_duplicate","status":409}"#
        );
        c.batch_execute("UPDATE conversations SET is_active = false WHERE zid = 1")
            .unwrap();
        let before = snapshot(&mut c);
        let closed_duplicate = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated stored comment"})),
        );
        assert_eq!(closed_duplicate.status, 409);
        let closed = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated closed"})),
        );
        assert_eq!(closed.status, 403);
        assert_eq!(
            body_of(&closed),
            r#"{"error":"polis_err_conversation_is_closed","message":"polis_err_conversation_is_closed","status":403}"#
        );
        assert_eq!(snapshot(&mut c), before);
        drop(fixture);
        drop(rt);
    }

    /// The author's vote: stored only when the request carries one, after
    /// the comment, with the value the vote convention gives for the choice,
    /// weight 0 and no priority, and the latest-vote row the table's rule
    /// keeps. Each wire value Node accepts is read as the same choice.
    #[test]
    fn the_authors_vote_is_stored_through_the_convention() {
        let db = Database::new("author_vote");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        for (index, choice) in [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass]
            .into_iter()
            .enumerate()
        {
            let out = send(
                &rt,
                &fixture,
                &member(),
                &comment(json!({"txt": format!("Generated voted {index}"), "vote": choice.wire()})),
            );
            assert_eq!(out.status, 200);
            let tid = 2 + index as i32;
            assert_eq!(body_of(&out), format!(r#"{{"tid":{tid},"currentPid":2}}"#));
            let history = c
                .query(
                    "select vote, weight_x_32767, high_priority, created from votes
                     where zid = 1 and pid = 2 and tid = $1",
                    &[&tid],
                )
                .unwrap();
            assert_eq!(history.len(), 1, "{choice:?}");
            let stored = history[0].get::<_, Option<i16>>(0).map(i32::from);
            assert_eq!(stored, contract::author_vote(Some(choice)));
            assert_eq!(StorageConvention::CURRENT.decode(stored), Some(choice));
            assert_eq!(history[0].get::<_, Option<i16>>(1), Some(0));
            assert!(!history[0].get::<_, bool>(2));
            assert_eq!(history[0].get::<_, Option<i64>>(3), Some(1700000000000));
            let latest = c
                .query(
                    "select vote, modified from votes_latest_unique
                     where zid = 1 and pid = 2 and tid = $1",
                    &[&tid],
                )
                .unwrap();
            assert_eq!(latest.len(), 1);
            assert_eq!(latest[0].get::<_, Option<i16>>(0).map(i32::from), stored);
        }
        // Node's integer parser reads a prefix; a null vote is no vote.
        let pass = VoteChoice::Pass.wire();
        for (text, vote, expected) in [
            (
                "prefix",
                json!(format!("{pass}suffix")),
                Some(VoteChoice::Pass),
            ),
            (
                "fraction",
                json!(format!("{pass}.9")),
                Some(VoteChoice::Pass),
            ),
            ("null", Value::Null, None),
        ] {
            let out = send(
                &rt,
                &fixture,
                &member(),
                &comment(json!({"txt": format!("Generated {text}"), "vote": vote})),
            );
            assert_eq!(out.status, 200, "{text}");
            let tid: i32 = serde_json::from_str::<Value>(&body_of(&out)).unwrap()["tid"]
                .as_i64()
                .unwrap() as i32;
            let stored: Vec<Option<VoteChoice>> = c
                .query("select vote from votes where zid = 1 and tid = $1", &[&tid])
                .unwrap()
                .iter()
                .map(|row| {
                    StorageConvention::CURRENT.decode(row.get::<_, Option<i16>>(0).map(i32::from))
                })
                .collect();
            assert_eq!(stored, expected.map(Some).into_iter().collect::<Vec<_>>());
        }
        drop(fixture);
        drop(rt);
    }

    /// The handler's own write of the author's vote, from the choice, under
    /// each of the two storage conventions: the value stored is that
    /// convention's for the choice, and reads back as the choice under that
    /// convention and no other (but for pass, which both store alike). One of
    /// the two conventions has other numbers than the wire, so a write that
    /// stored the wire value in place of the convention's fails here; the
    /// test through the route cannot see that while the current convention
    /// and the wire give the same numbers.
    #[test]
    fn the_authors_vote_follows_either_storage_convention() {
        let db = Database::new("conventions");
        let mut c = db.connect();
        let current = StorageConvention::CURRENT;
        // The other convention's agree value is this one's disagree value.
        let other = StorageConvention {
            agree: current.encode(VoteChoice::Disagree),
        };
        assert_ne!(current.agree, other.agree);
        let choices = [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass];
        // Exactly one of the two stores agree and disagree as other numbers
        // than the wire's.
        let unlike_the_wire = |convention: StorageConvention| {
            choices
                .iter()
                .any(|choice| convention.encode(*choice) != i32::from(choice.wire()))
        };
        assert_ne!(unlike_the_wire(current), unlike_the_wire(other));
        // A row the handler may write: the participant's, in the open
        // conversation that is not strict.
        let Live::Write(row) = decide(
            &Admitted {
                seed: false,
                zid: 1,
                pid: 2,
                uid: 3,
                active: true,
                strict: false,
                existing: None,
            },
            CommentText::new("unused".into()),
            None,
        )
        .live() else {
            panic!("an open conversation that is not strict is written");
        };
        let mut tid = 100;
        for (convention, opposite) in [(current, other), (other, current)] {
            for choice in choices {
                tid += 1;
                author_vote_under(&mut c, &row, tid, choice, convention).unwrap();
                for table in ["votes", "votes_latest_unique"] {
                    let read = c
                        .query_one(
                            &format!(
                                "select vote from {table} where zid = 1 and pid = 2 and tid = $1"
                            ),
                            &[&tid],
                        )
                        .unwrap()
                        .get::<_, Option<i16>>(0)
                        .map(i32::from);
                    assert_eq!(read, Some(convention.encode(choice)), "{table} {choice:?}");
                    assert_eq!(convention.decode(read), Some(choice), "{table}");
                    assert_eq!(
                        opposite.decode(read) == Some(choice),
                        choice == VoteChoice::Pass,
                        "{table} {choice:?}"
                    );
                }
            }
        }
        // The live path writes under the current convention, the value the
        // comment contract gives for the choice.
        for choice in choices {
            tid += 1;
            author_vote(&mut c, &row, tid, choice).unwrap();
            let read = c
                .query_one(
                    "select vote from votes where zid = 1 and pid = 2 and tid = $1",
                    &[&tid],
                )
                .unwrap()
                .get::<_, Option<i16>>(0)
                .map(i32::from);
            assert_eq!(read, contract::author_vote(Some(choice)));
            assert_eq!(read, Some(current.encode(choice)));
        }
        assert_eq!(contract::author_vote(None), None);
        // A closed conversation refuses the vote under any convention.
        c.batch_execute("UPDATE conversations SET is_active = false WHERE zid = 1")
            .unwrap();
        assert!(author_vote_under(&mut c, &row, tid + 1, VoteChoice::Agree, other).is_err());
        assert_eq!(
            c.query_one(
                "select count(*) from votes where zid = 1 and tid = $1",
                &[&(tid + 1)]
            )
            .unwrap()
            .get::<_, i64>(0),
            0
        );
    }

    /// The comment and its author's vote are one transaction. A vote that
    /// fails after the comment's insert rolls both back: nothing is stored,
    /// and the request is handed back to Node, marked as refused by the
    /// database, so that Node answers it in its own way. No comment is left
    /// without its author's vote by this handler.
    #[test]
    fn a_failed_authors_vote_stores_nothing_and_is_handed_back() {
        let db = Database::new("vote_failure");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let body = comment(json!({
            "txt": "Generated with a failing vote", "vote": crate::votes::WIRE_AGREE
        }));
        for (code, reason) in [
            ("XX000", "author_vote_refused"),
            ("55P03", "author_vote_lock_timeout"),
            ("57014", "author_vote_canceled"),
        ] {
            c.batch_execute(&format!(
                "CREATE FUNCTION vote_fault() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'generated vote failure' USING ERRCODE='{code}'; END $$;
                 CREATE TRIGGER vote_fault BEFORE INSERT ON votes
                 FOR EACH ROW EXECUTE FUNCTION vote_fault();"
            ))
            .unwrap();
            let before = snapshot(&mut c);
            let out = send(&rt, &fixture, &member(), &body);
            assert!(refused_by_database(&out), "{code}: {}", out.status);
            assert_eq!(writer.counted(reason), 1, "{code}");
            assert_eq!(snapshot(&mut c), before, "{code}: something was stored");
            c.batch_execute("DROP FUNCTION vote_fault() CASCADE")
                .unwrap();
        }
        // The same request once the vote can be stored: both rows, together.
        let out = send(&rt, &fixture, &member(), &body);
        assert_eq!(out.status, 200);
        assert_eq!(
            count(
                &mut c,
                "select count(*) from comments m join votes v using (zid, tid)
                 where m.txt = 'Generated with a failing vote'"
            ),
            1
        );
        drop(fixture);
        drop(rt);
    }

    /// The transaction's statements share the insert pool's one second. An
    /// insert that used most of it leaves the vote's statements the rest, so
    /// a vote the database then cannot store in time is refused, rolled back
    /// with its comment and handed back before the reply deadline answers
    /// "unknown". With a second for each statement the refusal would come
    /// after the deadline, as a 500 with nothing stored.
    #[test]
    fn a_slow_vote_after_a_slow_insert_is_handed_back_before_the_reply_deadline() {
        let db = Database::new("shared_second");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        // The insert takes 0.7 s of the second; the vote's insert never ends.
        c.batch_execute(
            "CREATE FUNCTION slow_insert() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM pg_sleep(0.7); RETURN NEW; END $$;
             CREATE TRIGGER slow_insert BEFORE INSERT ON comments
             FOR EACH ROW EXECUTE FUNCTION slow_insert();
             CREATE FUNCTION slow_vote() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM pg_sleep(30); RETURN NEW; END $$;
             CREATE TRIGGER slow_vote BEFORE INSERT ON votes
             FOR EACH ROW EXECUTE FUNCTION slow_vote();",
        )
        .unwrap();
        let body = comment(json!({
            "txt": "Generated slow insert and slower vote", "vote": crate::votes::WIRE_AGREE
        }));
        let before = snapshot(&mut c);
        let started = std::time::Instant::now();
        let out = send(&rt, &fixture, &member(), &body);
        let elapsed = started.elapsed();
        assert!(
            refused_by_database(&out),
            "{} after {elapsed:?}",
            out.status
        );
        assert!(elapsed < DISPATCH_DEADLINE, "{elapsed:?}");
        assert_eq!(writer.counted("author_vote_canceled"), 1);
        assert_eq!(snapshot(&mut c), before);
        drop(fixture);
        drop(rt);
    }

    /// Node's vote function reads the conversation again and refuses a
    /// closed one. Inside the transaction that refusal rolls the comment
    /// back too: nothing is stored and the request is handed back.
    #[test]
    fn a_conversation_closed_before_the_vote_stores_nothing_and_is_handed_back() {
        let db = Database::new("vote_closed");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        c.batch_execute(
            "CREATE FUNCTION close_after_comment() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN UPDATE conversations SET is_active = false WHERE zid = NEW.zid; RETURN NEW; END $$;
             CREATE TRIGGER close_after_comment AFTER INSERT ON comments
             FOR EACH ROW EXECUTE FUNCTION close_after_comment();",
        )
        .unwrap();
        let before = snapshot(&mut c);
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated closing", "vote": crate::votes::WIRE_PASS})),
        );
        assert!(refused_by_database(&out), "{}", out.status);
        assert_eq!(writer.counted("closed_before_vote"), 1);
        // The comment, and in this fixture the close its trigger made, are
        // rolled back with the transaction.
        assert_eq!(snapshot(&mut c), before);
        // Without a vote there is no second read: the comment is stored.
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated closing without a vote"})),
        );
        assert_eq!(out.status, 200);
        drop(fixture);
        drop(rt);
    }

    /// A conversation with strict moderation reaches a decision: the row
    /// Node would store (the same row as anywhere else), Node's reply, and
    /// the moderator email in place of the notification task. The live
    /// handler hands it back with its own reason and writes nothing.
    #[test]
    fn a_strict_conversation_is_decided_and_never_written_by_the_live_handler() {
        let db = Database::new("strict");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        c.batch_execute("UPDATE conversations SET strict_moderation = true WHERE zid = 1")
            .unwrap();
        let writer = fixture.app.post_comments.as_ref().unwrap();
        for vote in [None, Some(VoteChoice::Agree), Some(VoteChoice::Pass)] {
            let body = comment(json!({
                "txt": "Generated strict comment", "vote": vote.map(VoteChoice::wire)
            }));
            let request = signed(&fixture.key, &member(), &body);
            let prepared = rt
                .block_on(prepare(writer.admission(), &request))
                .expect("a strict conversation reaches a decision");
            assert!(prepared.decision.strict);
            assert_eq!(prepared.decision.zid, 1);
            assert_eq!(prepared.decision.status(), 200);
            let Outcome::Store(store) = &prepared.decision.outcome else {
                panic!("Node stores this comment");
            };
            assert!(matches!(store, Store::Strict(_)));
            assert_eq!(store.after_insert(), AfterInsert::ModeratorEmail);
            let row = store.row();
            assert_eq!((row.zid, row.pid, row.uid, row.vote), (1, 2, 3, vote));
            assert_eq!(row.text.bytes(), "Generated strict comment".len());
            assert!(matches!(
                prepared.decision.live(),
                Live::HandBack("strict_moderation")
            ));
            // Through the route: handed back before dispatch, nothing written.
            let before = snapshot(&mut c);
            let counted = writer.counted("strict_moderation");
            let out = send(&rt, &fixture, &member(), &body);
            assert!(handed_back(&out), "{}", out.status);
            assert_eq!(writer.counted("strict_moderation"), counted + 1);
            assert_eq!(snapshot(&mut c), before);
        }
        // A duplicate and a closed conversation are Node's own answers in a
        // strict conversation too: nothing is stored and no email is sent.
        let duplicate = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated existing 0"})),
        );
        assert_eq!(duplicate.status, 409);
        c.batch_execute("UPDATE conversations SET is_active = false WHERE zid = 1")
            .unwrap();
        let closed = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated strict closed"})),
        );
        assert_eq!(closed.status, 403);
        // The same request in a conversation that is not strict is written.
        c.batch_execute(
            "UPDATE conversations SET is_active = true, strict_moderation = false WHERE zid = 1",
        )
        .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated strict comment"})),
        );
        assert_eq!(out.status, 200);
        drop(fixture);
        drop(rt);
    }

    /// A strict conversation's comment through the handler. With the
    /// moderators' email switched off it is handed back to Node with nothing
    /// written. With it on it is stored as Node stores it and answered with
    /// Node's reply, no notification task is written (Node's strict branch),
    /// the author's last interaction is updated, and exactly one email is
    /// scheduled, which sends once to each moderator.
    #[test]
    fn a_strict_comment_with_the_email_switch_is_stored_and_emails_once() {
        use std::sync::atomic::AtomicUsize;
        struct Counting(AtomicUsize);
        impl email::Transport for Counting {
            fn send<'a>(
                &'a self,
                _from: &'a str,
                _message: &'a email::Message,
            ) -> email::Sending<'a> {
                Box::pin(async move {
                    self.0.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        }
        let db = Database::new("strict_email");
        let mut c = db.connect();
        let rt = runtime();
        c.batch_execute(
            "UPDATE conversations SET strict_moderation = true WHERE zid = 1;
             UPDATE participants SET last_interaction = 5, nsli = 3 WHERE uid = 3;",
        )
        .unwrap();
        let body = comment(json!({"txt": "Generated strict emailed comment"}));
        // Off: handed back, nothing written.
        let off = setup(&db);
        let before = snapshot(&mut c);
        let out = send(&rt, &off, &member(), &body);
        assert!(handed_back(&out), "{}", out.status);
        let writer_off = off.app.post_comments.as_ref().unwrap();
        assert_eq!(writer_off.counted("strict_moderation"), 1);
        assert_eq!(snapshot(&mut c), before);
        drop(off);
        // On.
        let transport = Arc::new(Counting(AtomicUsize::new(0)));
        let mailer = email::Mailer::new(
            email::Source::Fixed(Some(email::Pending {
                count: 1,
                zinvite: Some("2p027generated".into()),
                moderators: vec![email::Moderator {
                    hname: Some("Owner".into()),
                    email: Some("owner@example.invalid".into()),
                }],
            })),
            "Example <team@example.invalid>".into(),
            transport.clone(),
            Duration::from_secs(2),
        );
        let (writer, key) = writer(&db, vec![]);
        let on = fixture_of(&db, writer.with_email(mailer.clone()), key);
        let out = send(&rt, &on, &member(), &body);
        assert_eq!(out.status, 200);
        assert_eq!(body_of(&out), r#"{"tid":2,"currentPid":2}"#);
        let row = c
            .query_one(
                "select pid, uid, txt, velocity, active, mod, anon, is_seed
                 from comments where zid = 1 and tid = 2",
                &[],
            )
            .unwrap();
        assert_eq!(row.get::<_, i32>(0), 2);
        assert_eq!(row.get::<_, i32>(1), 3);
        assert_eq!(row.get::<_, String>(2), "Generated strict emailed comment");
        assert_eq!(row.get::<_, Option<f32>>(3), Some(1.0));
        assert!(row.get::<_, bool>(4));
        assert_eq!(row.get::<_, i32>(5), 0);
        assert!(!row.get::<_, bool>(6));
        assert!(!row.get::<_, bool>(7));
        assert_eq!(count(&mut c, "select count(*) from notification_tasks"), 0);
        let touched = c
            .query_one(
                "select last_interaction, nsli from participants where zid = 1 and uid = 3",
                &[],
            )
            .unwrap();
        assert_eq!(touched.get::<_, i64>(0), 1700000000000);
        assert_eq!(touched.get::<_, i16>(1), 0);
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while transport.0.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the moderators' email was not sent");
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        assert_eq!(mailer.counts.scheduled.load(Ordering::SeqCst), 1);
        assert_eq!(mailer.counts.sent.load(Ordering::SeqCst), 1);
        assert_eq!(mailer.counts.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(transport.0.load(Ordering::SeqCst), 1);
        let writer_on = on.app.post_comments.as_ref().unwrap();
        assert_eq!(writer_on.counted("strict_moderation"), 0);
        drop(on);
        drop(rt);
    }

    /// Everything that stays Node's, each under its own reason, with nothing
    /// written.
    #[test]
    fn every_hand_back_has_its_own_reason_and_writes_nothing() {
        let db = Database::new("handbacks");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup_with(&db, vec![424242]);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let plain = comment(json!({}));
        let check = |label: &str, c: &mut Client, request: Request, expected: &'static str| {
            let before = snapshot(c);
            let counted = writer.counted(expected);
            let out = rt.block_on(route::handle(fixture.app.clone(), request));
            settle(&rt, &fixture.app);
            assert!(handed_back(&out), "{label}: {}", out.status);
            assert_eq!(writer.counted(expected), counted + 1, "{label}: {expected}");
            assert_eq!(snapshot(c), before, "{label}");
        };
        // No token: a person's first action, or a client that holds none.
        let mut anonymous = req(&plain);
        anonymous.headers = Headers::from_raw([
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            ("cookie", "token2=generated"),
        ]);
        check("no token", &mut c, anonymous, "no_token");
        // Tokens the verifier does not accept.
        let mut oidc = req(&plain);
        oidc.headers = Headers::from_raw([
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            (
                "authorization",
                &unsigned(json!({"iss":"https://issuer.invalid/","sub":"account"})),
            ),
        ]);
        check("OIDC token", &mut c, oidc, "token_oidc");
        let mut xid = member();
        xid.as_object_mut().unwrap().remove("anonymous_participant");
        xid["xid_participant"] = json!(true);
        xid["xid"] = json!("generated-member");
        xid["sub"] = json!("xid:generated-member");
        check(
            "XID token",
            &mut c,
            signed(&fixture.key, &xid, &plain),
            "token_xid",
        );
        let mut foreign = member();
        foreign["conversation_id"] = json!("2p027foreign");
        check(
            "token for another conversation",
            &mut c,
            signed(&fixture.key, &foreign, &plain),
            "token_other_conversation",
        );
        let mut expired = member();
        expired["exp"] = json!(1600000001_u64);
        check(
            "expired token",
            &mut c,
            signed(&fixture.key, &expired, &plain),
            "token_refused",
        );
        // A listed admin.
        let mut admin = member();
        admin["uid"] = json!(424242);
        admin["sub"] = json!("anon:424242");
        check(
            "admin",
            &mut c,
            signed(&fixture.key, &admin, &plain),
            "admin",
        );
        // No existing membership: creating a participant stays Node's.
        check(
            "no membership",
            &mut c,
            signed(&fixture.key, &standard(100005, 0), &plain),
            "not_a_participant",
        );
        let mut wrong_pid = member();
        wrong_pid["pid"] = json!(5);
        check(
            "another pid than the member's",
            &mut c,
            signed(&fixture.key, &wrong_pid, &plain),
            "not_a_participant",
        );
        // The owner, and a user on the owner's site: moderators.
        let mut owner = member();
        owner["uid"] = json!(1);
        owner["pid"] = json!(0);
        owner["sub"] = json!("anon:1");
        check(
            "owner",
            &mut c,
            signed(&fixture.key, &owner, &plain),
            "moderator",
        );
        check(
            "user on the owner's site",
            &mut c,
            signed(&fixture.key, &standard(100004, 3), &plain),
            "moderator",
        );
        // Conversation settings.
        for (setting, expected) in [
            ("treevite_enabled", "treevite"),
            ("xid_required", "xid_required"),
            ("use_xid_whitelist", "xid_allowlist"),
        ] {
            c.batch_execute(&format!(
                "UPDATE conversations SET {setting} = true WHERE zid = 1"
            ))
            .unwrap();
            check(
                setting,
                &mut c,
                signed(&fixture.key, &member(), &plain),
                expected,
            );
            c.batch_execute(&format!(
                "UPDATE conversations SET {setting} = false WHERE zid = 1"
            ))
            .unwrap();
        }
        // The request's own content.
        for (extra, expected) in [
            (json!({"is_seed": true}), "is_seed"),
            (json!({"txt": ""}), "txt_empty"),
            (json!({"txt": "x".repeat(998)}), "txt_invalid"),
            (json!({"vote": 2}), "vote_invalid"),
            (json!({"xid": "generated-member"}), "xid_key"),
            (json!({"x_name": "Generated"}), "xid_profile_key"),
            (json!({"unknown": true}), "shape_keys"),
        ] {
            check(
                expected,
                &mut c,
                signed(&fixture.key, &member(), &comment(extra)),
                expected,
            );
        }
        let mut insecure = signed(&fixture.key, &member(), &plain);
        insecure.headers = Headers::from_raw([
            ("content-type", "application/json"),
            ("authorization", &bearer(&fixture.key, &member())),
        ]);
        check("not https", &mut c, insecure, "not_https");
        // Admission that cannot read: the participants table is locked.
        let before = snapshot(&mut c);
        let mut blocker = db.connect();
        blocker
            .batch_execute("BEGIN; LOCK TABLE participants IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(&fixture.key, &member(), &plain),
        ));
        assert!(handed_back(&out));
        assert_eq!(
            writer.counted("admission_unavailable") + writer.counted("admission_timeout"),
            1
        );
        blocker.batch_execute("ROLLBACK").unwrap();
        assert_eq!(snapshot(&mut c), before);
        // And the same member's ordinary comment is served.
        assert_eq!(send(&rt, &fixture, &member(), &plain).status, 200);
        // Switched off: every request is handed back, with nothing built.
        let mut off = App::new(
            &app_config(),
            db::Pool::new(Connector::Plain(Box::new(db.config.clone())), read_limits()),
        );
        off.post_comments = None;
        let before = snapshot(&mut c);
        let out = rt.block_on(route::handle(
            Arc::new(off),
            signed(
                &fixture.key,
                &member(),
                &comment(json!({"txt": "Generated off"})),
            ),
        ));
        assert!(handed_back(&out));
        assert_eq!(snapshot(&mut c), before);
        drop(fixture);
        drop(rt);
    }

    /// Node's answers to a failed insert, and never a hand-back once the
    /// insert is dispatched. The text's unique key has one name in a database
    /// built from the migrations and another in an older installation; both
    /// are a duplicate, and the comment-number key is not.
    #[test]
    fn a_failed_insert_is_answered_as_node_answers_it_and_never_handed_back() {
        let db = Database::new("faults");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        for (code, constraint, status, error) in [
            (
                "23505",
                "comments_zid_txt_key",
                409,
                "polis_err_post_comment_duplicate",
            ),
            (
                "23505",
                "comments_txt_unique_constraint",
                409,
                "polis_err_post_comment_duplicate",
            ),
            (
                "23505",
                "comments_zid_tid_key",
                500,
                "polis_err_post_comment",
            ),
            (
                "23505",
                "comments_tid_unique_constraint",
                500,
                "polis_err_post_comment",
            ),
            (
                "23503",
                "comments_zid_pid_fkey",
                500,
                "polis_err_post_comment_participant_race_condition",
            ),
            (
                "23503",
                "comments_zid_fkey",
                500,
                "polis_err_post_comment_constraint_violation",
            ),
            ("XX000", "other", 500, "polis_err_post_comment"),
        ] {
            c.batch_execute(&format!(
                "CREATE FUNCTION writer_fault() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'generated failure' USING ERRCODE='{code}', CONSTRAINT='{constraint}'; END $$;
                 CREATE TRIGGER writer_fault BEFORE INSERT ON comments
                 FOR EACH ROW EXECUTE FUNCTION writer_fault();"
            ))
            .unwrap();
            let before = snapshot(&mut c);
            let out = send(
                &rt,
                &fixture,
                &member(),
                &comment(json!({"txt": "Generated fault"})),
            );
            assert_eq!(out.status, status, "{constraint}");
            assert_eq!(
                body_of(&out),
                format!(r#"{{"error":"{error}","message":"{error}","status":{status}}}"#)
            );
            assert_eq!(snapshot(&mut c), before);
            c.batch_execute("DROP FUNCTION writer_fault() CASCADE")
                .unwrap();
        }
        // The real key, under the name an older installation gives it: a
        // comment that appears between admission and the insert.
        c.batch_execute(
            "ALTER TABLE comments RENAME CONSTRAINT comments_zid_txt_key TO comments_txt_unique_constraint;
             CREATE FUNCTION racing_comment() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
               IF NEW.txt = 'Generated race' AND pg_trigger_depth() = 1 THEN
                 INSERT INTO comments(zid, pid, uid, txt, tid) VALUES (NEW.zid, NEW.pid, NEW.uid, NEW.txt, 900);
               END IF;
               RETURN NEW; END $$;
             CREATE TRIGGER a_racing_comment BEFORE INSERT ON comments
             FOR EACH ROW EXECUTE FUNCTION racing_comment();",
        )
        .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated race"})),
        );
        assert_eq!(out.status, 409);
        assert_eq!(
            body_of(&out),
            r#"{"error":"polis_err_post_comment_duplicate","message":"polis_err_post_comment_duplicate","status":409}"#
        );
        c.batch_execute("DROP FUNCTION racing_comment() CASCADE")
            .unwrap();
        assert_eq!(
            send(
                &rt,
                &fixture,
                &member(),
                &comment(json!({"txt": "Generated after faults"}))
            )
            .status,
            200
        );
        drop(fixture);
        drop(rt);
    }

    /// With every writer connection busy, no statement of this comment is
    /// sent, so Node can still be asked: the request is handed back, marked,
    /// and nothing is stored. A comment is not refused for want of a slot.
    #[test]
    fn a_full_writer_pool_hands_back_before_anything_is_sent() {
        let db = Database::new("writer_full");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let mut releases = Vec::new();
        let mut held = Vec::new();
        for _ in 0..writer_limits().size {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            releases.push(release_tx);
            let entered_tx = entered_tx.clone();
            let pool = writer.pool.clone();
            held.push(rt.spawn(async move {
                pool.with(move |_| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(20));
                    Ok(())
                })
                .await
            }));
        }
        for _ in 0..writer_limits().size {
            entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let before = snapshot(&mut c);
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated no slot"})),
        );
        assert!(handed_back(&out), "{}", out.status);
        assert_eq!(writer.counted("writer_unavailable"), 1);
        assert_eq!(snapshot(&mut c), before);
        drop(releases);
        for task in held {
            rt.block_on(task).unwrap().unwrap();
        }
        assert_eq!(
            send(
                &rt,
                &fixture,
                &member(),
                &comment(json!({"txt": "Generated no slot"}))
            )
            .status,
            200
        );
        drop(fixture);
        drop(rt);
    }

    /// With the wait switch, a comment whose admission pool and insert pool
    /// are both full waits for its connections, past the bounds that hand it
    /// back without the switch, and is stored and answered: nothing is
    /// handed back.
    #[test]
    fn with_the_wait_switch_full_pools_wait_and_the_comment_is_stored() {
        // Configuration runs in its own process so the real environment
        // switches cannot race another test. The parent owns the database
        // and generated keys, including cleanup if the child fails.
        const CHILD: &str = "POLIS_COMMENT_WAIT_TEST";
        if std::env::var_os(CHILD).is_none() {
            let db = Database::new("wait_full");
            let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
            let dir = std::env::temp_dir().join(format!("comment-wait-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let public = dir.join("public.pem");
            let private = dir.join("private.pem");
            std::fs::write(&public, rsa.public_key_to_pem().unwrap()).unwrap();
            std::fs::write(&private, rsa.private_key_to_pem().unwrap()).unwrap();
            let mut dsn =
                url::Url::parse(&std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap()).unwrap();
            dsn.set_path(db.config.get_dbname().unwrap());
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "post_comments::tests::database::with_the_wait_switch_full_pools_wait_and_the_comment_is_stored",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, &private)
                .env("POLIS_API_POST_COMMENTS", "1")
                .env(WAIT_SWITCH, "1")
                .env("POLIS_API_POST_COMMENTS_DATABASE_URL", dsn.as_str())
                .env("POLIS_API_DB_TRANSPORT", "loopback")
                .env("SHOULD_USE_TRANSLATION_API", "false")
                .env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", &public)
                .env("POLIS_JWT_ISSUER", "fixture")
                .env("POLIS_JWT_AUDIENCE", "fixture")
                .output()
                .unwrap();
            std::fs::remove_dir_all(dir).unwrap();
            assert!(
                output.status.success(),
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let config: postgres::Config = std::env::var("POLIS_API_POST_COMMENTS_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap();
        let mut c = config.connect(NoTls).unwrap();
        let rt = runtime();
        let Configured::Live(waiting) = configure(crate::shadow::Role::Main, None).unwrap() else {
            panic!("the wait switch must build the live writer");
        };
        let mut app = App::new(
            &app_config(),
            db::Pool::new(Connector::Plain(Box::new(config)), read_limits()),
        );
        app.post_comments = Some(*waiting);
        let fixture = Fixture {
            app: Arc::new(app),
            key: EncodingKey::from_rsa_pem(
                &std::fs::read(std::env::var_os(CHILD).unwrap()).unwrap(),
            )
            .unwrap(),
        };
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let pools: Vec<Arc<db::Pool>> = (0..writer_limits().size)
            .map(|_| writer.pool.clone())
            .chain((0..read_limits().size).map(|_| writer.reads.clone()))
            .collect();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let mut insert_releases = Vec::new();
        let mut admission_releases = Vec::new();
        let mut held = Vec::new();
        for (i, pool) in pools.iter().enumerate() {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            if i < writer_limits().size {
                insert_releases.push(release_tx);
            } else {
                admission_releases.push(release_tx);
            }
            let entered_tx = entered_tx.clone();
            let pool = pool.clone();
            held.push(rt.spawn(async move {
                pool.with(move |_| {
                    entered_tx.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(20));
                    Ok(())
                })
                .await
            }));
        }
        for _ in &pools {
            entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        let before = count(&mut c, "select count(*) from comments");
        let started = Instant::now();
        let request = rt.spawn(route::handle(
            fixture.app.clone(),
            signed(
                &fixture.key,
                &member(),
                &comment(json!({"txt": "Generated waited for a slot"})),
            ),
        ));
        let wait_pending = |pool: &Arc<db::Pool>| {
            rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), async {
                    while pool.evidence.pending.load(Ordering::SeqCst) == 0 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .expect("the request must wait on the occupied pool");
            });
        };
        wait_pending(&writer.reads);
        std::thread::sleep(Duration::from_millis(600));
        let waited_for_admission = !request.is_finished();
        drop(admission_releases);
        // An insert acquisition proves admission finished. Keep every insert
        // connection held for another 600 ms from here, beyond its ordinary
        // 100 ms bound, independently of the admission wait above.
        wait_pending(&writer.pool);
        std::thread::sleep(Duration::from_millis(600));
        let waited_for_insert = !request.is_finished();
        drop(insert_releases);
        let out = rt.block_on(request).unwrap();
        for task in held {
            rt.block_on(task).unwrap().unwrap();
        }
        assert!(waited_for_admission, "admission must keep waiting");
        assert!(
            waited_for_insert,
            "the insert must keep waiting after admission"
        );
        assert_eq!(out.status, 200);
        assert!(started.elapsed() >= Duration::from_millis(1200));
        for reason in [
            "writer_unavailable",
            "admission_unavailable",
            "admission_timeout",
        ] {
            assert_eq!(writer.counted(reason), 0, "{reason}");
        }
        assert_eq!(count(&mut c, "select count(*) from comments"), before + 1);
        drop(fixture);
        drop(rt);
    }

    /// An insert that outlives the reply deadline is answered 500, never a
    /// hand-back, and is not cancelled: the comment is stored when the
    /// database lets it through.
    #[test]
    fn a_reply_deadline_is_unknown_never_a_hand_back_and_the_insert_completes() {
        let db = Database::new("deadline");
        let mut c = db.connect();
        let rt = runtime();
        // This test's inserts wait as long as they must.
        let (writer, key) = writer_with(&db, vec![], patient_insert_limits());
        let fixture = fixture_of(&db, writer, key);
        c.batch_execute(PATIENT_INSERTS).unwrap();
        // The conversation's comment-number lock, held by another writer.
        let mut holder = hold_comment_number_lock(&db.config, 1);
        let started = std::time::Instant::now();
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(
                &fixture.key,
                &member(),
                &comment(json!({"txt": "Generated slow"})),
            ),
        ));
        assert!(started.elapsed() >= DISPATCH_DEADLINE);
        assert_eq!(out.status, 500);
        assert!(!handed_back(&out));
        assert_eq!(
            body_of(&out),
            r#"{"error":"polis_err_post_comment","message":"polis_err_post_comment","status":500}"#
        );
        assert_eq!(
            count(
                &mut c,
                "select count(*) from comments where txt = 'Generated slow'"
            ),
            0
        );
        holder.batch_execute("ROLLBACK").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while count(
            &mut c,
            "select count(*) from comments where txt = 'Generated slow'",
        ) == 0
        {
            assert!(
                std::time::Instant::now() < deadline,
                "the insert never completed"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        settle(&rt, &fixture.app);
        drop(fixture);
        drop(rt);
    }

    /// The pool's own bound on the comment-number lock. Node has no such
    /// bound: it waits and stores the comment. So an insert PostgreSQL
    /// refuses at the lock wait is handed back to Node, marked as refused by
    /// the database, with nothing stored; it is never answered 500.
    #[test]
    fn an_insert_refused_at_the_lock_wait_is_handed_back_with_nothing_stored() {
        let db = Database::new("lock_wait");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let body = comment(json!({"txt": "Generated waiting", "vote": crate::votes::WIRE_AGREE}));
        let mut holder = hold_comment_number_lock(&db.config, 1);
        let before = snapshot(&mut c);
        let out = send(&rt, &fixture, &member(), &body);
        assert!(refused_by_database(&out), "{}", out.status);
        assert_eq!(writer.counted("insert_lock_timeout"), 1);
        assert_eq!(snapshot(&mut c), before);
        // What Node then does with the request it was handed: it waits. The
        // same request again, once the lock is free, is stored.
        holder.batch_execute("ROLLBACK").unwrap();
        assert_eq!(send(&rt, &fixture, &member(), &body).status, 200);
        assert_eq!(count(&mut c, "select count(*) from votes"), 1);
        drop(fixture);
        drop(rt);
    }

    /// The pool's own bound on a statement, with the handler's real bounds:
    /// an insert PostgreSQL cancels at the statement timeout is handed back
    /// with nothing stored, and the reply deadline is long enough for that
    /// refusal to arrive before it.
    #[test]
    fn an_insert_cancelled_at_the_statement_bound_is_handed_back_with_nothing_stored() {
        let db = Database::new("statement_bound");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        assert!(
            DISPATCH_DEADLINE
                >= writer_limits().acquire_timeout
                    + writer_limits().statement_timeout
                    + Duration::from_millis(250)
        );
        c.batch_execute(
            "CREATE FUNCTION slow() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM pg_sleep(30); RETURN NEW; END $$;
             CREATE TRIGGER slow BEFORE INSERT ON comments
             FOR EACH ROW EXECUTE FUNCTION slow();",
        )
        .unwrap();
        let body = comment(json!({"txt": "Generated slow insert"}));
        let before = snapshot(&mut c);
        let started = std::time::Instant::now();
        let out = send(&rt, &fixture, &member(), &body);
        assert!(refused_by_database(&out), "{}", out.status);
        assert!(started.elapsed() >= writer_limits().statement_timeout);
        assert_eq!(writer.counted("insert_canceled"), 1);
        assert_eq!(snapshot(&mut c), before);
        c.batch_execute("DROP FUNCTION slow() CASCADE").unwrap();
        assert_eq!(send(&rt, &fixture, &member(), &body).status, 200);
        drop(fixture);
        drop(rt);
    }

    /// A COMMIT that PostgreSQL refuses before it has ended the transaction
    /// leaves the session inside the aborted transaction, and the driver
    /// sends no ROLLBACK after a failed COMMIT. On a pooled connection the
    /// next comment could then not begin its transaction. The handler ends
    /// that state after any failed commit; where the transaction is already
    /// over, doing so changes nothing.
    #[test]
    fn a_failed_commit_never_leaves_the_connection_inside_a_transaction() {
        use postgres::error::SqlState;
        let db = Database::new("failed_commit");
        let mut c = db.connect();
        let mut check = db.connect();
        let writable = |text: &str| {
            let Live::Write(writable) = decide(
                &Admitted {
                    seed: false,
                    zid: 1,
                    pid: 2,
                    uid: 3,
                    active: true,
                    strict: false,
                    existing: None,
                },
                CommentText::new(text.into()),
                Some(VoteChoice::Agree),
            )
            .live() else {
                panic!("an open conversation that is not strict is written");
            };
            writable
        };
        let budget = writer_limits().statement_timeout;
        // The session as such a COMMIT leaves it: inside the transaction,
        // which is aborted and accepts nothing but its end.
        c.batch_execute("BEGIN").unwrap();
        assert!(c.batch_execute("SELECT 1/0").is_err());
        assert_eq!(
            c.batch_execute("SELECT 1").unwrap_err().code(),
            Some(&SqlState::IN_FAILED_SQL_TRANSACTION)
        );
        // Left like that, the next comment on this connection is a server
        // error with nothing stored.
        assert_eq!(
            store(&mut c, &writable("Generated after a failed commit"), budget),
            Stored::Failed(500, "polis_err_post_comment")
        );
        assert_eq!(count(&mut check, "select count(*) from comments"), 2);
        // Ended, the same connection stores the comment and its vote.
        end_failed_commit(&mut c);
        assert_eq!(
            store(&mut c, &writable("Generated after a failed commit"), budget),
            Stored::Tid(2)
        );
        // Where the transaction is already over it changes nothing.
        end_failed_commit(&mut c);
        assert_eq!(
            store(&mut c, &writable("Generated after that"), budget),
            Stored::Tid(3)
        );
        assert_eq!(count(&mut check, "select count(*) from comments"), 4);
        assert_eq!(count(&mut check, "select count(*) from votes"), 2);
    }

    /// What is not proof that nothing is stored is never handed back: Node
    /// asked to repeat a stored comment would answer its author "duplicate".
    #[test]
    fn a_failure_that_does_not_prove_nothing_is_stored_is_never_handed_back() {
        let db = Database::new("ambiguous");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let answered_500 = |out: &Outgoing| {
            out.status == 500
                && !out
                    .headers
                    .iter()
                    .any(|(k, _)| k == "X-Polis-Comment-Dispatch")
                && body_of(out)
                    == r#"{"error":"polis_err_post_comment","message":"polis_err_post_comment","status":500}"#
        };
        // The connection ends inside the insert: the server's last word is a
        // fatal error, not a refusal of the statement.
        c.batch_execute(
            "CREATE FUNCTION dying() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(5); RETURN NEW; END $$;
             CREATE TRIGGER dying BEFORE INSERT ON comments
             FOR EACH ROW EXECUTE FUNCTION dying();",
        )
        .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated broken"})),
        );
        assert!(answered_500(&out), "{} {}", out.status, body_of(&out));
        c.batch_execute("DROP FUNCTION dying() CASCADE").unwrap();
        // The pool finds out that connection is gone on its next use.
        let recovered = (0..3).any(|n| {
            let text = format!("Generated recovery {n}");
            send(&rt, &fixture, &member(), &comment(json!({"txt": text}))).status == 200
        });
        assert!(recovered);
        // A commit that fails is never handed back: the handler does not
        // reason about what a failed commit left behind.
        c.batch_execute(
            "CREATE FUNCTION at_commit() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'generated commit failure' USING ERRCODE='55P03'; END $$;
             CREATE CONSTRAINT TRIGGER at_commit AFTER INSERT ON comments
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION at_commit();",
        )
        .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated failing commit", "vote": crate::votes::WIRE_AGREE})),
        );
        assert!(answered_500(&out), "{} {}", out.status, body_of(&out));
        c.batch_execute("DROP FUNCTION at_commit() CASCADE")
            .unwrap();
        // Another error of the insert itself keeps Node's answer.
        c.batch_execute(
            "CREATE FUNCTION other() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'generated failure' USING ERRCODE='53200'; END $$;
             CREATE TRIGGER other BEFORE INSERT ON comments FOR EACH ROW EXECUTE FUNCTION other();",
        )
        .unwrap();
        let out = send(
            &rt,
            &fixture,
            &member(),
            &comment(json!({"txt": "Generated other"})),
        );
        assert!(answered_500(&out), "{} {}", out.status, body_of(&out));
        for reason in ["insert_lock_timeout", "insert_canceled"] {
            assert_eq!(writer.counted(reason), 0, "{reason}");
        }
        drop(fixture);
        drop(rt);
    }

    /// Notification work that cannot run is dropped and counted; the comment
    /// is stored and answered all the same, on the writer's own connections.
    #[test]
    fn a_full_notification_lane_never_holds_up_a_comment() {
        let db = Database::new("lane_full");
        let mut c = db.connect();
        let rt = runtime();
        let fixture = setup(&db);
        let lane = &fixture.app.post_comments.as_ref().unwrap().background;
        let permits = lane
            .admitted
            .clone()
            .try_acquire_many_owned(BACKGROUND_MAX_PENDING as u32)
            .unwrap();
        assert!(!rt.block_on(async { lane.schedule(|_| panic!("overflow must not run")) }));
        let out = rt.block_on(route::handle(
            fixture.app.clone(),
            signed(
                &fixture.key,
                &member(),
                &comment(json!({"txt": "Generated lane full"})),
            ),
        ));
        assert_eq!(out.status, 200);
        assert!(lane.dropped.load(Ordering::Relaxed) >= 3);
        assert_eq!(count(&mut c, "select count(*) from notification_tasks"), 0);
        drop(permits);
        drop(fixture);
        drop(rt);
    }

    /// Every pool the handler builds is its own, with its own bounds, and
    /// only the writer and the notification pool can write.
    #[test]
    fn the_handlers_pools_are_its_own_and_only_two_can_write() {
        let db = Database::new("pools");
        let rt = runtime();
        let fixture = setup(&db);
        let writer = fixture.app.post_comments.as_ref().unwrap();
        let pools = writer.startup_pools();
        for (i, a) in pools.iter().enumerate() {
            assert!(!Arc::ptr_eq(a, &fixture.app.db));
            for b in &pools[i + 1..] {
                assert!(!Arc::ptr_eq(a, b));
            }
        }
        for (name, pool) in ["writer", "reads", "notifications"].into_iter().zip(pools) {
            let health: Value =
                serde_json::from_str(&crate::js::stringify(&pool.health(true))).unwrap();
            let (read_only, limit, statement) = match name {
                "writer" => (false, 4, 1000),
                "reads" => (true, 2, 100),
                _ => (false, 2, 1000),
            };
            assert_eq!(health["readOnly"], read_only, "{name}");
            assert_eq!(health["limit"], limit, "{name}");
            assert_eq!(health["acquireTimeoutMs"], 100, "{name}");
            assert_eq!(health["statementTimeoutMs"], statement, "{name}");
            let refused = rt.block_on(pool.with(|c| {
                Ok(
                    c.batch_execute("CREATE TEMP TABLE writable_probe(n integer)")
                        .is_err(),
                )
            }));
            assert_eq!(refused.unwrap(), read_only, "{name}");
        }
        drop(fixture);
        drop(rt);
    }

    /// Every statement the handler sends is prepared on this run's database
    /// shape with the parameter types the handler binds, and each read is
    /// planned on an index: the text lookup on the unique key on (zid, txt),
    /// the others on a primary or unique key. The plans are printed.
    #[test]
    fn every_statement_prepares_and_every_read_is_index_bounded() {
        use postgres::types::Type;
        let db = Database::new("plans");
        let mut c = db.connect();
        // Enough rows that a plan is a choice, in two conversations.
        c.batch_execute(
            "ALTER TABLE comments DISABLE TRIGGER USER;
             INSERT INTO comments(zid, pid, uid, txt, tid)
               SELECT 1, 2, 3, 'Generated bulk ' || n, 1000 + n FROM generate_series(1, 20000) n;
             INSERT INTO users(uid, site_id) SELECT 200000 + n, 'bulk-' || n FROM generate_series(1, 5000) n;
             INSERT INTO conversations(zid, owner, is_active) SELECT 1000 + n, 200000 + n, true FROM generate_series(1, 5000) n;
             INSERT INTO zinvites(zid, zinvite) SELECT 1000 + n, 'bulk' || n FROM generate_series(1, 5000) n;
             ALTER TABLE participants DISABLE TRIGGER USER;
             INSERT INTO participants(zid, uid, pid) SELECT 1, 200000 + n, 100 + n FROM generate_series(1, 5000) n;
             ALTER TABLE participants ENABLE TRIGGER USER;
             ALTER TABLE comments ENABLE TRIGGER USER;
             ANALYZE;",
        )
        .unwrap();
        let statements: [(&str, &str, Vec<Type>, Option<&str>); 9] = [
            (
                "conversation",
                "select zid from zinvites where zinvite = ($1)",
                vec![Type::TEXT],
                Some("'2p027generated'"),
            ),
            (
                "member",
                "select p.pid from participants p join conversations c on c.zid=p.zid where p.zid=$1 and p.uid=$2 and c.treevite_enabled is not true",
                vec![Type::INT4, Type::INT4],
                Some("1, 3"),
            ),
            ("treevite", TREEVITE, vec![Type::INT4], Some("1")),
            (
                "admission",
                ADMISSION,
                vec![Type::INT4, Type::INT4, Type::TEXT],
                Some("1, 3, 'Generated bulk 777'"),
            ),
            (
                "insert",
                "insert into comments
                 (pid, zid, txt, velocity, active, mod, uid, anon, is_seed, created, tid, lang, lang_confidence)
                 values ($1, $2, $3, $4, $5, $6, $7, $8, $9, default, null, null, null)
                 returning tid",
                vec![
                    Type::INT4, Type::INT4, Type::TEXT, Type::FLOAT4, Type::BOOL, Type::INT4,
                    Type::INT4, Type::BOOL, Type::BOOL,
                ],
                None,
            ),
            (
                "vote: conversation",
                "select is_active from conversations where zid = $1",
                vec![Type::INT4],
                Some("1"),
            ),
            (
                "vote",
                "insert into votes (pid, zid, tid, vote, weight_x_32767, high_priority, created)
                 values ($1, $2, $3, $4, $5, $6, default)",
                vec![Type::INT4, Type::INT4, Type::INT4, Type::INT2, Type::INT2, Type::BOOL],
                None,
            ),
            (
                "notification task",
                "insert into notification_tasks (zid) values ($1)
                 on conflict (zid) do update set modified = now_as_millis()",
                vec![Type::INT4],
                None,
            ),
            (
                "last interaction",
                "update participants set last_interaction = now_as_millis(), nsli = 0
                 where zid = $1 and uid = $2",
                vec![Type::INT4, Type::INT4],
                Some("1, 3"),
            ),
        ];
        let shape = std::env::var("POLIS_API_TEST_DATABASE_SHAPE").unwrap_or("migrations".into());
        for (name, sql, bound, arguments) in statements {
            // The driver binds what the server infers; it must accept what
            // the handler passes.
            let prepared = c.prepare(sql).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(prepared.params().len(), bound.len(), "{name}");
            for (inferred, passed) in prepared.params().iter().zip(&bound) {
                let compatible =
                    inferred == passed || (*passed == Type::TEXT && *inferred == Type::VARCHAR);
                assert!(compatible, "{name}: inferred {inferred}, passed {passed}");
            }
            let Some(arguments) = arguments else { continue };
            c.batch_execute("DEALLOCATE ALL").unwrap();
            c.batch_execute(&format!("PREPARE planned AS {sql}"))
                .unwrap();
            let plan: Vec<String> = c
                .query(
                    &format!("EXPLAIN (COSTS OFF) EXECUTE planned({arguments})"),
                    &[],
                )
                .unwrap()
                .iter()
                .map(|row| row.get(0))
                .collect();
            println!("plan on the {shape} shape: {name}\n  {}", plan.join("\n  "));
            let plan = plan.join("\n");
            assert!(!plan.contains("Seq Scan"), "{name}: {plan}");
            assert!(
                !plan.contains("Merge") && !plan.contains("Hash"),
                "{name}: {plan}"
            );
            if name == "admission" {
                assert_eq!(plan.matches("Index Cond: (uid = ").count(), 2, "{plan}");
                assert!(
                    plan.contains("Index Scan using comments_zid_txt_key on comments m")
                        && plan.contains(
                            "Index Cond: ((zid = 1) AND ((txt)::text = 'Generated bulk 777'::text))"
                        ),
                    "{plan}"
                );
            }
        }
        // The columns the handler names exist on this shape with the types
        // it reads; an older installation has `curation` besides, with a
        // default, and lets `velocity` be null.
        let columns: Vec<String> = c
            .query(
                "select attname || ' ' || format_type(atttypid, atttypmod)
                 from pg_attribute where attrelid = 'comments'::regclass and attnum > 0
                 and not attisdropped order by attnum",
                &[],
            )
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        println!("comments on the {shape} shape: {}", columns.join(", "));
        assert!(columns.contains(&"txt character varying(1000)".to_owned()));
        assert_eq!(
            columns.contains(&"curation smallint".to_owned()),
            shape == "older"
        );
    }

    /// The process-level check of the text: a child process stores comments
    /// whose text carries a marker while the database raises errors that
    /// quote the text and the write panics formatting what it holds; nothing
    /// the child prints contains the marker.
    #[test]
    fn nothing_a_failing_or_panicking_write_prints_contains_the_text() {
        const CHILD: &str = "POLIS_COMMENT_OUTPUT_TEST";
        if let Ok(phase) = std::env::var(CHILD) {
            let db = Database::new("output");
            let mut c = db.connect();
            let rt = runtime();
            let fixture = setup(&db);
            let body = comment(json!({"txt": MARKER, "vote": crate::votes::WIRE_AGREE}));
            if phase == "errors" {
                // The server's message and detail both quote the text.
                for (code, constraint) in [("23505", "comments_zid_txt_key"), ("XX000", "other")] {
                    c.batch_execute(&format!(
                        "CREATE FUNCTION quoting() RETURNS trigger LANGUAGE plpgsql AS
                         $$ BEGIN RAISE EXCEPTION 'failure quoting %', NEW.txt USING ERRCODE='{code}',
                            CONSTRAINT='{constraint}', DETAIL='Key (zid, txt)=(' || NEW.zid || ', ' || NEW.txt || ') already exists.'; END $$;
                         CREATE TRIGGER quoting BEFORE INSERT ON comments FOR EACH ROW EXECUTE FUNCTION quoting();"
                    ))
                    .unwrap();
                    let out = send(&rt, &fixture, &member(), &body);
                    println!("answered {} {}", out.status, body_of(&out));
                    c.batch_execute("DROP FUNCTION quoting() CASCADE").unwrap();
                }
                // The vote's failure quotes the stored text too.
                c.batch_execute(
                    "CREATE FUNCTION quoting_vote() RETURNS trigger LANGUAGE plpgsql AS
                     $$ BEGIN RAISE EXCEPTION 'vote failure quoting %',
                        (SELECT txt FROM comments WHERE zid = NEW.zid AND tid = NEW.tid); END $$;
                     CREATE TRIGGER quoting_vote BEFORE INSERT ON votes FOR EACH ROW EXECUTE FUNCTION quoting_vote();",
                )
                .unwrap();
                let out = send(&rt, &fixture, &member(), &body);
                println!("answered {} {}", out.status, body_of(&out));
                // Rolled back with its comment. Once the vote can be
                // stored, the same request is stored whole.
                c.batch_execute("DROP FUNCTION quoting_vote() CASCADE")
                    .unwrap();
                let out = send(&rt, &fixture, &member(), &body);
                println!("answered {} {}", out.status, body_of(&out));
                // Admission that fails while holding the text.
                c.batch_execute("ALTER TABLE comments RENAME COLUMN txt TO renamed")
                    .unwrap();
                let out = send(&rt, &fixture, &member(), &body);
                println!("answered {} {}", out.status, body_of(&out));
                println!("health {}", crate::js::stringify(&health(&fixture.app)));
            } else {
                // PANIC_IN_WRITE is set: the write panics before it sends
                // ("panic"), or between the comment's insert and the vote
                // ("between"), as a process stopped there would leave it.
                let out = send(&rt, &fixture, &member(), &body);
                println!("answered {} {}", out.status, body_of(&out));
                println!(
                    "stored comments={} votes={}",
                    c.query_one("select count(*) from comments where txt = $1", &[&MARKER])
                        .unwrap()
                        .get::<_, i64>(0),
                    count(&mut c, "select count(*) from votes")
                );
            }
            drop(fixture);
            drop(rt);
            return;
        }
        let run = |phase: &str| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "post_comments::tests::database::nothing_a_failing_or_panicking_write_prints_contains_the_text",
                    "--nocapture",
                ])
                .env(CHILD, phase);
            if phase != "errors" {
                child.env(PANIC_IN_WRITE, phase);
            }
            let output = child.output().unwrap();
            assert!(output.status.success(), "{phase}: the child failed");
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        };
        let errors = run("errors");
        for answered in [
            "answered 409 {\"error\":\"polis_err_post_comment_duplicate\"",
            "answered 500 {\"error\":\"polis_err_post_comment\"",
            "answered 502 ",
            "health {",
        ] {
            assert!(errors.contains(answered), "{answered}: {errors}");
        }
        // The duplicate, the server error, the failed vote (rolled back and
        // handed back), the same request stored, admission failing.
        for (answer, times) in [("409", 1), ("500", 1), ("502", 2), ("200", 1)] {
            assert_eq!(
                errors.matches(&format!("answered {answer}")).count(),
                times,
                "{answer}: {errors}"
            );
        }
        assert!(!leaks(&errors), "{errors}");
        let panicked = run("panic");
        assert!(
            panicked.contains("forced panic in the comment write")
                && panicked.contains(&format!("CommentText({} bytes)", MARKER.len()))
                && panicked.contains("answered 500 {\"error\":\"polis_err_post_comment\""),
            "{panicked}"
        );
        assert!(!leaks(&panicked), "{panicked}");
        // A stop between the comment's insert and its author's vote leaves
        // neither: the transaction never committed.
        let between = run("between");
        assert!(
            between.contains("forced panic between the comment and its vote")
                && between.contains("answered 500 {\"error\":\"polis_err_post_comment\"")
                && between.contains("stored comments=0 votes=0"),
            "{between}"
        );
        assert!(!leaks(&between), "{between}");
    }
}

#[cfg(feature = "db-tests")]
#[path = "post_comments_replay.rs"]
mod replay;

/// The two identity switches are the live handler's: two values each, the
/// first contact only beside the identity switch, and observe mode refuses
/// either rather than ignore it.
#[test]
fn the_identity_switches_are_the_live_handlers_and_first_contact_needs_identity() {
    for value in [None, Some(""), Some("0")] {
        assert!(!parse_flag("generated", value).unwrap());
    }
    assert!(parse_flag("generated", Some("1")).unwrap());
    for value in ["yes", "true", "2", " 1"] {
        assert!(parse_flag("generated", Some(value)).is_err(), "{value}");
    }
    assert_eq!(
        identity_modes(Switch::Live, false, false).unwrap(),
        (false, false)
    );
    assert_eq!(
        identity_modes(Switch::Live, true, false).unwrap(),
        (true, false)
    );
    assert_eq!(
        identity_modes(Switch::Live, true, true).unwrap(),
        (true, true)
    );
    assert!(identity_modes(Switch::Live, false, true).is_err());
    assert!(identity_modes(Switch::Observe, true, false).is_err());
    assert!(identity_modes(Switch::Observe, false, true).is_err());
    assert_eq!(
        identity_modes(Switch::Observe, false, false).unwrap(),
        (false, false)
    );
}

#[test]
fn health_reports_first_contact_counters_only_with_switch_on() {
    use polis_queue_adapter::jobs::transport::Connector;

    let pg: postgres::Config = "postgresql://u@127.0.0.1:1/d".parse().unwrap();
    let make_connector = || Connector::Plain(Box::new(pg.clone()));
    let cfg = config::Config {
        listen: String::new(),
        math_env: "python".into(),
        cache_size: 1,
        pca_cache_size: 1,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: false,
        use_network_host: false,
        production: true,
        pool: db::Limits {
            size: 8,
            acquire_timeout: Duration::from_millis(2000),
            statement_timeout: Duration::from_millis(3000),
            max_lifetime: Duration::from_millis(300000),
        },
    };
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let private = String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap();
    let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
    let keys = polis_auth::keys::Keys::from_environment(|name| match name {
        "JWT_PRIVATE_KEY" => Some(private.clone().into()),
        "JWT_PUBLIC_KEY" => Some(public.clone().into()),
        _ => None,
    })
    .unwrap();
    let first_contact_keys = [
        "firstContactAbandoned",
        "firstContactCommitUnknown",
        "firstContactCommitConfirmed",
        "firstContactCommitUnresolved",
    ];
    let has_keys = |app: &App| {
        let Js::Obj(body) = health(app) else {
            unreachable!()
        };
        first_contact_keys.map(|key| body.get(key).is_some())
    };

    // Handler off: none of the four first-contact keys appear, and the object
    // keeps the exact nine keys of the released edge health body.
    let mut app = App::new(&cfg, db::Pool::new(make_connector(), cfg.pool.clone()));
    assert_eq!(has_keys(&app), [false; 4]);
    let off_json: serde_json::Value = serde_json::from_str(&js::stringify(&health(&app))).unwrap();
    let mut off_keys: Vec<&str> = off_json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    off_keys.sort_unstable();
    assert_eq!(
        off_keys,
        vec![
            "enabled",
            "handBackReasons",
            "handedBack",
            "inFlight",
            "mode",
            "notificationDropped",
            "notificationsInFlight",
            "served",
            "unknown",
        ]
    );

    // Handler live without first contact: still none of the four keys appear.
    let verifier = keys.verifier("fixture", "fixture").unwrap();
    let mut writer = Writer::new(|_| Ok(make_connector()), verifier, vec![], false, false).unwrap();
    app.post_comments = Some(writer);
    assert_eq!(has_keys(&app), [false; 4]);

    // Handler live with first contact on: all four counters appear.
    let verifier = keys.verifier("fixture", "fixture").unwrap();
    writer = Writer::new(|_| Ok(make_connector()), verifier, vec![], false, false).unwrap();
    writer.identity = true;
    writer.first_contact = Some(FirstContact {
        pool: db::Pool::writer(make_connector(), post_votes::first_contact_limits()),
        looks: db::Pool::new(make_connector(), post_votes::commit_look_limits()),
        keys: Arc::new(keys),
        issuer: "fixture".into(),
        audience: "fixture".into(),
    });
    app.post_comments = Some(writer);
    assert_eq!(has_keys(&app), [true; 4]);
}

fn comment_classify_envelope(
    nonce: u128,
    config: &str,
    target: &str,
    auth: Option<&str>,
    body: &str,
) -> Vec<u8> {
    let mut head = format!(
        "{nonce:032x}{config}POST {target} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\
         X-Forwarded-Proto: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        body.len()
    );
    if let Some(auth) = auth {
        head.push_str(&format!("Authorization: {auth}\r\n"));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(body.as_bytes());
    bytes
}

fn comment_classify_call(bytes: Vec<u8>) -> Request {
    let len = bytes.len().to_string();
    Request {
        method: "POST".into(),
        target: classify::CHECK.into(),
        headers: Headers::from_raw([("host", "localhost"), ("content-length", len.as_str())]),
        body: bytes,
    }
}

fn comment_write_envelope_call(bytes: Vec<u8>, writer_gen: Option<&str>) -> Request {
    let len = bytes.len().to_string();
    let mut hdrs = vec![
        ("host", "localhost"),
        ("content-length", len.as_str()),
        ("content-type", classify::TYPE),
    ];
    if let Some(g) = writer_gen {
        hdrs.push(("x-polis-comment-writer-gen", g));
    }
    Request {
        method: "POST".into(),
        target: PATH.into(),
        headers: Headers::from_raw(hdrs),
        body: bytes,
    }
}

fn outgoing_fixed_bytes(out: &Outgoing) -> &[u8] {
    match &out.body {
        crate::http::Body::Fixed(bytes) => bytes.as_slice(),
        crate::http::Body::Empty => &[],
        _ => panic!("expected fixed body"),
    }
}

fn header_value<'a>(out: &'a Outgoing, name: &str) -> Option<&'a str> {
    out.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn has_comment_not_started(out: &Outgoing) -> bool {
    header_value(out, "X-Polis-Comment-Dispatch") == Some("not-started")
}

fn expected_yes_digest(envelope: &[u8], generation: &str) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let hash = Sha256::new()
        .chain_update(envelope)
        .chain_update(generation.as_bytes())
        .finalize();
    format!("yes-v1 {hash:x}").into_bytes()
}

#[cfg(feature = "db-tests")]
fn mint_comment_token(
    signing: &jsonwebtoken::EncodingKey,
    uid: i32,
    pid: i32,
    cid: &str,
) -> String {
    let claims = serde_json::json!({
        "uid": uid,
        "pid": pid,
        "conversation_id": cid,
        "sub": format!("anon:{uid}"),
        "iss": "fixture",
        "aud": "fixture",
        "iat": 100,
        "exp": 9_999_999_999u64,
        "anonymous_participant": true,
    });
    format!(
        "Bearer {}",
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
            &claims,
            signing,
        )
        .unwrap()
    )
}

#[cfg(feature = "db-tests")]
fn expected_refuse_header(envelope: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("refuse-v1 {:x}", Sha256::digest(envelope))
}

#[test]
fn post_comments_classify_contract_and_safety() {
    use polis_queue_adapter::jobs::transport::Connector;
    let make_keys = || {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let private = String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap();
        let public = String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap();
        let keys = polis_auth::keys::Keys::from_environment(|name| match name {
            "JWT_PRIVATE_KEY" => Some(private.clone().into()),
            "JWT_PUBLIC_KEY" => Some(public.clone().into()),
            _ => None,
        })
        .unwrap();
        let signing = jsonwebtoken::EncodingKey::from_rsa_pem(private.as_bytes()).unwrap();
        (keys, signing)
    };
    let (keys, key) = make_keys();
    let (other_keys, other_key) = make_keys();
    let make_connector = || {
        let mut pg = postgres::Config::new();
        pg.host("127.0.0.1").port(1).user("postgres");
        Connector::Plain(Box::new(pg))
    };
    let cfg = config::Config {
        listen: String::new(),
        math_env: "python".into(),
        cache_size: 1,
        pca_cache_size: 1,
        pca_cache_bytes: crate::pca::DEFAULT_CACHE_BYTES,
        dev_mode: false,
        use_network_host: false,
        production: true,
        pool: db::Limits {
            size: 8,
            acquire_timeout: Duration::from_millis(50),
            statement_timeout: Duration::from_millis(3000),
            max_lifetime: Duration::from_millis(300000),
        },
    };

    let mint_with = |signing: &jsonwebtoken::EncodingKey, uid: i32, pid: i32, cid: &str| {
        let claims = serde_json::json!({
            "uid": uid,
            "pid": pid,
            "conversation_id": cid,
            "sub": format!("anon:{uid}"),
            "iss": "fixture",
            "aud": "fixture",
            "iat": 100,
            "exp": 9_999_999_999u64,
            "anonymous_participant": true,
        });
        format!(
            "Bearer {}",
            jsonwebtoken::encode(
                &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
                &claims,
                signing,
            )
            .unwrap()
        )
    };

    let build_app = |writer: Option<Writer>| {
        let mut app = App::new(&cfg, db::Pool::new(make_connector(), cfg.pool.clone()));
        app.post_comments = writer;
        Arc::new(app)
    };
    let build_writer = |verifier: participant::Verifier, admins: Vec<i32>, first_contact: bool| {
        let mut w = Writer::new(|_| Ok(make_connector()), verifier, admins, false, false).unwrap();
        w.conversations = post_votes::Conversations::parse(Some("2listed")).unwrap();
        if first_contact {
            w.identity = true;
            w.first_contact = Some(FirstContact {
                pool: db::Pool::writer(make_connector(), post_votes::first_contact_limits()),
                looks: db::Pool::new(make_connector(), post_votes::commit_look_limits()),
                keys: Arc::new(make_keys().0),
                issuer: "fixture".into(),
                audience: "fixture".into(),
            });
        }
        w.refresh_config_digest();
        w
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Writer off: classify and raw POST decline with 502.
    let off_app = build_app(None);
    let writer_a = build_writer(
        keys.verifier("fixture", "fixture").unwrap(),
        vec![99],
        false,
    );
    let digest_a = writer_a.config_digest.clone();
    let app_a = build_app(Some(writer_a));

    let body = r#"{"conversation_id":"2listed","txt":"ordinary comment"}"#;
    let tok = mint_with(&key, 2, 1, "2listed");
    let listed_env = comment_classify_envelope(1, &digest_a, PATH, Some(&tok), body);

    assert_eq!(
        rt.block_on(crate::dispatch(
            off_app.clone(),
            None,
            comment_classify_call(listed_env.clone())
        ))
        .status,
        502
    );
    let make_raw_post = || Request {
        method: "POST".into(),
        target: PATH.into(),
        headers: Headers::from_raw([
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("authorization", tok.as_str()),
        ]),
        body: body.as_bytes().to_vec(),
    };
    assert_eq!(
        rt.block_on(crate::dispatch(off_app.clone(), None, make_raw_post()))
            .status,
        502
    );

    // 2. Listed member returns 200 yes-v1 bound to envelope + generation with unreachable DB.
    let out = rt.block_on(crate::dispatch(
        app_a.clone(),
        None,
        comment_classify_call(listed_env.clone()),
    ));
    assert_eq!(out.status, 200);
    let gen_a = header_value(&out, classify::GENERATION)
        .expect("classify yes must return generation")
        .to_owned();
    assert_eq!(gen_a.len(), 64);
    assert!(gen_a.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        outgoing_fixed_bytes(&out),
        expected_yes_digest(&listed_env, &gen_a).as_slice()
    );

    // 3. Tokenless comment declines with 204 when first-contact is off, succeeds when on.
    let fc_off_env = comment_classify_envelope(2, &digest_a, PATH, None, body);
    assert_eq!(
        rt.block_on(crate::dispatch(
            app_a.clone(),
            None,
            comment_classify_call(fc_off_env)
        ))
        .status,
        204
    );
    let writer_fc = build_writer(keys.verifier("fixture", "fixture").unwrap(), vec![], true);
    let digest_fc = writer_fc.config_digest.clone();
    let app_fc = build_app(Some(writer_fc));
    let fc_on_env = comment_classify_envelope(3, &digest_fc, PATH, None, body);
    let out = rt.block_on(crate::dispatch(
        app_fc,
        None,
        comment_classify_call(fc_on_env.clone()),
    ));
    assert_eq!(out.status, 200);
    let gen_fc = header_value(&out, classify::GENERATION).unwrap().to_owned();
    assert_eq!(
        outgoing_fixed_bytes(&out),
        expected_yes_digest(&fc_on_env, &gen_fc).as_slice()
    );

    // 4. Unlisted, admin, extra/xid field, malformed JSON, bad signature and malformed envelopes -> 204.
    let mut skew_config = listed_env.clone();
    skew_config[32..96].copy_from_slice(&[b'f'; 64]);
    let unlisted_tok = mint_with(&key, 2, 1, "2other");
    let admin_tok = mint_with(&key, 99, 0, "2listed");
    let wrong_key_tok = mint_with(&other_key, 2, 1, "2listed");
    let declines = vec![
        skew_config.clone(),
        comment_classify_envelope(
            4,
            &digest_a,
            PATH,
            Some(&unlisted_tok),
            r#"{"conversation_id":"2other","txt":"unlisted"}"#,
        ),
        comment_classify_envelope(5, &digest_a, PATH, Some(&admin_tok), body),
        comment_classify_envelope(
            6,
            &digest_a,
            PATH,
            Some(&tok),
            r#"{"conversation_id":"2listed","txt":"xid","xid":"external"}"#,
        ),
        comment_classify_envelope(
            7,
            &digest_a,
            PATH,
            Some(&tok),
            r#"{"conversation_id":"2listed","txt":"extra","unexpected":1}"#,
        ),
        comment_classify_envelope(8, &digest_a, PATH, Some(&tok), "{not json"),
        comment_classify_envelope(9, &digest_a, PATH, Some(&wrong_key_tok), body),
        comment_classify_envelope(10, &digest_a, "/api/v3/votes", Some(&tok), body),
        body.as_bytes().to_vec(),
        listed_env[..listed_env.len() - 1].to_vec(),
    ];
    for bad in declines {
        let out = rt.block_on(crate::dispatch(
            app_a.clone(),
            None,
            comment_classify_call(bad),
        ));
        assert_eq!(out.status, 204);
    }

    // 5. Write-side envelope checks: raw POST, missing gen, flipped nonce, changed same-length
    //    body, config digest skew, wrong generation and disabled writer all return marked 502.
    let mut flipped_nonce = listed_env.clone();
    flipped_nonce[0] = if flipped_nonce[0] == b'0' { b'1' } else { b'0' };
    let mut changed_body = listed_env.clone();
    let last = changed_body.len() - 3;
    changed_body[last] = if changed_body[last] == b't' {
        b'x'
    } else {
        b't'
    };
    let wrong_gen = "a".repeat(64);
    assert_ne!(wrong_gen, gen_a);

    for req in [
        make_raw_post(),
        comment_write_envelope_call(listed_env.clone(), None),
        comment_write_envelope_call(flipped_nonce, Some(&gen_a)),
        comment_write_envelope_call(changed_body, Some(&gen_a)),
        comment_write_envelope_call(skew_config, Some(&gen_a)),
        comment_write_envelope_call(listed_env.clone(), Some(&wrong_gen)),
    ] {
        let out = rt.block_on(crate::dispatch(app_a.clone(), None, req));
        assert_eq!(out.status, 502);
        assert!(has_comment_not_started(&out));
    }

    let off = rt.block_on(crate::dispatch(
        off_app,
        None,
        comment_write_envelope_call(listed_env.clone(), Some(&gen_a)),
    ));
    assert_eq!(off.status, 502);
    assert!(has_comment_not_started(&off));

    // 6. Key rotation: a second separately keyed writer declines tokens signed by writer A's key.
    let writer_b = build_writer(
        other_keys.verifier("fixture", "fixture").unwrap(),
        vec![],
        false,
    );
    let digest_b = writer_b.config_digest.clone();
    let app_b = build_app(Some(writer_b));
    let env_for_b = comment_classify_envelope(11, &digest_b, PATH, Some(&tok), body);
    assert_eq!(
        rt.block_on(crate::dispatch(
            app_b.clone(),
            None,
            comment_classify_call(env_for_b)
        ))
        .status,
        204
    );
    let tok_b = mint_with(&other_key, 2, 1, "2listed");
    let valid_for_b = comment_classify_envelope(12, &digest_b, PATH, Some(&tok_b), body);
    assert_eq!(
        rt.block_on(crate::dispatch(
            app_b,
            None,
            comment_classify_call(valid_for_b)
        ))
        .status,
        200
    );

    // 7. All 64 classify permits held -> immediate 204 shed without touching DB, recovers on drop.
    let slots = tokio::sync::Semaphore::new(64);
    let held = slots.try_acquire_many(64).unwrap();
    let classify = || {
        rt.block_on(classify::Reader::new(&app_a).unwrap().answer_with_hook(
            comment_classify_call(listed_env.clone()),
            &slots,
            || {},
        ))
    };
    let shed_before = match health(&app_a) {
        Js::Obj(ref o) => o.get("classifyShed").and_then(|v| match v {
            Js::Num(n) => Some(*n as u64),
            _ => None,
        }),
        _ => None,
    }
    .unwrap();
    assert_eq!(classify().status, 204);
    let shed_after = match health(&app_a) {
        Js::Obj(ref o) => o.get("classifyShed").and_then(|v| match v {
            Js::Num(n) => Some(*n as u64),
            _ => None,
        }),
        _ => None,
    }
    .unwrap();
    assert!(shed_after > shed_before);
    drop(held);
    assert_eq!(classify().status, 200);
}

#[cfg(feature = "db-tests")]
#[test]
fn post_comments_classify_withdrawal_snapshot_race_returns_401() {
    let db = database::Database::new("comment_classify_withdrawal_race");
    let mut client = db.connect();
    client
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS treevite_login_codes(zid int, pid int, revoked boolean);
             INSERT INTO treevite_login_codes(zid, pid, revoked) VALUES (1, 2, true);",
        )
        .unwrap();
    let (mut writer, key) = database::writer(&db, vec![]);
    let live_revocations =
        polis_auth::revocation::Revocations::new(polis_auth::revocation::Snapshot::default());
    writer.set_revocations(live_revocations.clone());
    let digest = writer.config_digest.clone();
    let fx = database::fixture_of(&db, writer, key);
    let tok = mint_comment_token(&fx.key, 3, 2, CID);
    let body = format!(r#"{{"conversation_id":"{CID}","txt":"withdrawn race comment"}}"#);
    let extra =
        format!(r#"{{"conversation_id":"{CID}","txt":"withdrawn race comment","unexpected":1}}"#);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // Refresh after the empty snapshot check, before either shape can be declined.
    let slots = tokio::sync::Semaphore::new(1);
    for (idx, form) in [&body, &extra].into_iter().enumerate() {
        live_revocations.replace(polis_auth::revocation::Snapshot::default());
        let revoked = polis_auth::revocation::Snapshot::load(&mut client).unwrap();
        assert!(!revoked.is_empty());
        let env_bytes =
            comment_classify_envelope(100 + idx as u128, &digest, PATH, Some(&tok), form);
        let race_out = rt.block_on(classify::Reader::new(&fx.app).unwrap().answer_with_hook(
            comment_classify_call(env_bytes.clone()),
            &slots,
            || live_revocations.replace(revoked),
        ));
        assert_eq!(race_out.status, 401, "form {idx}");
        assert_eq!(
            header_value(&race_out, classify::CLASSIFY_HEADER),
            Some(expected_refuse_header(&env_bytes).as_str())
        );
        let race_json: serde_json::Value =
            serde_json::from_slice(outgoing_fixed_bytes(&race_out)).unwrap();
        assert_eq!(race_json["error"], "polis_err_treevite_session_revoked");
        assert_eq!(race_json["status"], 401);
    }

    // Subsequent requests across all five shapes (listed, unlisted, query string,
    // extra field, invalid JSON) must also return canonical digest-bound 401.
    let shapes = [
        (PATH, body.as_str()),
        (PATH, r#"{"conversation_id":"2unlisted","txt":"unlisted"}"#),
        ("/api/v3/comments?extra=1", body.as_str()),
        (
            PATH,
            r#"{"conversation_id":"2demo","txt":"extra","unexpected":1}"#,
        ),
        (PATH, "{invalid json"),
    ];
    for (idx, (target, shape_body)) in shapes.iter().enumerate() {
        let shape_env =
            comment_classify_envelope(200 + idx as u128, &digest, target, Some(&tok), shape_body);
        let out = rt.block_on(crate::dispatch(
            fx.app.clone(),
            None,
            comment_classify_call(shape_env.clone()),
        ));
        assert_eq!(out.status, 401, "shape {idx} must refuse with 401");
        assert_eq!(
            header_value(&out, classify::CLASSIFY_HEADER),
            Some(expected_refuse_header(&shape_env).as_str())
        );
    }

    let count: i64 = client
        .query_one("SELECT count(*) FROM comments", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 2);
}

#[cfg(feature = "db-tests")]
#[test]
fn post_comments_classify_and_write_end_to_end() {
    let db = database::Database::new("comment_classify_write_e2e");
    let (mut writer, key) = database::writer(&db, vec![]);
    let live_revocations =
        polis_auth::revocation::Revocations::new(polis_auth::revocation::Snapshot::default());
    writer.set_revocations(live_revocations.clone());
    let digest = writer.config_digest.clone();
    let fx = database::fixture_of(&db, writer, key);
    let tok = mint_comment_token(&fx.key, 2, 1, CID);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Ordinary listed comment: classify 200 -> write 200, 1 row stored.
    let body1 = format!(r#"{{"conversation_id":"{CID}","txt":"first classified comment"}}"#);
    let env1 = comment_classify_envelope(301, &digest, PATH, Some(&tok), &body1);
    let c1 = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_classify_call(env1.clone()),
    ));
    assert_eq!(c1.status, 200);
    let gen1 = header_value(&c1, classify::GENERATION).unwrap().to_owned();
    let w1 = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_write_envelope_call(env1, Some(&gen1)),
    ));
    assert_eq!(w1.status, 200);

    // 2. Duplicate comment: classify 200 -> write 409, still 1 row.
    let env_dup = comment_classify_envelope(302, &digest, PATH, Some(&tok), &body1);
    let c_dup = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_classify_call(env_dup.clone()),
    ));
    assert_eq!(c_dup.status, 200);
    let gen_dup = header_value(&c_dup, classify::GENERATION)
        .unwrap()
        .to_owned();
    let w_dup = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_write_envelope_call(env_dup, Some(&gen_dup)),
    ));
    assert_eq!(w_dup.status, 409);

    // 3. Two simultaneous identical comments -> one 200 and one 409, one new row.
    let body2 = format!(r#"{{"conversation_id":"{CID}","txt":"concurrent identical comment"}}"#);
    let env_a = comment_classify_envelope(303, &digest, PATH, Some(&tok), &body2);
    let env_b = comment_classify_envelope(304, &digest, PATH, Some(&tok), &body2);
    let gen_a = header_value(
        &rt.block_on(crate::dispatch(
            fx.app.clone(),
            None,
            comment_classify_call(env_a.clone()),
        )),
        classify::GENERATION,
    )
    .unwrap()
    .to_owned();
    let gen_b = header_value(
        &rt.block_on(crate::dispatch(
            fx.app.clone(),
            None,
            comment_classify_call(env_b.clone()),
        )),
        classify::GENERATION,
    )
    .unwrap()
    .to_owned();
    let (ra, rb) = rt.block_on(async {
        tokio::join!(
            crate::dispatch(
                fx.app.clone(),
                None,
                comment_write_envelope_call(env_a, Some(&gen_a))
            ),
            crate::dispatch(
                fx.app.clone(),
                None,
                comment_write_envelope_call(env_b, Some(&gen_b))
            ),
        )
    });
    let mut pair = [ra.status, rb.status];
    pair.sort_unstable();
    assert_eq!(pair, [200, 409]);

    // 4. Unlisted conversation declines at classify (204) and never reaches DB.
    let unlisted_tok = mint_comment_token(&fx.key, 2, 1, "2other");
    let env_unlisted = comment_classify_envelope(
        305,
        &digest,
        PATH,
        Some(&unlisted_tok),
        r#"{"conversation_id":"2other","txt":"unlisted"}"#,
    );
    assert_eq!(
        rt.block_on(crate::dispatch(
            fx.app.clone(),
            None,
            comment_classify_call(env_unlisted)
        ))
        .status,
        204
    );

    // 5. Post-classify withdrawal before write: classify answers 200 yes-v1, then
    //    withdrawal installs into snapshot before write arrives -> write returns 401, 0 new rows.
    let body3 = format!(r#"{{"conversation_id":"{CID}","txt":"revoked after yes"}}"#);
    let env3 = comment_classify_envelope(306, &digest, PATH, Some(&tok), &body3);
    let c3 = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_classify_call(env3.clone()),
    ));
    assert_eq!(c3.status, 200);
    let gen3 = header_value(&c3, classify::GENERATION).unwrap().to_owned();

    let mut client = db.connect();
    client
        .batch_execute(
            "CREATE TABLE IF NOT EXISTS treevite_login_codes(zid int, pid int, revoked boolean);
             INSERT INTO treevite_login_codes(zid, pid, revoked) VALUES (1, 1, true);",
        )
        .unwrap();
    live_revocations.replace(polis_auth::revocation::Snapshot::load(&mut client).unwrap());

    let w3 = rt.block_on(crate::dispatch(
        fx.app.clone(),
        None,
        comment_write_envelope_call(env3, Some(&gen3)),
    ));
    assert_eq!(w3.status, 401);

    let count: i64 = client
        .query_one("SELECT count(*) FROM comments", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 4);
}
