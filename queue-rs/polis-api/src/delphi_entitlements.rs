//! The Polis 2 permission rows (`delphi_entitlements`): list, give, remove; and
//! `GET ?caller=me`, whether the caller is a site administrator.
//!
//! Off by default: built only when `POLIS_API_DELPHI_ENTITLEMENT_WRITES=1`,
//! served only when nginx also selects the route `delphiEntitlements`. Site
//! administrators only (numeric `ADMIN_UIDS`, strict as Node's `indexOf`),
//! identified by a verified OIDC access token that maps to an existing
//! account. The one exception is `?caller=me`, which answers any such account
//! true or false about itself and reads nothing beyond the identity.
//! Participant tokens and cookies confer nothing. There is no Node
//! handler behind this path, so every request is answered here.
//!
//! The participation path is never touched: the route has three pools of its
//! own with one connection each (identity, list, write), shares none with
//! votes, comments or the next comment, and borrows each pool for exactly one
//! statement. A give or removal by email first reads the account's uid on the
//! read-only list pool, by the unique index on `users.email`. Every write is one autocommit statement; no transaction is held
//! across anything, and no lock is taken by hand. Nothing is read or written
//! outside `delphi_entitlements` and `users` (by primary key or email), apart
//! from the account lookup the shared identity resolver makes.
use crate::{
    config, db,
    http::{Outgoing, Request},
    js::Js,
    route::{self, App, Res},
};
use anyhow::{Context, Result};
use postgres::error::SqlState;
use std::{sync::Arc, time::Duration};
// The contracts crate belongs to the CLI workspace. Compile its shared module
// here too, so both workspaces use the same types.
#[allow(dead_code)]
#[path = "../../polis-contracts/src/delphi_entitlements.rs"]
mod contract;
pub(crate) use contract::PATH;
use contract::{
    Account, CallerResponse, ChangeResponse, GrantRequest, ListResponse, RevokeRequest, Row,
    Source, code,
};

/// The switch that builds the handler; anything but `1` builds nothing.
pub(crate) const SWITCH: &str = "POLIS_API_DELPHI_ENTITLEMENT_WRITES";
/// The route's own database login (Compose default: the primary's).
pub(crate) const DATABASE_URL: &str = "POLIS_API_DELPHI_ENTITLEMENT_DATABASE_URL";
/// The route's whole deadline: identity, then one statement.
const DEADLINE: Duration = Duration::from_millis(500);
/// Requests in flight at once; one more is answered 503 at once.
const IN_FLIGHT: usize = 4;

pub(crate) struct Entitlements {
    identity: Arc<db::Pool>,
    list: Arc<db::Pool>,
    write: Arc<db::Pool>,
    in_flight: Arc<tokio::sync::Semaphore>,
    max_rows: usize,
}

impl Entitlements {
    /// Built only when the switch is `1`. Once it is, every setting the route
    /// needs must be present, or the process refuses to start.
    pub(crate) fn from_env() -> Result<Option<Self>> {
        // Named literally (not through SWITCH) so the startup route tests see the read.
        if std::env::var("POLIS_API_DELPHI_ENTITLEMENT_WRITES")
            .ok()
            .as_deref()
            != Some("1")
        {
            return Ok(None);
        }
        let present = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
        for key in [
            DATABASE_URL,
            "POLIS_API_READ_JWKS_FILE",
            "AUTH_ISSUER",
            "AUTH_AUDIENCE",
        ] {
            anyhow::ensure!(present(key).is_some(), "{SWITCH}=1 requires {key}");
        }
        let dsn = present(DATABASE_URL).context("entitlement database url")?;
        Ok(Some(Self::with_pools(
            db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-delphi-entitlements-identity/1")?,
                read_limits(),
            ),
            db::Pool::new(
                config::connector_for_dsn(&dsn, "polis-api-delphi-entitlements-list/1")?,
                read_limits(),
            ),
            db::Pool::writer(
                config::connector_for_dsn(&dsn, "polis-api-delphi-entitlements-write/1")?,
                write_limits(),
            ),
        )))
    }

    pub(crate) fn with_pools(
        identity: Arc<db::Pool>,
        list: Arc<db::Pool>,
        write: Arc<db::Pool>,
    ) -> Self {
        Self {
            identity,
            list,
            write,
            in_flight: Arc::new(tokio::sync::Semaphore::new(IN_FLIGHT)),
            max_rows: contract::MAX_ROWS,
        }
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 3] {
        // No rest pattern: new fields must be classified for this inventory.
        let Self {
            identity,
            list,
            write,
            in_flight: _,
            max_rows: _,
        } = self;
        [identity, list, write]
    }

    /// A lowered list limit, so a test can reach truncation with few rows.
    /// Gated as its only users, the database tests, are.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn with_max_rows(mut self, max_rows: usize) -> Self {
        self.max_rows = max_rows;
        self
    }
}

/// The identity pool and the list pool: read-only sessions.
pub(crate) fn read_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(25),
        statement_timeout: Duration::from_millis(100),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The write pool (`db::Pool::writer`, which also sets `lock_timeout`).
pub(crate) fn write_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(200),
        max_lifetime: Duration::from_secs(300),
    }
}

/// What a well-formed request asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Input {
    /// Whether the caller is a site administrator.
    Caller,
    List,
    Grant {
        account: Account,
        source: Source,
    },
    Revoke {
        account: Account,
    },
}

/// Why a request was refused before identity or the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    Method,
    BadRequest,
}

/// The request's shape, checked before any identity or database work.
/// The method comes first (405), then everything else about the request (400).
pub(crate) fn parse(req: &Request) -> Result<Input, Refused> {
    let method = req.method.as_str();
    if !matches!(method, "GET" | "POST" | "DELETE") {
        return Err(Refused::Method);
    }
    let (key, value) = contract::CALLER_QUERY;
    let caller = method == "GET" && req.query() == Some(format!("{key}={value}").as_str());
    if req.path() != PATH
        || (req.target.contains('?') && !caller)
        || req.headers.get("content-encoding").is_some()
        || req.headers.get("transfer-encoding").is_some()
    {
        return Err(Refused::BadRequest);
    }
    if method == "GET" {
        let declared = req
            .headers
            .get("content-length")
            .is_some_and(|v| v.trim() != "0");
        if !req.body.is_empty() || declared {
            return Err(Refused::BadRequest);
        }
        return Ok(if caller { Input::Caller } else { Input::List });
    }
    let json = req
        .headers
        .get("content-type")
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| {
            matches!(
                v.as_str(),
                "application/json" | "application/json; charset=utf-8"
            )
        });
    if !json || req.body.is_empty() || req.body.len() > contract::MAX_BODY_BYTES {
        return Err(Refused::BadRequest);
    }
    if method == "POST" {
        let body: GrantRequest =
            serde_json::from_slice(&req.body).map_err(|_| Refused::BadRequest)?;
        return Ok(Input::Grant {
            account: Account::from_parts(body.uid, body.email).ok_or(Refused::BadRequest)?,
            source: body.source.unwrap_or(Source::SiteAdmin),
        });
    }
    let body: RevokeRequest = serde_json::from_slice(&req.body).map_err(|_| Refused::BadRequest)?;
    Ok(Input::Revoke {
        account: Account::from_parts(body.uid, body.email).ok_or(Refused::BadRequest)?,
    })
}

/// The route's entry from the dispatcher. Unbuilt (switch off), it answers
/// as an unserved path, so nginx gives the request to Node.
pub(crate) async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    let Some(entitlements) = app.delphi_entitlements.as_ref() else {
        return route::bad_gateway();
    };
    serve(entitlements, app, req, res).await
}

/// How a request ended, before it is written as a response.
enum Answer {
    Fail(u16, &'static str),
    Caller(CallerResponse),
    List(ListResponse),
    Change(ChangeResponse),
}

pub(crate) async fn serve(e: &Entitlements, app: &App, req: &Request, res: Res) -> Outgoing {
    let answer = decide(e, app, req).await;
    let body = match answer {
        Answer::Fail(status, code) => {
            return route::fail_json(req, res, status, Js::Str(code.into()));
        }
        Answer::Caller(caller) => serde_json::to_string(&caller),
        Answer::List(list) => serde_json::to_string(&list),
        Answer::Change(change) => serde_json::to_string(&change),
    };
    match body.ok().and_then(|text| crate::js::parse(&text).ok()) {
        Some(value) => route::json(req, res, &value),
        None => route::fail_json(req, res, 500, Js::Str(code::READ.into())),
    }
}

async fn decide(e: &Entitlements, app: &App, req: &Request) -> Answer {
    let input = match parse(req) {
        Ok(input) => input,
        Err(Refused::Method) => return Answer::Fail(405, code::METHOD),
        Err(Refused::BadRequest) => return Answer::Fail(400, code::BAD_REQUEST),
    };
    let Ok(_permit) = e.in_flight.clone().try_acquire_owned() else {
        return Answer::Fail(503, code::BUSY);
    };
    // Only a Bearer credential is considered; cookies are never read.
    let Some(raw) = req.headers.get("authorization").filter(|v| {
        v.len() > 7
            && v.get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("bearer "))
    }) else {
        return Answer::Fail(401, code::AUTH_REQUIRED);
    };
    let writing = std::sync::atomic::AtomicBool::new(false);
    let work = async {
        // No participant verifier: a participant token is never an
        // administrator's. A database failure is not a refusal.
        let identity = crate::hybrid_read::resolve_or_unavailable(
            Some(raw),
            None,
            app.read_oidc.as_deref(),
            &e.identity,
        )
        .await;
        let by = match identity {
            Err(()) => return Answer::Fail(500, code::READ),
            Ok(Some(crate::hybrid_read::Identity::User(uid))) => uid.0,
            Ok(_) => return Answer::Fail(401, code::AUTH_REQUIRED),
        };
        let site_admin = app.legacy_admin_uids.contains(&by);
        match input {
            // The one question any account may ask, and only about itself.
            Input::Caller => Answer::Caller(CallerResponse { site_admin }),
            _ if !site_admin => Answer::Fail(403, code::NOT_SITE_ADMIN),
            Input::List => {
                let max = e.max_rows;
                match e.list.with(move |c| list(c, max)).await {
                    Ok(list) => Answer::List(list),
                    Err(_) => Answer::Fail(500, code::READ),
                }
            }
            Input::Grant { account, source } => {
                let uid = match resolve(e, account).await {
                    Ok(uid) => uid,
                    Err(refused) => return refused,
                };
                writing.store(true, std::sync::atomic::Ordering::Relaxed);
                match e.write.with(move |c| grant(c, uid, by, source)).await {
                    Ok(Granted::Row(change)) => Answer::Change(change),
                    Ok(Granted::NoAccount) => Answer::Fail(404, code::NO_ACCOUNT),
                    Err(_) => Answer::Fail(500, code::WRITE),
                }
            }
            Input::Revoke { account } => {
                let uid = match resolve(e, account).await {
                    Ok(uid) => uid,
                    Err(refused) => return refused,
                };
                writing.store(true, std::sync::atomic::Ordering::Relaxed);
                match e.write.with(move |c| revoke(c, uid, by)).await {
                    Ok(change) => Answer::Change(change),
                    Err(_) => Answer::Fail(500, code::WRITE),
                }
            }
        }
    };
    match tokio::time::timeout(DEADLINE, work).await {
        Ok(answer) => answer,
        // A deadline during identity is a read failure; during the write, a
        // write failure whose outcome the log line records when it lands.
        Err(_) if writing.load(std::sync::atomic::Ordering::Relaxed) => {
            Answer::Fail(500, code::WRITE)
        }
        Err(_) => Answer::Fail(500, code::READ),
    }
}

/// The uid a give or removal is for. A uid is taken as it is; an email is read
/// on the list pool and must be exactly one account's. Called only after the
/// caller is known to be a site administrator.
async fn resolve(e: &Entitlements, account: Account) -> Result<i32, Answer> {
    let email = match account {
        Account::Uid(uid) => return Ok(uid),
        Account::Email(email) => email,
    };
    match e.list.with(move |c| accounts_with_email(c, &email)).await {
        Ok(uids) => match uids.as_slice() {
            [uid] => Ok(*uid),
            [] => Err(Answer::Fail(404, code::NO_ACCOUNT_EMAIL)),
            _ => Err(Answer::Fail(409, code::EMAIL_AMBIGUOUS)),
        },
        Err(_) => Err(Answer::Fail(500, code::READ)),
    }
}

/// The accounts with this email as written or in lower case, each by the
/// unique index on `users.email`: never a scan of the table. Two accounts can
/// match (one stored as written, one in lower case); the caller refuses that.
pub(crate) fn accounts_with_email(c: &mut postgres::Client, email: &str) -> Result<Vec<i32>> {
    let lower = email.to_lowercase();
    c.query(
        "SELECT uid FROM users WHERE email = $1 OR email = $2 ORDER BY uid",
        &[&email, &lower],
    )?
    .iter()
    .map(|r| Ok(r.try_get("uid")?))
    .collect()
}

const COLUMNS: &str = "uid, granted_at, granted_by, source";

fn row(r: &postgres::Row) -> Result<Row> {
    let source = match r.try_get::<_, String>("source")?.as_str() {
        "site_admin" => Source::SiteAdmin,
        "auth0_role" => Source::Auth0Role,
        other => anyhow::bail!("unknown entitlement source {other:?}"),
    };
    Ok(Row {
        uid: r.try_get("uid")?,
        granted_at: r.try_get("granted_at")?,
        granted_by: r.try_get("granted_by")?,
        source,
        email: r.try_get("email")?,
    })
}

/// Every row, by uid, with one more than the limit asked for so a full list
/// is told from a cut one.
pub(crate) fn list(c: &mut postgres::Client, max: usize) -> Result<ListResponse> {
    let limit = i64::try_from(max)?.saturating_add(1);
    let rows = c.query(
        "SELECT e.uid, e.granted_at, e.granted_by, e.source, u.email \
         FROM delphi_entitlements e LEFT JOIN users u ON u.uid = e.uid \
         ORDER BY e.uid LIMIT $1",
        &[&limit],
    )?;
    let truncated = rows.len() > max;
    let rows = rows.iter().take(max).map(row).collect::<Result<Vec<_>>>()?;
    Ok(ListResponse { rows, truncated })
}

pub(crate) enum Granted {
    Row(ChangeResponse),
    NoAccount,
}

/// One statement: insert unless a row exists, and return the row now held.
/// The outer read sees the statement's snapshot, so an existing row is
/// returned unchanged; a new one comes from the insert's RETURNING. A uid
/// with no account fails the foreign key and nothing is written.
pub(crate) fn grant(
    c: &mut postgres::Client,
    uid: i32,
    by: i32,
    source: Source,
) -> Result<Granted> {
    let sql = format!(
        "WITH ins AS ( \
           INSERT INTO delphi_entitlements (uid, granted_by, source) VALUES ($1, $2, $3) \
           ON CONFLICT (uid) DO NOTHING RETURNING {COLUMNS}) \
         SELECT ins.uid, ins.granted_at, ins.granted_by, ins.source, u.email, true AS changed \
           FROM ins LEFT JOIN users u ON u.uid = ins.uid \
         UNION ALL \
         SELECT e.uid, e.granted_at, e.granted_by, e.source, u.email, false AS changed \
           FROM delphi_entitlements e LEFT JOIN users u ON u.uid = e.uid \
           WHERE e.uid = $1 AND NOT EXISTS (SELECT 1 FROM ins)"
    );
    let result = c.query(&sql, &[&uid, &by, &source.as_str()]);
    let rows = match result {
        Err(error) if error.code() == Some(&SqlState::FOREIGN_KEY_VIOLATION) => {
            record("grant", uid, by, Some(source), None, "no_account");
            return Ok(Granted::NoAccount);
        }
        Err(error) => {
            record("grant", uid, by, Some(source), None, "error");
            return Err(error.into());
        }
        Ok(rows) => rows,
    };
    let [held] = rows.as_slice() else {
        record("grant", uid, by, Some(source), None, "error");
        anyhow::bail!("grant returned {} rows", rows.len());
    };
    let changed: bool = held.try_get("changed")?;
    let held = row(held)?;
    record("grant", uid, by, Some(held.source), Some(changed), "ok");
    Ok(Granted::Row(ChangeResponse {
        uid,
        changed,
        row: Some(held),
    }))
}

/// One statement: delete the row if there is one, and return what it held.
pub(crate) fn revoke(c: &mut postgres::Client, uid: i32, by: i32) -> Result<ChangeResponse> {
    let sql = format!(
        "WITH del AS (DELETE FROM delphi_entitlements WHERE uid = $1 RETURNING {COLUMNS}) \
         SELECT del.uid, del.granted_at, del.granted_by, del.source, u.email \
           FROM del LEFT JOIN users u ON u.uid = del.uid"
    );
    let rows = match c.query(&sql, &[&uid]) {
        Ok(rows) => rows,
        Err(error) => {
            record("revoke", uid, by, None, None, "error");
            return Err(error.into());
        }
    };
    let removed = match rows.as_slice() {
        [] => None,
        [one] => Some(row(one)?),
        more => {
            record("revoke", uid, by, None, None, "error");
            anyhow::bail!("revoke returned {} rows", more.len());
        }
    };
    let changed = removed.is_some();
    record(
        "revoke",
        uid,
        by,
        removed.as_ref().map(|r| r.source),
        Some(changed),
        "ok",
    );
    Ok(ChangeResponse {
        uid,
        changed,
        row: removed,
    })
}

/// The record of a change: one structured line per write that reached the
/// database. It never carries an email or a credential.
fn record(
    action: &str,
    uid: i32,
    by: i32,
    source: Option<Source>,
    changed: Option<bool>,
    outcome: &str,
) {
    eprintln!("{}", record_line(action, uid, by, source, changed, outcome));
}

pub(crate) fn record_line(
    action: &str,
    uid: i32,
    by: i32,
    source: Option<Source>,
    changed: Option<bool>,
    outcome: &str,
) -> String {
    // Every value is a number or a word of a closed set: nothing to escape,
    // and the fields keep the order the route's page documents.
    let source = source.map_or("null".to_owned(), |s| format!("\"{}\"", s.as_str()));
    let changed = changed.map_or("null", |c| if c { "true" } else { "false" });
    format!(
        "{{\"event\":\"delphi_entitlement\",\"action\":\"{action}\",\"uid\":{uid},\"by\":{by},\"source\":{source},\"changed\":{changed},\"outcome\":\"{outcome}\"}}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Headers;

    fn request(method: &str, target: &str, headers: &[(&str, &str)], body: &str) -> Request {
        let mut all = vec![("host", "localhost")];
        all.extend_from_slice(headers);
        Request {
            method: method.into(),
            target: target.into(),
            headers: Headers::from_raw(all),
            body: body.as_bytes().to_vec(),
        }
    }
    const JSON: (&str, &str) = ("content-type", "application/json");

    #[test]
    fn the_method_table() {
        assert_eq!(parse(&request("GET", PATH, &[], "")), Ok(Input::List));
        for method in ["PUT", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT", "get"] {
            assert_eq!(
                parse(&request(method, PATH, &[JSON], r#"{"uid":1}"#)),
                Err(Refused::Method),
                "{method}"
            );
        }
        assert_eq!(
            parse(&request("POST", PATH, &[JSON], r#"{"uid":900001}"#)),
            Ok(Input::Grant {
                account: Account::Uid(900001),
                source: Source::SiteAdmin
            })
        );
        assert_eq!(
            parse(&request("DELETE", PATH, &[JSON], r#"{"uid":900001}"#)),
            Ok(Input::Revoke {
                account: Account::Uid(900001)
            })
        );
    }

    #[test]
    fn an_email_names_an_account_instead_of_a_uid() {
        let email = || Account::Email("Fixture.One+x@example.invalid".into());
        let body = r#"{"email":"Fixture.One+x@example.invalid"}"#;
        assert_eq!(
            parse(&request("POST", PATH, &[JSON], body)),
            Ok(Input::Grant {
                account: email(),
                source: Source::SiteAdmin
            })
        );
        assert_eq!(
            parse(&request("DELETE", PATH, &[JSON], body)),
            Ok(Input::Revoke { account: email() })
        );
        let long = format!("{}@example.invalid", "x".repeat(contract::MAX_EMAIL_CHARS));
        for body in [
            r#"{"email":""}"#.to_owned(),
            r#"{"email":"fixture"}"#.to_owned(),
            r#"{"email":"@example.invalid"}"#.to_owned(),
            r#"{"email":"fixture@"}"#.to_owned(),
            r#"{"email":"a@b@example.invalid"}"#.to_owned(),
            r#"{"email":" fixture@example.invalid"}"#.to_owned(),
            r#"{"email":"fix\tture@example.invalid"}"#.to_owned(),
            r#"{"email":["fixture@example.invalid"]}"#.to_owned(),
            // Exactly one name, and never a null one.
            r#"{"email":null}"#.to_owned(),
            r#"{"uid":null,"email":"fixture@example.invalid"}"#.to_owned(),
            r#"{"uid":1,"email":null}"#.to_owned(),
            r#"{"uid":1,"email":"fixture@example.invalid"}"#.to_owned(),
            r#"{"email":"a@example.invalid","email":"b@example.invalid"}"#.to_owned(),
            format!(r#"{{"email":"{long}"}}"#),
        ] {
            for method in ["POST", "DELETE"] {
                assert_eq!(
                    parse(&request(method, PATH, &[JSON], &body)),
                    Err(Refused::BadRequest),
                    "{method} {body}"
                );
            }
        }
    }

    #[test]
    fn the_caller_question_is_one_exact_query_on_get() {
        let ask = |method: &str, query: &str, body: &str| {
            parse(&request(method, &format!("{PATH}?{query}"), &[JSON], body))
        };
        assert_eq!(ask("GET", "caller=me", ""), Ok(Input::Caller));
        for query in [
            "caller",
            "caller=",
            "caller=1",
            "caller=ME",
            "caller=me&",
            "caller=me&uid=1",
            "uid=1&caller=me",
            "caller=me&caller=me",
            "caller=%6de",
        ] {
            assert_eq!(ask("GET", query, ""), Err(Refused::BadRequest), "{query}");
        }
        for method in ["POST", "DELETE"] {
            assert_eq!(
                ask(method, "caller=me", r#"{"uid":1}"#),
                Err(Refused::BadRequest),
                "{method}"
            );
        }
        assert_eq!(ask("GET", "caller=me", "{}"), Err(Refused::BadRequest));
        assert_eq!(ask("HEAD", "caller=me", ""), Err(Refused::Method));
        assert_eq!(
            serde_json::to_string(&CallerResponse { site_admin: true }).unwrap(),
            r#"{"site_admin":true}"#
        );
    }

    #[test]
    fn every_bad_request_is_refused_before_identity() {
        let bad = |method: &str, target: &str, headers: &[(&str, &str)], body: &str| {
            assert_eq!(
                parse(&request(method, target, headers, body)),
                Err(Refused::BadRequest),
                "{method} {target} {headers:?} {body}"
            );
        };
        // Any query string, on any method, even an empty one.
        for method in ["GET", "POST", "DELETE"] {
            bad(method, &format!("{PATH}?"), &[JSON], r#"{"uid":1}"#);
            bad(method, &format!("{PATH}?uid=1"), &[JSON], r#"{"uid":1}"#);
        }
        // Not this path.
        bad("GET", "/api/v3/delphi/entitlements/", &[], "");
        // GET with a body, or declaring one.
        bad("GET", PATH, &[], "{}");
        bad("GET", PATH, &[("content-length", "2")], "");
        bad("GET", PATH, &[("transfer-encoding", "chunked")], "");
        for method in ["POST", "DELETE"] {
            // No JSON content type.
            bad(method, PATH, &[], r#"{"uid":1}"#);
            bad(
                method,
                PATH,
                &[("content-type", "text/plain")],
                r#"{"uid":1}"#,
            );
            bad(
                method,
                PATH,
                &[("content-type", "application/x-www-form-urlencoded")],
                "uid=1",
            );
            // Encoded bodies are not read.
            bad(
                method,
                PATH,
                &[JSON, ("content-encoding", "gzip")],
                r#"{"uid":1}"#,
            );
            // Not the request shape.
            for body in [
                "",
                "null",
                "[]",
                "1",
                "{}",
                r#"{"uid":"1"}"#,
                r#"{"uid":1.5}"#,
                r#"{"uid":1.0}"#,
                r#"{"uid":true}"#,
                r#"{"uid":null}"#,
                r#"{"uid":1,"uid":2}"#,
                r#"{"uid":1"#,
                // uid outside 1..=2147483647.
                r#"{"uid":0}"#,
                r#"{"uid":-1}"#,
                r#"{"uid":2147483648}"#,
                r#"{"uid":9007199254740993}"#,
                // Unknown fields are refused.
                r#"{"uid":1,"email":"fixture@example.invalid"}"#,
                r#"{"uid":1,"granted_by":2}"#,
            ] {
                bad(method, PATH, &[JSON], body);
            }
        }
        // An unknown source, and a source on a removal.
        for source in [r#""admin""#, r#""SITE_ADMIN""#, "1", "{}"] {
            bad(
                "POST",
                PATH,
                &[JSON],
                &format!(r#"{{"uid":1,"source":{source}}}"#),
            );
        }
        bad(
            "DELETE",
            PATH,
            &[JSON],
            r#"{"uid":1,"source":"site_admin"}"#,
        );
    }

    #[test]
    fn the_body_limit_is_1024_bytes() {
        let at = |len: usize| {
            let head = r#"{"uid":900001}"#;
            let body = format!("{head}{}", " ".repeat(len - head.len()));
            assert_eq!(body.len(), len);
            parse(&request("POST", PATH, &[JSON], &body))
        };
        assert!(at(contract::MAX_BODY_BYTES).is_ok());
        assert_eq!(at(contract::MAX_BODY_BYTES + 1), Err(Refused::BadRequest));
    }

    #[test]
    fn the_largest_uid_and_both_sources_and_the_charset_are_accepted() {
        let charset = ("content-type", "Application/JSON; charset=utf-8");
        assert_eq!(
            parse(&request("POST", PATH, &[charset], r#"{"uid":2147483647}"#)),
            Ok(Input::Grant {
                account: Account::Uid(i32::MAX),
                source: Source::SiteAdmin
            })
        );
        assert_eq!(
            parse(&request(
                "POST",
                PATH,
                &[JSON],
                r#"{"uid":1,"source":"auth0_role"}"#
            )),
            Ok(Input::Grant {
                account: Account::Uid(1),
                source: Source::Auth0Role
            })
        );
        assert_eq!(
            parse(&request(
                "POST",
                PATH,
                &[JSON],
                r#"{"source":"site_admin","uid":1}"#
            )),
            Ok(Input::Grant {
                account: Account::Uid(1),
                source: Source::SiteAdmin
            })
        );
        // A cookie is ignored, never a reason to refuse or to admit.
        assert_eq!(
            parse(&request("GET", PATH, &[("cookie", "token2=fixture")], "")),
            Ok(Input::List)
        );
    }

    #[test]
    fn sources_serialize_as_the_table_spells_them() {
        assert_eq!(
            serde_json::to_string(&Source::SiteAdmin).unwrap(),
            r#""site_admin""#
        );
        assert_eq!(
            serde_json::to_string(&Source::Auth0Role).unwrap(),
            r#""auth0_role""#
        );
        assert_eq!(Source::SiteAdmin.as_str(), "site_admin");
        assert_eq!(Source::Auth0Role.as_str(), "auth0_role");
        let request: GrantRequest = serde_json::from_str(r#"{"uid":3}"#).unwrap();
        assert_eq!(request.source, None);
        assert_eq!(serde_json::to_string(&request).unwrap(), r#"{"uid":3}"#);
    }

    #[test]
    fn the_responses_round_trip_through_the_contract_types() {
        let held = Row {
            uid: 900001,
            granted_at: 1_764_000_000_000,
            granted_by: Some(900002),
            source: Source::SiteAdmin,
            email: Some("fixture@example.invalid".into()),
        };
        let list = ListResponse {
            rows: vec![held.clone()],
            truncated: false,
        };
        let text = serde_json::to_string(&list).unwrap();
        assert_eq!(
            text,
            r#"{"rows":[{"uid":900001,"granted_at":1764000000000,"granted_by":900002,"source":"site_admin","email":"fixture@example.invalid"}],"truncated":false}"#
        );
        assert_eq!(serde_json::from_str::<ListResponse>(&text).unwrap(), list);
        // The wire is what Node's res.json would send for the same object.
        assert_eq!(
            crate::js::stringify(&crate::js::parse(&text).unwrap()),
            text
        );
        for change in [
            ChangeResponse {
                uid: 900001,
                changed: true,
                row: Some(held),
            },
            ChangeResponse {
                uid: 900001,
                changed: false,
                row: None,
            },
        ] {
            let text = serde_json::to_string(&change).unwrap();
            assert_eq!(
                serde_json::from_str::<ChangeResponse>(&text).unwrap(),
                change
            );
            assert_eq!(
                crate::js::stringify(&crate::js::parse(&text).unwrap()),
                text
            );
        }
        assert_eq!(
            serde_json::to_string(&ChangeResponse {
                uid: 7,
                changed: false,
                row: None
            })
            .unwrap(),
            r#"{"uid":7,"changed":false,"row":null}"#
        );
    }

    #[test]
    fn the_record_line_names_the_change_and_nothing_private() {
        let line = record_line(
            "grant",
            900001,
            900002,
            Some(Source::SiteAdmin),
            Some(true),
            "ok",
        );
        assert_eq!(
            line,
            r#"{"event":"delphi_entitlement","action":"grant","uid":900001,"by":900002,"source":"site_admin","changed":true,"outcome":"ok"}"#
        );
        let line = record_line("revoke", 900001, 900002, None, Some(false), "ok");
        assert_eq!(
            line,
            r#"{"event":"delphi_entitlement","action":"revoke","uid":900001,"by":900002,"source":null,"changed":false,"outcome":"ok"}"#
        );
        let line = record_line("grant", 900001, 900002, None, None, "no_account");
        let parsed: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["changed"], serde_json::Value::Null);
        assert!(!line.contains('@'));
    }

    #[test]
    fn the_switch_off_builds_nothing() {
        // Read without setting: this test never writes the process
        // environment, which other tests share.
        if std::env::var(SWITCH).ok().as_deref() != Some("1") {
            assert!(Entitlements::from_env().unwrap().is_none());
        }
    }
}

#[cfg(all(test, feature = "db-tests"))]
#[path = "delphi_entitlements_tests.rs"]
mod database_tests;
