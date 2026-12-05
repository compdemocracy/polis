//! The narrative key routes: an account's own model API keys, sealed on the
//! owner's machine by the CLI (`polis delphi key add|list|revoke`), kept here
//! only as ciphertext. One path, three methods, the contract's bodies
//! (polis-contracts `narrative_keys`):
//!
//! - `POST /api/v3/delphi/narrative/keys` adds a sealed key
//!   ([`AddKeyRequest`] -> [`KeyRow`], 201).
//! - `GET` lists the caller's own keys, newest first ([`ListKeysResponse`]).
//! - `DELETE` revokes one of the caller's own keys ([`RevokeKeyRequest`] ->
//!   [`KeyRow`]): its status becomes `revoked` and its ciphertext NULL.
//!
//! Off unless `POLIS_API_DELPHI_NARRATIVE_KEY_WRITES=1`. Off, nothing is built
//! and every request on the path is handed back (502, as every switched-off
//! route), so nginx gives it to Node, which has no such route.
//!
//! Who may ask: a signed-in account, from a verified OIDC account token (a
//! participant token is not one; cookies are never read). Adding a key also
//! needs the account to be a site administrator (`ADMIN_UIDS`) or to hold a
//! Polis 2 permission row (`delphi_entitlements`); otherwise 403
//! `NOT_PERMITTED`. Listing and revoking need only the sign-in, and reach only
//! the caller's own rows: an account that has lost its permission can still
//! see and revoke the keys it stored. Another account's key is answered as no
//! key at all (`NO_SUCH_KEY`). A key belongs to an account; which
//! conversations it may serve is checked when a narrative runs, not here.
//! No refusal is ever 404 (the CLI reads a plain 404 as a site that does not
//! serve the path).
//!
//! What is checked before anything is read: the method, no query, the body
//! bounded at the contract's `MAX_BODY_BYTES` (declared or sent; 413) before it
//! is parsed, JSON, the typed decode and the contract's `check()`. Then the
//! envelope's `sealing_key_ref` must be one of the sealing keys this site
//! accepts (`POLIS_API_DELPHI_NARRATIVE_SEALING_KEYS`), else 422
//! `UNKNOWN_SEALING_KEY`. An account holds at most [`MAX_ACTIVE_KEYS`] keys
//! that are not revoked (409 `TOO_MANY_KEYS`).
//!
//! The sealed blob is written once and set to NULL on revoke; no statement
//! here reads it back. The role the routes run as (`polis_narrative_api`,
//! migrations 000052 and 000054) has no SELECT on it, and the startup check
//! ([`NarrativeKeys::check_login`]) refuses a login that is not that role.
//!
//! The participation path stays clear: the routes use a pool of their own on
//! their own login ([`pool_limits`], two connections, a writer session whose
//! lock waits are bounded at 100 ms) and an identity pool of their own
//! ([`auth_pool_limits`], one connection); never a participation pool. Each
//! request is one short transaction on `narrative_credentials` and
//! `narrative_credential_events` (with a read of `delphi_entitlements`), and
//! no lock on votes, comments, participants or conversations. At most
//! [`MAX_IN_FLIGHT`] requests are in the routes at once; another, a full pool,
//! a slow database or the [`DEADLINE`] is answered 503 at once, never queued.
//! A request's place is held by its database work until that work ends, even
//! when the request was already answered at the deadline.
//!
//! Nothing here logs a body, a ciphertext, a header or a database error: a
//! write leaves one line with the action, the account number and an outcome
//! code.
use crate::{
    config, db,
    http::{Outgoing, Request},
    route::{self, App, Res},
};
use anyhow::{Context, Result};
use base64::Engine;
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// The contracts crate belongs to the CLI workspace. Compile its shared module
// here too, so both workspaces use the same types.
// Formatted by its own workspace's settings, not this crate's.
#[allow(dead_code)]
#[rustfmt::skip]
#[path = "../../polis-contracts/src/narrative_keys.rs"]
pub(crate) mod contract;
pub(crate) use contract::PATH;
use contract::{AddKeyRequest, KeyRow, ListKeysResponse, RevokeKeyRequest, code};

/// `1` builds the routes; unset, empty or `0` builds nothing. Any other value
/// refuses to start.
pub(crate) const SWITCH: &str = "POLIS_API_DELPHI_NARRATIVE_KEY_WRITES";
/// The routes' own login, acting as [`ROLE`]. Required; never another login.
pub(crate) const DATABASE_URL: &str = "POLIS_API_NARRATIVE_DATABASE_URL";
/// The login the signed-in account is resolved with (Node's tables); Node's
/// read login, then its main login, when unset.
pub(crate) const AUTH_DATABASE_URL: &str = "POLIS_API_DELPHI_NARRATIVE_AUTH_DATABASE_URL";
/// The sealing keys this site accepts, as the envelope names them
/// (`sealing_key_ref`: a KMS key id or ARN, or a local key's name), separated
/// by commas. Required, at least one.
pub(crate) const SEALING_KEYS: &str = "POLIS_API_DELPHI_NARRATIVE_SEALING_KEYS";
/// The role the routes' login must act as (migration 000052).
pub(crate) const ROLE: &str = "polis_narrative_api";

/// Keys an account may hold that are not revoked.
pub(crate) const MAX_ACTIVE_KEYS: i64 = 5;
/// Requests in the routes at once in this process; another is answered 503.
pub(crate) const MAX_IN_FLIGHT: usize = 2;
/// The whole request, from its place to its answer.
pub(crate) const DEADLINE: Duration = Duration::from_millis(2000);
/// What a 503 tells the client to wait, in seconds.
const RETRY_AFTER: &str = "5";
/// A credential id that is already stored. The contract has no code for it.
pub(crate) const EXISTS: &str = "polis_err_narrative_keys_exists";

/// The routes' pool on their own login: two connections, 50 ms to get one,
/// 500 ms a statement. A writer session: lock waits are bounded at 100 ms and
/// an idle transaction at one second (`db::Pool::writer`).
pub(crate) fn pool_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(500),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The signed-in account: indexed single-row reads.
pub(crate) fn auth_pool_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The routes, when switched on.
pub(crate) struct NarrativeKeys {
    pub(crate) pool: Arc<db::Pool>,
    pub(crate) auth: Arc<db::Pool>,
    sealing_keys: Vec<String>,
    places: Arc<Semaphore>,
}

impl NarrativeKeys {
    pub(crate) fn new(pool: Arc<db::Pool>, auth: Arc<db::Pool>, sealing_keys: Vec<String>) -> Self {
        Self {
            pool,
            auth,
            sealing_keys,
            places: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        }
    }

    /// Built at startup when the switch is `1`; `None` when it is off. Once
    /// it is on, every setting the routes need must be present.
    pub(crate) fn from_env() -> Result<Option<Self>> {
        // The literal name, as the startup route inventory reads switches.
        match std::env::var("POLIS_API_DELPHI_NARRATIVE_KEY_WRITES")
            .ok()
            .filter(|s| !s.is_empty())
            .as_deref()
        {
            None | Some("0") => return Ok(None),
            Some("1") => {}
            Some(_) => anyhow::bail!("{SWITCH} must be unset, 0 or 1"),
        }
        let var = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        let dsn = var(DATABASE_URL).with_context(|| {
            format!("{SWITCH}=1 requires {DATABASE_URL}, the narrative routes' own login")
        })?;
        let auth_dsn = [AUTH_DATABASE_URL, "READ_ONLY_DATABASE_URL", "DATABASE_URL"]
            .iter()
            .find_map(|k| var(k))
            .context("a database for the narrative key routes' identity reads is required")?;
        let sealing_keys = sealing_keys(&var(SEALING_KEYS).unwrap_or_default())?;
        Ok(Some(Self::new(
            db::Pool::writer(
                config::connector_for_dsn(&dsn, "polis-api-delphi-narrative-keys/1")?,
                pool_limits(),
            ),
            db::Pool::new(
                config::connector_for_dsn(&auth_dsn, "polis-api-delphi-narrative-keys-auth/1")?,
                auth_pool_limits(),
            ),
            sealing_keys,
        )))
    }

    /// The two pools, for the startup inventory.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 2] {
        [&self.pool, &self.auth]
    }

    /// Startup, only with the switch on: the routes' login must act as
    /// [`ROLE`] (its `current_user`; a login granted the role gets it as its
    /// session role with `ALTER ROLE <login> SET role = 'polis_narrative_api'`),
    /// so every statement the routes run has that role's grants and none
    /// wider. Another role, or no answer, disables only these routes until
    /// restart. The error names the setting, never the login or its connection
    /// string; malformed settings still refuse process startup.
    pub(crate) async fn check_login(&self) -> Result<()> {
        let current = self
            .pool
            .with(|c| {
                Ok(c.query_one("SELECT current_user::text", &[])?
                    .try_get::<_, String>(0)?)
            })
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "{SWITCH}=1: the login in {DATABASE_URL} could not be checked at startup"
                )
            })?;
        login_acts_as_role(&current)
    }
}

/// Whether the login's `current_user` is [`ROLE`].
pub(crate) fn login_acts_as_role(current_user: &str) -> Result<()> {
    anyhow::ensure!(
        current_user == ROLE,
        "{SWITCH}=1 requires the login in {DATABASE_URL} to act as the role {ROLE} (its current_user); it acts as another role"
    );
    Ok(())
}

/// The accepted sealing keys: comma-separated, each 1 to 2048 printable
/// characters with no space (the contract's bound on `sealing_key_ref`). At
/// least one. The error never repeats a value.
pub(crate) fn sealing_keys(raw: &str) -> Result<Vec<String>> {
    let mut keys = Vec::new();
    for key in raw.split(',').map(str::trim).filter(|k| !k.is_empty()) {
        anyhow::ensure!(
            key.len() <= contract::MAX_SEALING_KEY_REF
                && key.bytes().all(|b| (0x21..=0x7e).contains(&b)),
            "{SEALING_KEYS}: each sealing key must be 1 to 2048 printable characters"
        );
        if !keys.iter().any(|k| k == key) {
            keys.push(key.to_owned());
        }
    }
    anyhow::ensure!(
        !keys.is_empty(),
        "{SWITCH}=1 requires {SEALING_KEYS}, at least one accepted sealing key"
    );
    Ok(keys)
}

// --- the request -----------------------------------------------------------

/// What a well-formed request asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Input {
    List,
    Add(AddKeyRequest),
    Revoke(RevokeKeyRequest),
}

/// A refusal: its status, the contract's code and a fixed sentence. Nothing
/// a client sent is ever repeated in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fail {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
}

const fn fail(status: u16, code: &'static str, message: &'static str) -> Fail {
    Fail {
        status,
        code,
        message,
    }
}

pub(crate) const BAD_METHOD: Fail = fail(
    405,
    code::BAD_REQUEST,
    "Use GET to list keys, POST to add one or DELETE to revoke one.",
);
pub(crate) const BAD_REQUEST: Fail = fail(
    400,
    code::BAD_REQUEST,
    "The request is not one this route reads.",
);
pub(crate) const TOO_LARGE: Fail = fail(
    413,
    code::BAD_REQUEST,
    "The request body is over 4096 bytes.",
);
pub(crate) const AUTH_REQUIRED: Fail =
    fail(401, code::AUTH_REQUIRED, "Sign in to manage model keys.");
pub(crate) const NOT_PERMITTED: Fail = fail(
    403,
    code::NOT_PERMITTED,
    "This account may not add model keys: it needs a Polis 2 permission. Nothing was stored.",
);
pub(crate) const UNKNOWN_SEALING_KEY: Fail = fail(
    422,
    code::UNKNOWN_SEALING_KEY,
    "The key was sealed to a sealing key this site does not accept. Nothing was stored.",
);
pub(crate) const TOO_MANY_KEYS: Fail = fail(
    409,
    code::TOO_MANY_KEYS,
    "This account already holds five keys that are not revoked. Revoke one first. Nothing was stored.",
);
pub(crate) const NO_SUCH_KEY: Fail = fail(
    422,
    code::NO_SUCH_KEY,
    "This account has no key with that credential id.",
);
pub(crate) const ALREADY_STORED: Fail = fail(
    409,
    EXISTS,
    "A key with this credential id is already stored. Run the list before adding again.",
);
pub(crate) const READ_UNAVAILABLE: Fail = fail(
    503,
    code::READ,
    "Model keys cannot be read right now; try again shortly.",
);
pub(crate) const WRITE_UNAVAILABLE: Fail = fail(
    503,
    code::WRITE,
    "The change could not be confirmed right now. List the keys before trying again.",
);

fn is_json(req: &Request) -> bool {
    req.headers.get("content-type").is_some_and(|t| {
        let t = t.trim().to_ascii_lowercase();
        t == "application/json" || t.starts_with("application/json;")
    })
}

/// The request's shape, checked before identity or the database: the method
/// (405), then no query and no encoded body (400), then the body's bound
/// (413) before a byte of it is parsed, then JSON and the contract's types and
/// checks (400, with the contract's own sentence, which never quotes a key).
pub(crate) fn parse(req: &Request) -> Result<Input, Fail> {
    let method = req.method.as_str();
    if !matches!(method, "GET" | "POST" | "DELETE") {
        return Err(BAD_METHOD);
    }
    if req.path() != PATH
        || req.target.contains('?')
        || req.headers.get("content-encoding").is_some()
        || req.headers.get("transfer-encoding").is_some()
    {
        return Err(BAD_REQUEST);
    }
    let declared = match req.headers.get("content-length") {
        None => None,
        Some(v) => Some(v.trim().parse::<u64>().map_err(|_| BAD_REQUEST)?),
    };
    if method == "GET" {
        if !req.body.is_empty() || declared.is_some_and(|n| n != 0) {
            return Err(BAD_REQUEST);
        }
        return Ok(Input::List);
    }
    // Bounded before anything is parsed.
    if declared.is_some_and(|n| n > contract::MAX_BODY_BYTES as u64)
        || req.body.len() > contract::MAX_BODY_BYTES
    {
        return Err(TOO_LARGE);
    }
    if !is_json(req) || req.body.is_empty() {
        return Err(BAD_REQUEST);
    }
    let refused = |message| fail(400, code::BAD_REQUEST, message);
    if method == "POST" {
        let body: AddKeyRequest = serde_json::from_slice(&req.body)
            .map_err(|_| refused("The body is not a sealed key to add."))?;
        body.check().map_err(refused)?;
        return Ok(Input::Add(body));
    }
    let body: RevokeKeyRequest = serde_json::from_slice(&req.body)
        .map_err(|_| refused("The body is not a credential id to revoke."))?;
    body.check().map_err(refused)?;
    Ok(Input::Revoke(body))
}

// --- the statements ----------------------------------------------------------

/// The columns a key row is answered with. Never `sealed`.
pub(crate) const COLUMNS: &str = "credential_id::text, provider, hint, status, monthly_ceiling_cents, \
     floor(extract(epoch FROM created_at)*1000)::bigint, floor(extract(epoch FROM status_at)*1000)::bigint";
/// `delphi_entitlements` (uid) only (000052).
pub(crate) const PERMITTED_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM public.delphi_entitlements WHERE uid=$1)";
/// One add per account at a time, so two adds cannot both pass the cap. A
/// try: never a wait (a held lock is 503).
pub(crate) const LOCK_SQL: &str = "SELECT pg_try_advisory_xact_lock(hashtextextended(jsonb_build_array('narrative:keys', $1::int)::text, 0))";
/// The account's keys that are not revoked.
pub(crate) const HELD_SQL: &str = "SELECT count(credential_id) FROM public.narrative_credentials WHERE owner_uid=$1 AND status<>'revoked'";
/// The add: the blob goes in, the row comes back without it.
pub(crate) fn add_sql() -> String {
    format!(
        "INSERT INTO public.narrative_credentials \
         (credential_id, owner_uid, provider, sealed, sealing_key_ref, hint, status, monthly_ceiling_cents) \
         VALUES ($1::text::uuid, $2, $3, $4, $5, $6, 'active', $7) \
         ON CONFLICT (credential_id) DO NOTHING RETURNING {COLUMNS}"
    )
}
/// The history line, with no secret in it.
pub(crate) const EVENT_SQL: &str = "INSERT INTO public.narrative_credential_events (credential_id, uid, event, actor) VALUES ($1::text::uuid, $2, $3, 'owner')";
/// The revoke: status, its time and the blob set to NULL in one statement,
/// only on the caller's own row that is not already revoked.
pub(crate) fn revoke_sql() -> String {
    format!(
        "UPDATE public.narrative_credentials SET status='revoked', status_at=clock_timestamp(), sealed=NULL \
         WHERE credential_id=$1::text::uuid AND owner_uid=$2 AND status<>'revoked' RETURNING {COLUMNS}"
    )
}
/// The caller's own row, when a revoke changed nothing.
pub(crate) fn one_sql() -> String {
    format!(
        "SELECT {COLUMNS} FROM public.narrative_credentials WHERE credential_id=$1::text::uuid AND owner_uid=$2"
    )
}
/// The caller's keys, newest first: every key that is not revoked (at most
/// [`MAX_ACTIVE_KEYS`]) and then the newest revoked ones, up to the
/// contract's `MAX_ROWS` in all.
pub(crate) fn list_sql() -> String {
    format!(
        "WITH kept AS (SELECT credential_id, provider, hint, status, monthly_ceiling_cents, created_at, status_at \
           FROM public.narrative_credentials WHERE owner_uid=$1 \
           ORDER BY status='revoked', created_at DESC, credential_id DESC LIMIT $2) \
         SELECT {COLUMNS} FROM kept ORDER BY created_at DESC, credential_id DESC"
    )
}

fn key_row(r: &postgres::Row) -> Result<KeyRow> {
    let ceiling: i32 = r.try_get(4)?;
    Ok(KeyRow {
        credential_id: r.try_get(0)?,
        provider: r.try_get(1)?,
        hint: r.try_get(2)?,
        status: r.try_get(3)?,
        monthly_ceiling_cents: u32::try_from(ceiling)?,
        created_at: r.try_get(5)?,
        status_at: r.try_get(6)?,
    })
}

/// The account's keys.
pub(crate) fn list(c: &mut postgres::Client, uid: i32) -> Result<ListKeysResponse> {
    let max = i64::try_from(contract::MAX_ROWS)?;
    let keys = c
        .query(&list_sql(), &[&uid, &max])?
        .iter()
        .map(key_row)
        .collect::<Result<Vec<_>>>()?;
    Ok(ListKeysResponse { keys })
}

/// One transaction: who may add, the sealing key, the account's place, the
/// cap, the row, its `added` event.
pub(crate) fn add(
    c: &mut postgres::Client,
    uid: i32,
    admin: bool,
    known_sealing_key: bool,
    req: &AddKeyRequest,
    sealed: &[u8],
) -> Result<Result<KeyRow, Fail>> {
    let mut tx = c.transaction()?;
    if !admin {
        let permitted: bool = tx.query_one(PERMITTED_SQL, &[&uid])?.try_get(0)?;
        if !permitted {
            return Ok(Err(NOT_PERMITTED));
        }
    }
    if !known_sealing_key {
        return Ok(Err(UNKNOWN_SEALING_KEY));
    }
    let placed: bool = tx.query_one(LOCK_SQL, &[&uid])?.try_get(0)?;
    if !placed {
        return Ok(Err(WRITE_UNAVAILABLE));
    }
    let held: i64 = tx.query_one(HELD_SQL, &[&uid])?.try_get(0)?;
    if held >= MAX_ACTIVE_KEYS {
        return Ok(Err(TOO_MANY_KEYS));
    }
    let ceiling = i32::try_from(req.monthly_ceiling_cents)?;
    let rows = tx.query(
        &add_sql(),
        &[
            &req.credential_id,
            &uid,
            &req.envelope.provider.as_str(),
            &sealed,
            &req.envelope.sealing_key_ref,
            &req.envelope.hint,
            &ceiling,
        ],
    )?;
    let Some(row) = rows.first() else {
        return Ok(Err(ALREADY_STORED));
    };
    let row = key_row(row)?;
    tx.execute(EVENT_SQL, &[&req.credential_id, &uid, &"added"])?;
    tx.commit()?;
    Ok(Ok(row))
}

/// One transaction: the caller's own key revoked and its `revoked` event; a
/// key already revoked is answered as it is, with no second event.
pub(crate) fn revoke(
    c: &mut postgres::Client,
    uid: i32,
    credential_id: &str,
) -> Result<Result<KeyRow, Fail>> {
    let mut tx = c.transaction()?;
    let rows = tx.query(&revoke_sql(), &[&credential_id, &uid])?;
    if let Some(row) = rows.first() {
        let row = key_row(row)?;
        tx.execute(EVENT_SQL, &[&credential_id, &uid, &"revoked"])?;
        tx.commit()?;
        return Ok(Ok(row));
    }
    let row = tx.query_opt(&one_sql(), &[&credential_id, &uid])?;
    tx.commit()?;
    match row {
        Some(row) => Ok(Ok(key_row(&row)?)),
        None => Ok(Err(NO_SUCH_KEY)),
    }
}

// --- serving -----------------------------------------------------------------

/// How a request ended, before it is written.
#[derive(Debug)]
pub(crate) enum Answer {
    Row(u16, KeyRow),
    List(ListKeysResponse),
    Fail(Fail),
}

/// The routes' entry from the dispatcher. Unbuilt (switch off), every request
/// is handed back, so nginx gives it to Node.
pub(crate) async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    let Some(keys) = app.delphi_narrative_keys.as_ref() else {
        return route::bad_gateway();
    };
    let answer = serve(keys, app, req).await;
    respond(req, res, answer)
}

pub(crate) fn refusal_body(f: &Fail) -> String {
    serde_json::json!({"code": f.code, "message": f.message}).to_string()
}

pub(crate) fn respond(req: &Request, mut res: Res, answer: Answer) -> Outgoing {
    res.set("Cache-Control", "no-store");
    let (status, body) = match answer {
        Answer::Row(status, row) => (status, serde_json::to_string(&row)),
        Answer::List(list) => (200, serde_json::to_string(&list)),
        Answer::Fail(f) => {
            if f.status == 503 {
                res.set("Retry-After", RETRY_AFTER);
            }
            (f.status, Ok(refusal_body(&f)))
        }
    };
    match body {
        Ok(body) => route::json_text(req, res, status, body),
        Err(_) => {
            res.set("Retry-After", RETRY_AFTER);
            route::json_text(req, res, 503, refusal_body(&READ_UNAVAILABLE))
        }
    }
}

/// The write's one log line: the action, the account and an outcome code.
fn record(action: &str, uid: i32, outcome: &str) {
    eprintln!("{}", record_line(action, uid, outcome));
}

pub(crate) fn record_line(action: &str, uid: i32, outcome: &str) -> String {
    // Every value is a number or a word of a closed set: nothing to escape.
    format!(
        "{{\"event\":\"narrative_key\",\"action\":\"{action}\",\"uid\":{uid},\"outcome\":\"{outcome}\"}}"
    )
}

pub(crate) async fn serve(k: &NarrativeKeys, app: &App, req: &Request) -> Answer {
    let input = match parse(req) {
        Ok(input) => input,
        Err(f) => return Answer::Fail(f),
    };
    let unavailable = if matches!(input, Input::List) {
        READ_UNAVAILABLE
    } else {
        WRITE_UNAVAILABLE
    };
    // The routes shed themselves before they read anything.
    let Ok(place) = k.places.clone().try_acquire_owned() else {
        return Answer::Fail(unavailable);
    };
    let place: Arc<OwnedSemaphorePermit> = Arc::new(place);
    // Only a Bearer credential is considered; cookies are never read.
    let Some(raw) = req.headers.get("authorization").filter(|v| {
        v.len() > 7
            && v.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("bearer "))
    }) else {
        return Answer::Fail(AUTH_REQUIRED);
    };
    let work = async {
        // No participant verifier: a participant token is never an account's.
        let identity = crate::hybrid_read::resolve_or_unavailable(
            Some(raw),
            None,
            app.read_oidc.as_deref(),
            &k.auth,
        )
        .await;
        let uid = match identity {
            Err(()) => return Answer::Fail(unavailable),
            Ok(Some(crate::hybrid_read::Identity::User(uid))) => uid.0,
            Ok(_) => return Answer::Fail(AUTH_REQUIRED),
        };
        let held = place.clone();
        match input {
            Input::List => match k
                .pool
                .with(move |c| {
                    let _place = held;
                    list(c, uid)
                })
                .await
            {
                Ok(list) => Answer::List(list),
                Err(_) => Answer::Fail(READ_UNAVAILABLE),
            },
            Input::Add(body) => {
                let admin = app.legacy_admin_uids.contains(&uid);
                let known = k.sealing_keys.contains(&body.envelope.sealing_key_ref);
                // check() proved it is standard base64 of exactly 512 bytes.
                let Ok(sealed) =
                    base64::engine::general_purpose::STANDARD.decode(&body.envelope.ciphertext)
                else {
                    return Answer::Fail(BAD_REQUEST);
                };
                let outcome = k
                    .pool
                    .with(move |c| {
                        let _place = held;
                        add(c, uid, admin, known, &body, &sealed)
                    })
                    .await;
                written("add", uid, 201, outcome)
            }
            Input::Revoke(body) => {
                let outcome = k
                    .pool
                    .with(move |c| {
                        let _place = held;
                        revoke(c, uid, &body.credential_id)
                    })
                    .await;
                written("revoke", uid, 200, outcome)
            }
        }
    };
    match tokio::time::timeout(DEADLINE, work).await {
        Ok(answer) => answer,
        // The write may still land; the client is told to read back first.
        Err(_) => Answer::Fail(unavailable),
    }
}

fn written(action: &str, uid: i32, status: u16, outcome: Result<Result<KeyRow, Fail>>) -> Answer {
    match outcome {
        Ok(Ok(row)) => {
            record(action, uid, "ok");
            Answer::Row(status, row)
        }
        Ok(Err(f)) => {
            record(action, uid, f.code);
            Answer::Fail(f)
        }
        Err(_) => {
            record(action, uid, code::WRITE);
            Answer::Fail(WRITE_UNAVAILABLE)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::http::Headers;
    use serde_json::{Value, json};

    pub(crate) const ID: &str = "0b6c5c8e-2f43-4c1d-9a51-3e7f2d9c1a04";
    pub(crate) const SEALING: &str = "arn:aws:kms:us-east-1:000000000000:key/fixture";

    /// 512 bytes of standard base64 (made up; not a seal of anything).
    pub(crate) fn ciphertext() -> String {
        format!("{}AAA=", "AAAA".repeat(170))
    }

    pub(crate) fn add_body(id: &str, sealing: &str) -> Value {
        json!({
            "credential_id": id,
            "envelope": {"v": 1, "provider": "anthropic", "hint": "wxyz",
                "sealing_key_ref": sealing, "scheme": "RSAES_OAEP_SHA_256",
                "ciphertext": ciphertext()},
            "monthly_ceiling_cents": 2000,
            "provider_limit": {"kind": "owner_confirmed_workspace_limit"}
        })
    }

    pub(crate) fn request(
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Request {
        let mut all = vec![("host", "localhost")];
        all.extend_from_slice(headers);
        Request {
            method: method.into(),
            target: target.into(),
            headers: Headers::from_raw(all),
            body: body.to_vec(),
        }
    }
    const JSON: (&str, &str) = ("content-type", "application/json");

    fn add(body: &Value) -> Request {
        request("POST", PATH, &[JSON], body.to_string().as_bytes())
    }

    #[test]
    fn the_method_table() {
        assert_eq!(parse(&request("GET", PATH, &[], b"")), Ok(Input::List));
        assert!(matches!(
            parse(&add(&add_body(ID, SEALING))),
            Ok(Input::Add(_))
        ));
        let revoke = json!({"credential_id": ID}).to_string();
        assert_eq!(
            parse(&request("DELETE", PATH, &[JSON], revoke.as_bytes())),
            Ok(Input::Revoke(RevokeKeyRequest {
                credential_id: ID.into()
            }))
        );
        for method in ["PUT", "PATCH", "HEAD", "OPTIONS", "get", "post"] {
            assert_eq!(
                parse(&request(method, PATH, &[JSON], revoke.as_bytes())),
                Err(BAD_METHOD),
                "{method}"
            );
        }
    }

    #[test]
    fn every_bad_request_is_refused_before_identity() {
        let bad = |req: Request| {
            let refused = parse(&req).unwrap_err();
            assert_eq!(refused.status, 400, "{} {}", req.method, req.target);
            assert_eq!(refused.code, code::BAD_REQUEST);
        };
        let body = add_body(ID, SEALING).to_string();
        for method in ["GET", "POST", "DELETE"] {
            bad(request(
                method,
                &format!("{PATH}?"),
                &[JSON],
                body.as_bytes(),
            ));
            bad(request(
                method,
                &format!("{PATH}?x=1"),
                &[JSON],
                body.as_bytes(),
            ));
        }
        bad(request("GET", "/api/v3/delphi/narrative/keys/", &[], b""));
        bad(request("GET", PATH, &[], b"{}"));
        bad(request("GET", PATH, &[("content-length", "2")], b""));
        bad(request(
            "GET",
            PATH,
            &[("transfer-encoding", "chunked")],
            b"",
        ));
        bad(request(
            "POST",
            PATH,
            &[JSON, ("content-length", "x")],
            body.as_bytes(),
        ));
        for method in ["POST", "DELETE"] {
            bad(request(method, PATH, &[], body.as_bytes()));
            bad(request(
                method,
                PATH,
                &[("content-type", "text/plain")],
                body.as_bytes(),
            ));
            bad(request(
                method,
                PATH,
                &[JSON, ("content-encoding", "gzip")],
                body.as_bytes(),
            ));
            for junk in ["", "null", "[]", "1", "{}", "{", r#"{"credential_id":1}"#] {
                bad(request(method, PATH, &[JSON], junk.as_bytes()));
            }
        }
        // The contract's own checks, each with its own sentence.
        let mut v = add_body(ID, SEALING);
        v["envelope"]["hint"] = json!("vwxyz");
        let refused = parse(&add(&v)).unwrap_err();
        assert_eq!((refused.status, refused.code), (400, code::BAD_REQUEST));
        assert!(refused.message.contains("hint"), "{refused:?}");
        for (path, value) in [
            ("credential_id", json!(ID.to_uppercase())),
            ("monthly_ceiling_cents", json!(0)),
            (
                "provider_limit",
                json!({"kind": "key_credit_limit", "limit_cents": 100, "reset": null}),
            ),
            ("extra", json!(1)),
        ] {
            let mut v = add_body(ID, SEALING);
            v[path] = value;
            assert_eq!(parse(&add(&v)).unwrap_err().status, 400, "{path}");
        }
        let mut v = add_body(ID, SEALING);
        v["envelope"]["ciphertext"] = json!("AAAA".repeat(64));
        assert_eq!(parse(&add(&v)).unwrap_err().status, 400, "a 2048-bit seal");
        let mut v = add_body(ID, SEALING);
        v["envelope"]["secret"] = json!("sk-fixture-not-a-key-0000000000000000wxyz");
        assert_eq!(
            parse(&add(&v)).unwrap_err().status,
            400,
            "a key beside the envelope"
        );
        bad(request(
            "DELETE",
            PATH,
            &[JSON],
            br#"{"credential_id":"not-a-uuid"}"#,
        ));
    }

    #[test]
    fn the_body_is_bounded_before_it_is_parsed() {
        let max = contract::MAX_BODY_BYTES;
        // Not JSON at all: refused for its size, so it was never parsed.
        for method in ["POST", "DELETE"] {
            let junk = vec![b'{'; max + 1];
            assert_eq!(
                parse(&request(method, PATH, &[JSON], &junk)),
                Err(TOO_LARGE)
            );
            // A declared length over the bound, whatever arrived.
            assert_eq!(
                parse(&request(
                    method,
                    PATH,
                    &[JSON, ("content-length", "4097")],
                    b"{}"
                )),
                Err(TOO_LARGE)
            );
        }
        let at = |len: usize| {
            let body = add_body(ID, SEALING).to_string();
            let padded = format!("{body}{}", " ".repeat(len - body.len()));
            parse(&request("POST", PATH, &[JSON], padded.as_bytes()))
        };
        assert!(matches!(at(max), Ok(Input::Add(_))));
        assert_eq!(at(max + 1), Err(TOO_LARGE));
    }

    #[test]
    fn sealing_keys_are_a_list_of_names() {
        assert_eq!(
            sealing_keys(" a , b,a,, ").unwrap(),
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert!(sealing_keys("").is_err());
        assert!(sealing_keys(" , ").is_err());
        let error = sealing_keys("ok,has space").unwrap_err().to_string();
        assert!(!error.contains("space"), "{error}");
        assert!(sealing_keys(&"k".repeat(2049)).is_err());
        assert!(sealing_keys(&"k".repeat(2048)).is_ok());
    }

    #[test]
    fn only_the_role_passes_the_login_check() {
        assert!(login_acts_as_role(ROLE).is_ok());
        let error = login_acts_as_role("polis_app").unwrap_err().to_string();
        assert!(!error.contains("polis_app"), "{error}");
    }

    #[test]
    fn no_statement_reads_the_sealed_blob() {
        for sql in [
            COLUMNS.to_owned(),
            PERMITTED_SQL.to_owned(),
            LOCK_SQL.to_owned(),
            HELD_SQL.to_owned(),
            EVENT_SQL.to_owned(),
            one_sql(),
            list_sql(),
        ] {
            assert!(!sql.contains("sealed"), "{sql}");
        }
        // The add names it only as a column it writes; the revoke only as one
        // it sets to NULL. Neither returns or filters on it.
        let add = add_sql();
        let (insert, returning) = add.split_once("RETURNING").unwrap();
        assert!(insert.contains("sealed") && !returning.contains("sealed"));
        let revoke = revoke_sql();
        let (set, rest) = revoke.split_once("WHERE").unwrap();
        assert!(set.contains("sealed=NULL") && !rest.contains("sealed"));
    }

    #[test]
    fn refusals_carry_the_contract_codes_and_are_never_404() {
        for f in [
            BAD_METHOD,
            BAD_REQUEST,
            TOO_LARGE,
            AUTH_REQUIRED,
            NOT_PERMITTED,
            UNKNOWN_SEALING_KEY,
            TOO_MANY_KEYS,
            NO_SUCH_KEY,
            ALREADY_STORED,
            READ_UNAVAILABLE,
            WRITE_UNAVAILABLE,
        ] {
            assert_ne!(f.status, 404, "{f:?}");
            assert!(f.code.starts_with("polis_err_narrative_keys_"), "{f:?}");
            let body: Value = serde_json::from_str(&refusal_body(&f)).unwrap();
            assert_eq!(body, json!({"code": f.code, "message": f.message}));
        }
        let out = respond(
            &request("GET", PATH, &[], b""),
            route::res_for_tests(200),
            Answer::Fail(WRITE_UNAVAILABLE),
        );
        assert_eq!(out.status, 503);
        let header = |name: &str| {
            out.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone())
        };
        assert_eq!(header("retry-after").as_deref(), Some(RETRY_AFTER));
        assert_eq!(header("cache-control").as_deref(), Some("no-store"));
    }

    #[test]
    fn a_key_row_answer_is_what_the_cli_reads() {
        let row = KeyRow {
            credential_id: ID.into(),
            provider: "anthropic".into(),
            hint: "wxyz".into(),
            status: "active".into(),
            monthly_ceiling_cents: 2000,
            created_at: 1_764_000_000_000,
            status_at: 1_764_000_000_000,
        };
        let out = respond(
            &request("GET", PATH, &[], b""),
            route::res_for_tests(200),
            Answer::List(ListKeysResponse {
                keys: vec![row.clone()],
            }),
        );
        assert_eq!(out.status, 200);
        let body: Value =
            serde_json::from_str(&crate::delphi_topic_map::tests::text(&out)).unwrap();
        assert_eq!(
            ListKeysResponse::read(&body).unwrap().keys,
            vec![row.clone()]
        );
        let out = respond(
            &request("POST", PATH, &[], b""),
            route::res_for_tests(200),
            Answer::Row(201, row.clone()),
        );
        assert_eq!(out.status, 201);
        let body: Value =
            serde_json::from_str(&crate::delphi_topic_map::tests::text(&out)).unwrap();
        assert_eq!(KeyRow::read(&body).unwrap(), row);
    }

    #[test]
    fn the_record_line_names_nothing_private() {
        assert_eq!(
            record_line("add", 900001, "ok"),
            r#"{"event":"narrative_key","action":"add","uid":900001,"outcome":"ok"}"#
        );
        let line = record_line("revoke", 900001, code::NO_SUCH_KEY);
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["outcome"], code::NO_SUCH_KEY);
    }

    /// A pool on a closed loopback port: every use fails at once.
    pub(crate) fn down(limits: db::Limits, writer: bool) -> Arc<db::Pool> {
        let connector = polis_queue_adapter::jobs::transport::Connector::Plain(Box::new(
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

    #[test]
    fn switched_off_the_path_is_handed_back() {
        // Read without setting: no test writes the process environment.
        if std::env::var(SWITCH)
            .ok()
            .filter(|s| !s.is_empty())
            .is_none()
        {
            assert!(NarrativeKeys::from_env().unwrap().is_none());
        }
        let app = crate::delphi_topic_map::tests::app();
        assert!(app.delphi_narrative_keys.is_none());
        for (method, body) in [
            ("GET", "".to_owned()),
            ("POST", add_body(ID, SEALING).to_string()),
            ("DELETE", json!({"credential_id": ID}).to_string()),
        ] {
            let out = runtime().block_on(handle(
                &app,
                &request(method, PATH, &[JSON], body.as_bytes()),
                route::res_for_tests(200),
            ));
            assert_eq!(out.status, 502, "{method}");
            assert_eq!(crate::delphi_topic_map::tests::text(&out), "Bad Gateway\n");
        }
    }

    #[test]
    fn shape_and_places_are_decided_before_any_database() {
        let keys = NarrativeKeys::new(
            down(pool_limits(), true),
            down(auth_pool_limits(), false),
            vec![SEALING.into()],
        );
        let app = crate::delphi_topic_map::tests::app();
        let serve = |req: Request| match runtime().block_on(serve(&keys, &app, &req)) {
            Answer::Fail(f) => f,
            other => panic!("{other:?}"),
        };
        // Too large: 413, though no database answers.
        let junk = vec![b'x'; contract::MAX_BODY_BYTES + 1];
        assert_eq!(serve(request("POST", PATH, &[JSON], &junk)), TOO_LARGE);
        // No credential, a cookie, another scheme: 401.
        assert_eq!(serve(request("GET", PATH, &[], b"")), AUTH_REQUIRED);
        assert_eq!(
            serve(request("GET", PATH, &[("cookie", "token2=fixture")], b"")),
            AUTH_REQUIRED
        );
        assert_eq!(
            serve(request(
                "GET",
                PATH,
                &[("authorization", "Basic Zml4dHVyZQ==")],
                b""
            )),
            AUTH_REQUIRED
        );
        // Every place taken: 503 at once, never a wait.
        let taken: Vec<_> = (0..MAX_IN_FLIGHT)
            .map(|_| keys.places.clone().try_acquire_owned().unwrap())
            .collect();
        let started = std::time::Instant::now();
        assert_eq!(
            serve(request("GET", PATH, &[("authorization", "Bearer x")], b"")),
            READ_UNAVAILABLE
        );
        let body = add_body(ID, SEALING).to_string();
        assert_eq!(
            serve(request(
                "POST",
                PATH,
                &[JSON, ("authorization", "Bearer x")],
                body.as_bytes()
            )),
            WRITE_UNAVAILABLE
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        drop(taken);
    }
}

#[cfg(all(test, feature = "db-tests"))]
#[path = "delphi_narrative_keys_tests.rs"]
mod database_tests;
