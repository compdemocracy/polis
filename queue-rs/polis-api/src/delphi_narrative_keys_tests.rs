//! The key routes against a database built by the release migrations
//! (000052 and 000054 included), served as the routes are in production: the
//! routes' pool logs in as a login of its own whose session role is
//! `polis_narrative_api` (`ALTER ROLE <login> IN DATABASE <db> SET role`), and
//! the identity pool reads Node's tables with the applying login. Every
//! account, id and blob is made up (the 9000xx range; a ciphertext of zeros).
//!
//! Needs `--features db-tests` and POLIS_API_TEST_DATABASE_URL (a superuser
//! URL to a throwaway server that trusts local logins).
use super::tests::{ID, SEALING, add_body, request};
use super::*;
use crate::delphi_topic_map::tests::migrated_database_tests::Migrated;
use crate::delphi_topic_map::tests::{app as base_app, text};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use polis_queue_adapter::jobs::transport::Connector;
use postgres::NoTls;
use serde_json::{Value, json};

/// Holds a Polis 2 permission row.
const OWNER: i32 = 900001;
/// On `ADMIN_UIDS`, with no permission row.
const ADMIN: i32 = 900002;
/// Another account with a permission row.
const OTHER: i32 = 900003;
/// Signed in, with neither.
const PLAIN: i32 = 900004;

fn id(n: u8) -> String {
    format!("0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a{n:02x}")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The pool with its connection already open, outside any request.
fn warm(pool: Arc<db::Pool>) -> Arc<db::Pool> {
    runtime().block_on(pool.with(|_| Ok(()))).unwrap();
    pool
}

struct Signer {
    key: EncodingKey,
}

impl Signer {
    fn new(app: &mut App) -> Self {
        let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
        let url = |b: Vec<u8>| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let jwks = serde_json::from_value(json!({"keys":[{"kty":"RSA","alg":"RS256","use":"sig",
            "kid":"fixture","n":url(rsa.n().to_vec()),"e":url(rsa.e().to_vec())}]}))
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
    fn now() -> u64 {
        (crate::clock::now_ms() / 1000.0) as u64
    }
    fn bearer(&self, sub: &str) -> String {
        self.sign(
            json!({"sub":sub,"iss":"issuer","aud":"audience","exp":Self::now()+300,
            "email":"fixture@example.invalid"}),
        )
    }
}

/// The routes' login, a cluster role: dropped after the database is.
struct Login {
    admin: postgres::Config,
    name: String,
}
impl Drop for Login {
    fn drop(&mut self) {
        if let Ok(mut su) = self.admin.connect(NoTls) {
            let _ = su.batch_execute(&format!("DROP ROLE IF EXISTS {}", self.name));
        }
    }
}

struct Fixture {
    // Fields drop in order: the app and its pools, the database, the login.
    app: App,
    signer: Signer,
    db: Migrated,
    _login: Login,
}

impl Fixture {
    fn new() -> Self {
        let db = Migrated::new();
        let admin: postgres::Config = std::env::var("POLIS_API_TEST_DATABASE_URL")
            .unwrap()
            .parse()
            .unwrap();
        let login = Login {
            admin,
            name: format!("narrative_keys_api_{}", std::process::id()),
        };
        db.connect("postgres")
            .batch_execute(&format!(
                "DROP ROLE IF EXISTS {l}; CREATE ROLE {l} LOGIN; GRANT {ROLE} TO {l};
                 ALTER ROLE {l} IN DATABASE {d} SET role = '{ROLE}';",
                l = login.name,
                d = db.name
            ))
            .unwrap();
        db.connect(&db.app)
            .batch_execute(&format!(
                "INSERT INTO users(uid,hname) VALUES ({OWNER},'generated owner'),({ADMIN},'generated admin'),
                   ({OTHER},'generated other'),({PLAIN},'generated plain');
                 INSERT INTO oidc_user_mappings(oidc_sub,uid) VALUES ('fixture|owner',{OWNER}),
                   ('fixture|admin',{ADMIN}),('fixture|other',{OTHER}),('fixture|plain',{PLAIN});
                 INSERT INTO delphi_entitlements(uid,source) VALUES ({OWNER},'site_admin'),({OTHER},'site_admin');"
            ))
            .unwrap();
        let mut app = base_app();
        app.legacy_admin_uids = vec![ADMIN];
        let signer = Signer::new(&mut app);
        let keys = NarrativeKeys::new(
            warm(db::Pool::writer(
                Connector::Plain(Box::new(db.config(&db.name, &login.name))),
                pool_limits(),
            )),
            warm(db::Pool::new(
                Connector::Plain(Box::new(db.config(&db.name, &db.app))),
                auth_pool_limits(),
            )),
            vec![SEALING.into(), "local-fixture-key".into()],
        );
        app.delphi_narrative_keys = Some(keys);
        Self {
            app,
            signer,
            db,
            _login: login,
        }
    }

    fn keys(&self) -> &NarrativeKeys {
        self.app.delphi_narrative_keys.as_ref().unwrap()
    }

    /// One whole request through the dispatcher's entry: status and body.
    fn call(&self, method: &str, who: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let token = who.map(|sub| self.signer.bearer(sub));
        self.call_raw(method, token.as_deref(), body)
    }

    fn call_raw(&self, method: &str, auth: Option<&str>, body: Option<Value>) -> (u16, Value) {
        let mut headers = vec![("x-forwarded-proto", "https")];
        if let Some(auth) = auth {
            headers.push(("authorization", auth));
        }
        if body.is_some() {
            headers.push(("content-type", "application/json"));
        }
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let out = runtime().block_on(handle(
            &self.app,
            &request(method, PATH, &headers, body.as_bytes()),
            route::res_for_tests(200),
        ));
        let text = text(&out);
        // No answer carries the blob, under any name.
        assert!(
            !text.contains("\"sealed\"")
                && !text.contains("\"ciphertext\"")
                && !text.contains("AAAAAAAAAAAA"),
            "{text}"
        );
        (out.status, serde_json::from_str(&text).unwrap())
    }

    fn add(&self, who: &str, credential_id: &str) -> (u16, Value) {
        self.call("POST", Some(who), Some(add_body(credential_id, SEALING)))
    }

    fn revoke(&self, who: &str, credential_id: &str) -> (u16, Value) {
        self.call(
            "DELETE",
            Some(who),
            Some(json!({"credential_id": credential_id})),
        )
    }

    /// The rows as the tables' owner sees them, blob length included.
    fn rows(&self) -> Vec<(String, i32, String, Option<i32>)> {
        self.db
            .connect(&self.db.app)
            .query(
                "SELECT credential_id::text, owner_uid, status, octet_length(sealed) \
                 FROM narrative_credentials ORDER BY created_at, credential_id",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }

    fn events(&self) -> Vec<(String, Option<i32>, String, String)> {
        self.db
            .connect(&self.db.app)
            .query(
                "SELECT credential_id::text, uid, event, actor FROM narrative_credential_events ORDER BY event_id",
                &[],
            )
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }
}

fn refused(answer: &(u16, Value), status: u16, code: &str) {
    assert_eq!(answer.0, status, "{answer:?}");
    assert_eq!(answer.1["code"], code, "{answer:?}");
}

#[test]
fn add_list_revoke_round_trip_as_the_narrative_role() {
    let f = Fixture::new();
    // The routes' login acts as the role, and the startup check says so; the
    // applying login does not pass it.
    runtime().block_on(f.keys().check_login()).unwrap();
    let wrong = NarrativeKeys::new(
        db::Pool::writer(
            Connector::Plain(Box::new(f.db.config(&f.db.name, &f.db.app))),
            pool_limits(),
        ),
        f.keys().auth.clone(),
        vec![SEALING.into()],
    );
    assert!(runtime().block_on(wrong.check_login()).is_err());

    let (status, added) = f.add("fixture|owner", ID);
    assert_eq!(status, 201, "{added}");
    let row = KeyRow::read(&added).unwrap();
    assert_eq!(
        (
            row.credential_id.as_str(),
            row.provider.as_str(),
            row.hint.as_str(),
            row.status.as_str(),
            row.monthly_ceiling_cents
        ),
        (ID, "anthropic", "wxyz", "active", 2000)
    );
    assert!(row.created_at > 1_700_000_000_000 && row.status_at >= row.created_at);
    // The blob went in whole; the answer never carried it.
    assert_eq!(
        f.rows(),
        vec![(ID.into(), OWNER, "active".into(), Some(512))]
    );
    let stored: Vec<u8> =
        f.db.connect(&f.db.app)
            .query_one("SELECT sealed FROM narrative_credentials", &[])
            .unwrap()
            .get(0);
    assert_eq!(
        stored,
        base64::engine::general_purpose::STANDARD
            .decode(super::tests::ciphertext())
            .unwrap()
    );
    let sealing_ref: String =
        f.db.connect(&f.db.app)
            .query_one("SELECT sealing_key_ref FROM narrative_credentials", &[])
            .unwrap()
            .get(0);
    assert_eq!(sealing_ref, SEALING);
    assert_eq!(
        f.events(),
        vec![(ID.into(), Some(OWNER), "added".into(), "owner".into())]
    );

    let (status, list) = f.call("GET", Some("fixture|owner"), None);
    assert_eq!(status, 200, "{list}");
    assert_eq!(
        ListKeysResponse::read(&list).unwrap().keys,
        vec![row.clone()]
    );

    let (status, revoked) = f.revoke("fixture|owner", ID);
    assert_eq!(status, 200, "{revoked}");
    let revoked = KeyRow::read(&revoked).unwrap();
    assert_eq!(revoked.status, "revoked");
    assert!(revoked.status_at >= row.status_at);
    assert_eq!(f.rows(), vec![(ID.into(), OWNER, "revoked".into(), None)]);
    assert_eq!(f.events().len(), 2);
    assert_eq!(
        f.events()[1],
        (ID.into(), Some(OWNER), "revoked".into(), "owner".into())
    );
    // Again: the same row, and no second event.
    let (status, again) = f.revoke("fixture|owner", ID);
    assert_eq!(status, 200);
    assert_eq!(KeyRow::read(&again).unwrap(), revoked);
    assert_eq!(f.events().len(), 2);
    let (_, list) = f.call("GET", Some("fixture|owner"), None);
    assert_eq!(ListKeysResponse::read(&list).unwrap().keys, vec![revoked]);

    // The role's own session: it may not read the blob, or anyone's votes.
    let denied = |sql: &'static str| {
        runtime()
            .block_on(f.keys().pool.with(move |c| Ok(c.query(sql, &[])?.len())))
            .is_err()
    };
    assert!(denied("SELECT sealed FROM narrative_credentials"));
    assert!(denied("SELECT * FROM narrative_credentials"));
    assert!(denied("SELECT 1 FROM votes LIMIT 1"));
    assert!(!denied("SELECT credential_id FROM narrative_credentials"));
}

#[test]
fn an_unknown_sealing_key_is_refused_and_nothing_is_stored() {
    let f = Fixture::new();
    let answer = f.call(
        "POST",
        Some("fixture|owner"),
        Some(add_body(ID, "arn:aws:kms:us-east-1:000000000000:key/other")),
    );
    refused(&answer, 422, code::UNKNOWN_SEALING_KEY);
    assert!(f.rows().is_empty() && f.events().is_empty());
    // The other accepted name is accepted.
    let (status, _) = f.call(
        "POST",
        Some("fixture|owner"),
        Some(add_body(ID, "local-fixture-key")),
    );
    assert_eq!(status, 201);
}

#[test]
fn another_accounts_key_is_no_such_key() {
    let f = Fixture::new();
    assert_eq!(f.add("fixture|owner", ID).0, 201);
    refused(&f.revoke("fixture|other", ID), 422, code::NO_SUCH_KEY);
    refused(
        &f.revoke("fixture|owner", &id(0x77)),
        422,
        code::NO_SUCH_KEY,
    );
    assert_eq!(
        f.rows(),
        vec![(ID.into(), OWNER, "active".into(), Some(512))]
    );
    assert_eq!(f.events().len(), 1);
    let (status, list) = f.call("GET", Some("fixture|other"), None);
    assert_eq!(status, 200);
    assert_eq!(list, json!({"keys": []}));
    // The same credential id again, by anyone, stores nothing.
    refused(&f.add("fixture|other", ID), 409, EXISTS);
    refused(&f.add("fixture|owner", ID), 409, EXISTS);
    assert_eq!(f.rows().len(), 1);
    assert_eq!(f.events().len(), 1);
}

#[test]
fn an_account_holds_at_most_five_keys_that_are_not_revoked() {
    let f = Fixture::new();
    for n in 0..5 {
        let (status, body) = f.add("fixture|owner", &id(n));
        assert_eq!(status, 201, "{n}: {body}");
    }
    refused(&f.add("fixture|owner", &id(5)), 409, code::TOO_MANY_KEYS);
    assert_eq!(f.rows().len(), 5);
    // Another account has its own five.
    assert_eq!(f.add("fixture|other", &id(0x40)).0, 201);
    // A revoked key frees a place.
    assert_eq!(f.revoke("fixture|owner", &id(2)).0, 200);
    assert_eq!(f.add("fixture|owner", &id(5)).0, 201);
    refused(&f.add("fixture|owner", &id(6)), 409, code::TOO_MANY_KEYS);
    let (_, list) = f.call("GET", Some("fixture|owner"), None);
    let keys = ListKeysResponse::read(&list).unwrap().keys;
    assert_eq!(keys.len(), 6);
    assert_eq!(keys[0].credential_id, id(5), "newest first");
    assert_eq!(keys.iter().filter(|k| k.status == "revoked").count(), 1);
}

/// These routes always use rows, independently of Node's source setting.
/// A verified legacy claim must never revive a removed permission.
#[test]
fn a_permission_row_decides_even_when_the_signed_claim_disagrees() {
    // Match the authority test's split spelling: this fixture supplies the
    // legacy claim, but no Rust authorization code may read it.
    const POLIS_2_CLAIM: &str = concat!("namespace/delphi", "_enabled");
    let f = Fixture::new();
    let token = f.signer.sign(json!({
        "sub":"fixture|plain", "iss":"issuer", "aud":"audience",
        "exp":Signer::now()+300, "email":"fixture@example.invalid",
        (POLIS_2_CLAIM):true
    }));
    let add = |credential_id: &str| {
        f.call_raw("POST", Some(&token), Some(add_body(credential_id, SEALING)))
    };
    refused(&add(ID), 403, code::NOT_PERMITTED);
    assert!(f.rows().is_empty() && f.events().is_empty());

    // A row-only owner is admitted, without any legacy claim.
    assert_eq!(f.add("fixture|owner", &id(1)).0, 201);
    f.db.connect(&f.db.app)
        .execute(
            "INSERT INTO delphi_entitlements(uid,source) VALUES ($1,'site_admin')",
            &[&PLAIN],
        )
        .unwrap();
    assert_eq!(add(ID).0, 201);
    f.db.connect(&f.db.app)
        .execute("DELETE FROM delphi_entitlements WHERE uid=$1", &[&PLAIN])
        .unwrap();
    // Reuse the very same token, with the claim still true.
    refused(&add(&id(2)), 403, code::NOT_PERMITTED);
    assert_eq!(f.rows().len(), 2);
    assert_eq!(f.events().len(), 2);

    // Loss of permission must not prevent managing one's already stored keys.
    let (status, list) = f.call_raw("GET", Some(&token), None);
    assert_eq!(status, 200);
    assert_eq!(ListKeysResponse::read(&list).unwrap().keys.len(), 1);
    assert_eq!(
        f.call_raw("DELETE", Some(&token), Some(json!({"credential_id": ID})))
            .0,
        200
    );
}

#[test]
fn who_may_ask() {
    let f = Fixture::new();
    let now = Signer::now();
    let participant = f.signer.sign(
        json!({"anonymous_participant":true,"conversation_id":"2fixture",
        "uid":OWNER,"pid":1,"iss":"issuer","aud":"audience","exp":now+300}),
    );
    let expired = f.signer.sign(
        json!({"sub":"fixture|owner","iss":"issuer","aud":"audience",
        "exp":now-600,"email":"fixture@example.invalid"}),
    );
    let unmapped = f.signer.bearer("fixture|nobody");
    for (method, body) in [
        ("GET", None),
        ("POST", Some(add_body(ID, SEALING))),
        ("DELETE", Some(json!({"credential_id": ID}))),
    ] {
        for auth in [
            None,
            Some("Bearer not-a-token"),
            Some(participant.as_str()),
            Some(expired.as_str()),
            Some(unmapped.as_str()),
        ] {
            refused(
                &f.call_raw(method, auth, body.clone()),
                401,
                code::AUTH_REQUIRED,
            );
        }
    }
    // Signed in without a permission: may not add, may list (nothing).
    refused(&f.add("fixture|plain", ID), 403, code::NOT_PERMITTED);
    assert!(f.rows().is_empty() && f.events().is_empty());
    assert_eq!(
        f.call("GET", Some("fixture|plain"), None),
        (200, json!({"keys": []}))
    );
    // A site administrator needs no permission row.
    assert_eq!(f.add("fixture|admin", ID).0, 201);
    assert_eq!(
        f.rows(),
        vec![(ID.into(), ADMIN, "active".into(), Some(512))]
    );
    // An account whose permission was removed still lists and revokes its own.
    assert_eq!(f.add("fixture|owner", &id(1)).0, 201);
    f.db.connect(&f.db.app)
        .execute("DELETE FROM delphi_entitlements WHERE uid=$1", &[&OWNER])
        .unwrap();
    refused(&f.add("fixture|owner", &id(2)), 403, code::NOT_PERMITTED);
    assert_eq!(f.revoke("fixture|owner", &id(1)).0, 200);

    // No database: 503 at once, with Retry-After, never a wait.
    let mut down = base_app();
    down.legacy_admin_uids = vec![ADMIN];
    down.read_oidc = f.app.read_oidc.clone();
    down.delphi_narrative_keys = Some(NarrativeKeys::new(
        super::tests::down(pool_limits(), true),
        super::tests::down(auth_pool_limits(), false),
        vec![SEALING.into()],
    ));
    let token = f.signer.bearer("fixture|owner");
    let started = std::time::Instant::now();
    let out = runtime().block_on(handle(
        &down,
        &request("GET", PATH, &[("authorization", token.as_str())], b""),
        route::res_for_tests(200),
    ));
    assert_eq!(out.status, 503, "{}", text(&out));
    assert!(started.elapsed() < DEADLINE + Duration::from_millis(500));
}
