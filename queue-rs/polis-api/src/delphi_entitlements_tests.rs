//! The whole request against PostgreSQL, behind `db-tests`. Each test makes a
//! database of its own holding the table exactly as its migration creates it,
//! a users table keyed by uid, and the account mapping the identity resolver
//! reads. Every account and id is made up (the 9000xx range).
use super::*;
use crate::delphi_topic_map::tests::{app as base_app, text};
use base64::Engine;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use polis_queue_adapter::jobs::transport::Connector;
use postgres::NoTls;
use serde_json::{Value, json};

const GRANTEE: i32 = 900001;
const ADMIN: i32 = 900002;
const MEMBER: i32 = 900003;
const NO_EMAIL: i32 = 900004;
const ABSENT: i32 = 900099;

struct Db {
    admin: postgres::Client,
    name: String,
    config: postgres::Config,
}

impl Db {
    fn new(label: &str) -> Self {
        let mut config: postgres::Config = std::env::var("POLIS_API_TEST_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap();
        let mut admin = config.connect(NoTls).unwrap();
        let name = format!("delphi_entitlements_{label}_{}", std::process::id());
        admin
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .unwrap();
        config.dbname(&name);
        let db = Self {
            admin,
            name,
            config,
        };
        db.connect()
            .batch_execute(&format!(
                "CREATE FUNCTION public.now_as_millis() RETURNS bigint
                   AS $$ SELECT (extract(epoch FROM now()) * 1000)::bigint $$ LANGUAGE sql;
                 CREATE TABLE public.users(uid integer PRIMARY KEY, email varchar(256) UNIQUE);
                 CREATE TABLE public.oidc_user_mappings(
                   uid integer REFERENCES public.users(uid), oidc_sub text UNIQUE);
                 CREATE TABLE public.delphi_entitlements(
                   uid integer PRIMARY KEY REFERENCES public.users(uid) ON DELETE CASCADE,
                   granted_at bigint NOT NULL DEFAULT public.now_as_millis(),
                   granted_by integer REFERENCES public.users(uid) ON DELETE SET NULL,
                   source text NOT NULL CHECK(source IN ('auth0_role','site_admin')));
                 INSERT INTO users VALUES
                   ({GRANTEE}, 'grantee@example.invalid'),
                   ({ADMIN}, 'admin@example.invalid'),
                   ({MEMBER}, 'member@example.invalid'),
                   ({NO_EMAIL}, NULL);
                 INSERT INTO oidc_user_mappings VALUES
                   ({ADMIN}, 'fixture|admin'), ({MEMBER}, 'fixture|member');"
            ))
            .unwrap();
        db
    }
    fn connect(&self) -> postgres::Client {
        self.config.connect(NoTls).unwrap()
    }
    fn connector(&self) -> Connector {
        Connector::Plain(Box::new(self.config.clone()))
    }
    /// The route's three pools, each with its connection already open.
    fn entitlements(&self) -> Entitlements {
        Entitlements::with_pools(
            warm(db::Pool::new(self.connector(), read_limits())),
            warm(db::Pool::new(self.connector(), read_limits())),
            warm(db::Pool::writer(self.connector(), write_limits())),
        )
    }
    fn rows(&self) -> Vec<(i32, Option<i32>, String)> {
        self.connect()
            .query(
                "SELECT uid, granted_by, source FROM delphi_entitlements ORDER BY uid",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.admin.batch_execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ));
    }
}

/// The pool with its one connection opened, outside any request. A test of
/// what the route answers then does not also time a cold connect against the
/// request's deadline and statement bounds: on a loaded machine that connect
/// can take most of the deadline.
fn warm(pool: Arc<db::Pool>) -> Arc<db::Pool> {
    runtime().block_on(pool.with(|_| Ok(()))).unwrap();
    pool
}

/// A pool on a closed loopback port: every read fails at once.
fn down(limits: db::Limits, writer: bool) -> Arc<db::Pool> {
    let connector = Connector::Plain(Box::new(
        "postgresql://fixture@127.0.0.1:1/fixture".parse().unwrap(),
    ));
    if writer {
        db::Pool::writer(connector, limits)
    } else {
        db::Pool::new(connector, limits)
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

struct Signer {
    key: EncodingKey,
}

impl Signer {
    /// A made-up identity provider whose keys the app verifies against.
    fn new(app: &mut App) -> Self {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let jwks = serde_json::from_value(
            json!({"keys":[{"kty":"RSA","alg":"RS256","use":"sig","kid":"fixture",
            "n":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rsa.n().to_vec()),
            "e":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rsa.e().to_vec())}]}),
        )
        .unwrap();
        app.read_oidc = Some(Arc::new(crate::hybrid_read::Oidc::for_tests(
            crate::owner::Verifier::new(jwks, "issuer", "audience").unwrap(),
            "namespace/",
        )));
        Self {
            key: EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap(),
        }
    }
    fn sign(&self, claims: Value) -> String {
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some("fixture".into());
        format!("Bearer {}", encode(&h, &claims, &self.key).unwrap())
    }
    fn bearer(&self, sub: &str) -> String {
        let now = (crate::clock::now_ms() / 1000.0) as u64;
        self.sign(
            json!({"sub":sub,"iss":"issuer","aud":"audience","exp":now+300,
            "email":"fixture@example.invalid"}),
        )
    }
}

fn app(signer: &mut Option<Signer>) -> App {
    let mut app = base_app();
    app.legacy_admin_uids = vec![ADMIN];
    *signer = Some(Signer::new(&mut app));
    app
}

fn request(method: &str, auth: Option<&str>, body: Option<Value>) -> Request {
    let mut headers = vec![("host", "localhost"), ("x-forwarded-proto", "https")];
    if let Some(auth) = auth {
        headers.push(("authorization", auth));
    }
    if body.is_some() {
        headers.push(("content-type", "application/json"));
    }
    Request {
        method: method.into(),
        target: PATH.into(),
        headers: crate::http::Headers::from_raw(headers),
        body: body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    }
}

/// Status and parsed body of one whole request.
fn call(e: &Entitlements, app: &App, req: &Request) -> (u16, Value) {
    let out = runtime().block_on(serve(e, app, req, route::res_for_tests(200)));
    let body = serde_json::from_str(&text(&out)).unwrap();
    (out.status, body)
}

fn refused(answer: &(u16, Value), status: u16, code: &str) {
    assert_eq!(answer.0, status, "{answer:?}");
    assert_eq!(answer.1["error"], code, "{answer:?}");
}

#[test]
fn a_signed_permission_claim_cannot_manage_permission_rows() {
    // Match the authority test's split spelling: this fixture supplies the
    // legacy claim, but no Rust authorization code may read it.
    const POLIS_2_CLAIM: &str = concat!("namespace/delphi", "_enabled");
    let db = Db::new("claim_is_not_admin");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let token = signer.unwrap().sign(json!({
        "sub":"fixture|member", "iss":"issuer", "aud":"audience",
        "exp":(crate::clock::now_ms()/1000.0) as u64 + 300,
        "email":"fixture@example.invalid", (POLIS_2_CLAIM):true
    }));
    for (method, body) in [
        ("GET", None),
        ("POST", Some(json!({"uid": GRANTEE}))),
        ("DELETE", Some(json!({"uid": GRANTEE}))),
    ] {
        let (status, body) = call(&e, &app, &request(method, Some(&token), body));
        assert_eq!(status, 403, "{method}: {body}");
        assert_eq!(body["error"], code::NOT_SITE_ADMIN);
    }
    assert!(db.rows().is_empty());
}

#[test]
fn give_twice_list_remove_twice() {
    let db = Db::new("cycle");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let grant = || request("POST", Some(&admin), Some(json!({"uid": GRANTEE})));
    let revoke = || request("DELETE", Some(&admin), Some(json!({"uid": GRANTEE})));

    let (status, first) = call(&e, &app, &grant());
    assert_eq!(status, 200, "{first}");
    let change: ChangeResponse = serde_json::from_value(first.clone()).unwrap();
    assert!(change.changed);
    let row = change.row.clone().unwrap();
    assert_eq!(row.uid, GRANTEE);
    // The giver is the caller, not anything the body could say.
    assert_eq!(row.granted_by, Some(ADMIN));
    assert_eq!(row.source, Source::SiteAdmin);
    assert_eq!(row.email.as_deref(), Some("grantee@example.invalid"));
    assert!(row.granted_at > 1_700_000_000_000);

    // Again: the same row, unchanged, and a different source overwrites nothing.
    let (status, again) = call(&e, &app, &grant());
    assert_eq!(status, 200);
    assert_eq!(again["changed"], false);
    assert_eq!(again["row"], first["row"]);
    let (status, other_source) = call(
        &e,
        &app,
        &request(
            "POST",
            Some(&admin),
            Some(json!({"uid": GRANTEE, "source": "auth0_role"})),
        ),
    );
    assert_eq!(status, 200);
    assert_eq!(other_source["changed"], false);
    assert_eq!(other_source["row"]["source"], "site_admin");
    assert_eq!(db.rows(), vec![(GRANTEE, Some(ADMIN), "site_admin".into())]);

    let (status, list) = call(&e, &app, &request("GET", Some(&admin), None));
    assert_eq!(status, 200);
    let list: ListResponse = serde_json::from_value(list).unwrap();
    assert_eq!(list.rows, vec![row.clone()]);
    assert!(!list.truncated);

    let (status, removed) = call(&e, &app, &revoke());
    assert_eq!(status, 200);
    let removed: ChangeResponse = serde_json::from_value(removed).unwrap();
    assert!(removed.changed);
    assert_eq!(removed.row, Some(row));
    let (status, again) = call(&e, &app, &revoke());
    assert_eq!(status, 200);
    assert_eq!(
        again,
        json!({"uid": GRANTEE, "changed": false, "row": null})
    );
    assert!(db.rows().is_empty());

    // A row given with the other source says so, and an account with no
    // email lists null.
    let (status, given) = call(
        &e,
        &app,
        &request(
            "POST",
            Some(&admin),
            Some(json!({"uid": NO_EMAIL, "source": "auth0_role"})),
        ),
    );
    assert_eq!(status, 200);
    assert_eq!(given["row"]["source"], "auth0_role");
    assert_eq!(given["row"]["email"], Value::Null);
}

#[test]
fn an_account_that_does_not_exist_is_404_and_nothing_is_written() {
    let db = Db::new("absent");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let answer = call(
        &e,
        &app,
        &request("POST", Some(&admin), Some(json!({"uid": ABSENT}))),
    );
    refused(&answer, 404, code::NO_ACCOUNT);
    assert!(db.rows().is_empty());
    // Removing a row that was never there is not an error.
    let (status, body) = call(
        &e,
        &app,
        &request("DELETE", Some(&admin), Some(json!({"uid": ABSENT}))),
    );
    assert_eq!(status, 200);
    assert_eq!(body["changed"], false);
}

#[test]
fn who_is_refused_and_with_which_code() {
    let db = Db::new("refusals");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let signer = signer.unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let unverified = [
        None,
        Some("Basic Zml4dHVyZTpmaXh0dXJl".to_owned()),
        Some("Bearer".to_owned()),
        Some("Bearer not-a-token".to_owned()),
        // Signed by the right key, but expired.
        Some(signer.sign(
            json!({"sub":"fixture|admin","iss":"issuer","aud":"audience",
            "exp":now-600,"email":"fixture@example.invalid"}),
        )),
        // Signed, for another audience.
        Some(signer.sign(
            json!({"sub":"fixture|admin","iss":"issuer","aud":"elsewhere",
            "exp":now+300,"email":"fixture@example.invalid"}),
        )),
        // Verified, but the subject has no account.
        Some(signer.bearer("fixture|nobody")),
        // A participant's token, however well signed, is never an administrator's.
        Some(signer.sign(
            json!({"anonymous_participant":true,"conversation_id":"2fixture",
            "uid":ADMIN,"pid":1,"iss":"issuer","aud":"audience","exp":now+300}),
        )),
    ];
    let member = signer.bearer("fixture|member");
    for method in ["GET", "POST", "DELETE"] {
        let body = (method != "GET").then(|| json!({"uid": GRANTEE}));
        for auth in &unverified {
            let answer = call(&e, &app, &request(method, auth.as_deref(), body.clone()));
            refused(&answer, 401, code::AUTH_REQUIRED);
        }
        // A verified account that is not a site administrator.
        let answer = call(&e, &app, &request(method, Some(&member), body.clone()));
        refused(&answer, 403, code::NOT_SITE_ADMIN);
    }
    // A cookie confers nothing.
    let mut cookie = request("GET", None, None);
    cookie.headers = crate::http::Headers::from_raw([
        ("host", "localhost"),
        ("cookie", "token2=fixture; uid2=900002"),
    ]);
    refused(&call(&e, &app, &cookie), 401, code::AUTH_REQUIRED);
    assert!(db.rows().is_empty());

    // Shape is refused before identity: no credential is needed to learn it.
    refused(
        &call(
            &e,
            &app,
            &request("PUT", None, Some(json!({"uid": GRANTEE}))),
        ),
        405,
        code::METHOD,
    );
    refused(
        &call(
            &e,
            &app,
            &request("POST", None, Some(json!({"uid": GRANTEE, "x": 1}))),
        ),
        400,
        code::BAD_REQUEST,
    );
}

#[test]
fn an_email_finds_its_one_account_for_a_give_and_a_removal() {
    let db = Db::new("by_email");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let ask =
        |method: &str, email: &str| request(method, Some(&admin), Some(json!({"email": email})));

    let (status, given) = call(&e, &app, &ask("POST", "grantee@example.invalid"));
    assert_eq!(status, 200, "{given}");
    assert_eq!(given["uid"], GRANTEE);
    assert_eq!(given["changed"], true);
    assert_eq!(given["row"]["granted_by"], ADMIN);
    assert_eq!(given["row"]["email"], "grantee@example.invalid");
    // Typed with capitals, the account stored in lower case is still found.
    let (status, again) = call(&e, &app, &ask("POST", "Grantee@Example.invalid"));
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["uid"], GRANTEE);
    assert_eq!(again["changed"], false);
    assert_eq!(db.rows(), vec![(GRANTEE, Some(ADMIN), "site_admin".into())]);
    let (status, removed) = call(&e, &app, &ask("DELETE", "grantee@example.invalid"));
    assert_eq!(status, 200, "{removed}");
    assert_eq!(removed["uid"], GRANTEE);
    assert_eq!(removed["changed"], true);
    assert!(db.rows().is_empty());

    // No account: refused, nothing written. An account with no email is not
    // matched by anything, and a wildcard is a letter like any other.
    for method in ["POST", "DELETE"] {
        for email in ["nobody@example.invalid", "%@example.invalid"] {
            refused(
                &call(&e, &app, &ask(method, email)),
                404,
                code::NO_ACCOUNT_EMAIL,
            );
        }
    }

    // Two accounts whose emails differ only in capitals: refused when both
    // match, and never guessed.
    db.connect()
        .batch_execute("INSERT INTO users VALUES (900005, 'Grantee@Example.invalid')")
        .unwrap();
    for method in ["POST", "DELETE"] {
        refused(
            &call(&e, &app, &ask(method, "Grantee@Example.invalid")),
            409,
            code::EMAIL_AMBIGUOUS,
        );
    }
    assert!(db.rows().is_empty());
}

#[test]
fn an_email_is_never_looked_up_for_anyone_but_a_site_administrator() {
    let db = Db::new("email_refused");
    // The pool the lookup uses is down: reaching it would be a 500, as it is for
    // the site administrator, who does reach it.
    let e = Entitlements::with_pools(
        warm(db::Pool::new(db.connector(), read_limits())),
        down(read_limits(), false),
        warm(db::Pool::writer(db.connector(), write_limits())),
    );
    let mut signer = None;
    let app = app(&mut signer);
    let member = signer.as_ref().unwrap().bearer("fixture|member");
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let lookup = Some(json!({"email": "grantee@example.invalid"}));
    refused(
        &call(&e, &app, &request("POST", Some(&admin), lookup)),
        500,
        code::READ,
    );
    for method in ["POST", "DELETE"] {
        // An email that has an account and one that has none are answered
        // alike: the answer cannot tell a member which emails have accounts.
        for email in ["grantee@example.invalid", "nobody@example.invalid"] {
            let body = Some(json!({"email": email}));
            refused(
                &call(&e, &app, &request(method, Some(&member), body.clone())),
                403,
                code::NOT_SITE_ADMIN,
            );
            refused(
                &call(&e, &app, &request(method, None, body)),
                401,
                code::AUTH_REQUIRED,
            );
        }
    }
    assert!(db.rows().is_empty());
}

#[test]
fn the_caller_is_told_about_itself_alone() {
    let db = Db::new("caller");
    // The list and write pools are down: the answer needs the identity only.
    let e = Entitlements::with_pools(
        warm(db::Pool::new(db.connector(), read_limits())),
        down(read_limits(), false),
        down(write_limits(), true),
    );
    let mut signer = None;
    let app = app(&mut signer);
    let signer = signer.unwrap();
    let ask = |auth: Option<&str>| {
        let mut req = request("GET", auth, None);
        req.target = format!("{PATH}?caller=me");
        call(&e, &app, &req)
    };
    assert_eq!(
        ask(Some(&signer.bearer("fixture|admin"))),
        (200, json!({"site_admin": true}))
    );
    assert_eq!(
        ask(Some(&signer.bearer("fixture|member"))),
        (200, json!({"site_admin": false}))
    );
    for auth in [None, Some("Bearer not-a-token".to_owned())] {
        refused(&ask(auth.as_deref()), 401, code::AUTH_REQUIRED);
    }
    refused(
        &ask(Some(&signer.bearer("fixture|nobody"))),
        401,
        code::AUTH_REQUIRED,
    );
}

#[test]
fn the_list_is_ordered_and_says_when_it_was_cut() {
    let db = Db::new("truncated");
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let full = db.entitlements();
    for uid in [NO_EMAIL, GRANTEE, MEMBER] {
        let (status, body) = call(
            &full,
            &app,
            &request("POST", Some(&admin), Some(json!({"uid": uid}))),
        );
        assert_eq!(status, 200, "grant {uid}: {body}");
    }
    let listed = |label: &str, e: &Entitlements| {
        let started = std::time::Instant::now();
        let (status, body) = call(e, &app, &request("GET", Some(&admin), None));
        let took = started.elapsed();
        assert_eq!(status, 200, "{label}: {body} after {took:?}");
        let list: ListResponse = serde_json::from_value(body).unwrap();
        (
            list.rows.iter().map(|r| r.uid).collect::<Vec<_>>(),
            list.truncated,
        )
    };
    assert_eq!(
        listed("the pools that made the grants", &full),
        (vec![GRANTEE, MEMBER, NO_EMAIL], false)
    );
    assert_eq!(
        listed("new pools, limit 3", &db.entitlements().with_max_rows(3)),
        (vec![GRANTEE, MEMBER, NO_EMAIL], false)
    );
    assert_eq!(
        listed("new pools, limit 2", &db.entitlements().with_max_rows(2)),
        (vec![GRANTEE, MEMBER], true)
    );
}

#[test]
fn a_failed_database_read_or_write_is_500_with_its_code() {
    let db = Db::new("failures");
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let grant = || request("POST", Some(&admin), Some(json!({"uid": GRANTEE})));
    let up = || warm(db::Pool::new(db.connector(), read_limits()));
    let writer = || warm(db::Pool::writer(db.connector(), write_limits()));

    // The identity read cannot be made: never a refusal, never a write.
    let e = Entitlements::with_pools(down(read_limits(), false), up(), writer());
    refused(
        &call(&e, &app, &request("GET", Some(&admin), None)),
        500,
        code::READ,
    );
    refused(&call(&e, &app, &grant()), 500, code::READ);
    // The list read.
    let e = Entitlements::with_pools(up(), down(read_limits(), false), writer());
    refused(
        &call(&e, &app, &request("GET", Some(&admin), None)),
        500,
        code::READ,
    );
    // The write.
    let e = Entitlements::with_pools(up(), up(), down(write_limits(), true));
    refused(&call(&e, &app, &grant()), 500, code::WRITE);
    refused(
        &call(
            &e,
            &app,
            &request("DELETE", Some(&admin), Some(json!({"uid": GRANTEE}))),
        ),
        500,
        code::WRITE,
    );
    assert!(db.rows().is_empty());
}

#[test]
fn a_fifth_request_in_flight_is_503() {
    let db = Db::new("busy");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    let held: Vec<_> = (0..IN_FLIGHT)
        .map(|_| e.in_flight.clone().try_acquire_owned().unwrap())
        .collect();
    refused(
        &call(&e, &app, &request("GET", Some(&admin), None)),
        503,
        code::BUSY,
    );
    drop(held);
    assert_eq!(call(&e, &app, &request("GET", Some(&admin), None)).0, 200);
}

#[test]
fn a_locked_table_fails_the_route_within_its_bounds_and_the_participation_path_answers() {
    let db = Db::new("locked");
    let e = db.entitlements();
    let mut signer = None;
    let app = app(&mut signer);
    let admin = signer.as_ref().unwrap().bearer("fixture|admin");
    // A pool of its own standing in for the vote writer's.
    let participation = db::Pool::new(db.connector(), read_limits());

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let mut locker = db.connect();
    let holder = std::thread::spawn(move || {
        locker
            .batch_execute("BEGIN; LOCK TABLE delphi_entitlements IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        ready_tx.send(()).unwrap();
        release_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        locker.batch_execute("ROLLBACK").unwrap();
    });
    ready_rx.recv().unwrap();

    for (method, failed) in [
        ("POST", code::WRITE),
        ("DELETE", code::WRITE),
        ("GET", code::READ),
    ] {
        let body = (method != "GET").then(|| json!({"uid": GRANTEE}));
        let started = std::time::Instant::now();
        refused(
            &call(&e, &app, &request(method, Some(&admin), body)),
            500,
            failed,
        );
        // Within the route's own deadline, with room for a slow machine.
        assert!(
            started.elapsed() < std::time::Duration::from_millis(900),
            "{method} took {:?}",
            started.elapsed()
        );
        assert!(runtime().block_on(participation.ping()));
    }
    release_tx.send(()).unwrap();
    holder.join().unwrap();

    // Released: the same requests succeed, and nothing was half-written.
    assert!(db.rows().is_empty());
    let (status, body) = call(
        &e,
        &app,
        &request("POST", Some(&admin), Some(json!({"uid": GRANTEE}))),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(db.rows().len(), 1);
}

#[test]
fn the_identity_and_list_pools_are_read_only() {
    let db = Db::new("read_only");
    let e = db.entitlements();
    let rt = runtime();
    for pool in [&e.identity, &e.list] {
        let error = rt
            .block_on(pool.with(|c| Ok(c.batch_execute("DELETE FROM delphi_entitlements")?)))
            .unwrap_err();
        assert!(format!("{error:#}").contains("read-only"), "{error:#}");
    }
    // The write pool can write, and only through one statement at a time.
    rt.block_on(e.write.with(|c| {
        Ok(c.batch_execute(&format!(
            "INSERT INTO delphi_entitlements(uid, source) VALUES ({GRANTEE}, 'site_admin')"
        ))?)
    }))
    .unwrap();
    assert_eq!(db.rows().len(), 1);
    drop(rt);
}
