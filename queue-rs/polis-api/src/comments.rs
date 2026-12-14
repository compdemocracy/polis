//! Comment reads, including the legacy moderator/participant projection.
//! Report enrichment and unsupported moderation filters retain the Node handoff.
use crate::{
    db,
    http::{Outgoing, Request},
    js::{Js, Obj},
    params,
    route::{self, App, Res},
    shadow::reads,
};
use anyhow::Result;
use postgres::Client;

use crate::votes;

pub const PATH: &str = "/api/v3/comments";
/// The pool the lists are read on.
pub(crate) fn pool_limits() -> db::Limits {
    db::Limits {
        size: 2,
        acquire_timeout: std::time::Duration::from_millis(100),
        statement_timeout: std::time::Duration::from_millis(1000),
        max_lifetime: std::time::Duration::from_secs(300),
    }
}
/// The pool totals and moderator permissions are read on.
pub(crate) fn count_pool_limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: std::time::Duration::from_millis(100),
        statement_timeout: std::time::Duration::from_millis(1000),
        max_lifetime: std::time::Duration::from_secs(300),
    }
}
#[derive(Clone, Debug)]
struct Query {
    cid: String,
    moderation: bool,
    mod_in: Option<bool>,
    mod_gt: Option<i32>,
    voting_patterns: bool,
    tids: Option<Vec<i32>>,
    moderation_value: Option<i32>,
    limit: i64,
    offset: i64,
    paginated: bool,
}
fn boolean(v: &Js) -> Option<bool> {
    match v {
        Js::Bool(v) => Some(*v),
        Js::Num(v) => Some(*v != 0.0),
        Js::Str(v) => match v.to_lowercase().as_str() {
            "t" | "true" | "on" | "1" => Some(true),
            "f" | "false" | "off" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}
fn integer(v: &Js) -> Option<i32> {
    let n = route::get_int(v)?;
    if n >= i32::MIN as f64 && n <= i32::MAX as f64 {
        Some(n as i32)
    } else {
        None
    }
}
impl Query {
    #[cfg(test)]
    fn parse(req: &Request, body: &Js) -> Option<Self> {
        Self::parse_reasoned(req, body).ok()
    }

    /// `parse`, with the reason a request is handed back: one word of a
    /// closed set, never a key or a value of the request. The checks and
    /// their results are the same; a copy's observation records the reason.
    fn parse_reasoned(req: &Request, body: &Js) -> Result<Self, &'static str> {
        // Node's API reads no cookie: it authenticates with the Authorization
        // header alone. A Cookie header (the analytics cookies a browser sends
        // with every request, among them) changes nothing here, as it changes
        // nothing on Node.
        if req.headers.get("transfer-encoding").is_some() {
            return Err("shape_body");
        }
        let p = params::merged(body, &params::parse_query(req.query().unwrap_or_default()));
        let present = |k: &str| p.get(k).filter(|v| !matches!(v, Js::Null));
        if present("report_id").is_some() {
            return Err("report_id");
        }
        let moderation = present("moderation")
            .map(boolean)
            .transpose_option()
            .ok_or("param_moderation")?
            .unwrap_or(false);
        if let Some(length) = req.headers.get("content-length") {
            // The shared body parser already checked encoding and JSON syntax.
            // Admit bounded plain-list bodies; keep moderation framing unchanged.
            if moderation {
                return Err("moderation_body");
            }
            if length.parse::<usize>().map_err(|_| "shape_body")? != req.body.len()
                || req.body.len() > 65536
            {
                return Err("shape_body");
            }
        }
        if req.headers.get("authorization").is_some()
            && p.iter().any(|(k, _)| {
                if !moderation {
                    // Node ignores unrelated plain-list parameters. Identity
                    // overrides and PID lookup still belong to Node.
                    return matches!(k.as_str(), "pid" | "uid" | "xid" | "owner_uid");
                }
                !matches!(
                    k.as_str(),
                    "conversation_id"
                        | "tids"
                        | "mod"
                        | "moderation"
                        | "limit"
                        | "offset"
                        | "modIn"
                        | "mod_gt"
                        | "include_voting_patterns"
                )
            })
        {
            return Err(if moderation {
                "moderation_key"
            } else {
                "identity_parameter"
            });
        }
        let mod_in = present("modIn")
            .map(boolean)
            .transpose_option()
            .ok_or("param_mod_in")?;
        let voting_patterns = present("include_voting_patterns")
            .map(boolean)
            .transpose_option()
            .ok_or("param_voting_patterns")?
            .unwrap_or(false);
        let mod_gt = present("mod_gt")
            .map(integer)
            .transpose_option()
            .ok_or("param_mod_gt")?;
        // Only mod_gt <= -2 (no mod > threshold) and mod_gt == 0 (approved-only
        // when no explicit mod is set) are served here; other positive or -1
        // thresholds retain the Node handoff even when an explicit mod is set.
        if moderation && mod_gt.is_some_and(|n| n != 0 && n > -2) {
            return Err("moderation_mod_gt");
        }
        if moderation && present("pid").is_some() {
            return Err("moderation_pid");
        }
        if let Some(v) = present("pid") {
            integer(v).ok_or("param_pid")?;
        }
        let Some(Js::Str(cid)) = present("conversation_id") else {
            return Err("no_conversation_id");
        };
        if cid.encode_utf16().count() > 100 {
            return Err("shape_conversation_id");
        }
        let tids = match present("tids") {
            None => None,
            Some(Js::Str(s)) => Some(s.split(',').map(|s| to_i32(&Js::Str(s.into()))).collect()),
            Some(Js::Arr(a)) => Some(a.iter().map(to_i32).collect()),
            _ => return Err("param_tids"),
        };
        let moderation_value = present("mod")
            .map(integer)
            .transpose_option()
            .ok_or("param_mod")?;
        let limit = present("limit")
            .map(integer)
            .transpose_option()
            .ok_or("param_limit")?;
        let offset = present("offset")
            .map(integer)
            .transpose_option()
            .ok_or("param_offset")?
            .unwrap_or(0);
        // Negative offset with no pagination is a database-error path on Node.
        if limit.is_none() && offset < 0 {
            return Err("negative_offset");
        }
        Ok(Self {
            moderation,
            mod_in,
            mod_gt,
            voting_patterns,
            cid: cid.trim_matches(' ').into(),
            tids,
            moderation_value,
            limit: i64::from(
                limit
                    .map(|n| if n <= 0 { 50 } else { n.min(500) })
                    .unwrap_or(999),
            ),
            offset: i64::from(offset.max(0)),
            paginated: limit.is_some(),
        })
    }
}
trait TransposeOption<T> {
    fn transpose_option(self) -> Option<Option<T>>;
}
impl<T> TransposeOption<T> for Option<Option<T>> {
    fn transpose_option(self) -> Option<Option<T>> {
        match self {
            None => Some(None),
            Some(Some(v)) => Some(Some(v)),
            Some(None) => None,
        }
    }
}
/// JavaScript Number(value) >> 0, used by getArrayOfInt (not getInt).
pub(crate) fn to_i32(v: &Js) -> i32 {
    if let Js::Bool(v) = v {
        return i32::from(*v);
    }
    let n = crate::js::string_to_number(&v.to_js_string());
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(4294967296.0) as u32 as i32
}
const FILTER: &str = "zid=$1 AND active=true AND velocity>0 AND ($2::integer[] IS NULL OR tid=ANY($2)) AND ($3::integer IS NULL OR mod=$3) AND (($4::boolean AND mod=1) OR (NOT $4::boolean AND mod != -1))";
fn context(c: &mut Client, cid: &str) -> Result<Option<(i32, bool)>> {
    let Some(zid) = db::zid_for_conversation_id(c, cid)? else {
        return Ok(None);
    };
    let row = c.query_opt(
        "select strict_moderation from conversations where zid=$1",
        &[&zid],
    )?;
    Ok(row.map(|r| (zid, r.get::<_, Option<bool>>(0).unwrap_or(false))))
}
fn count(c: &mut Client, q: &Query, zid: i32, strict: bool) -> Result<i64> {
    Ok(c.query_one(
        &format!("select count(*) from comments where {FILTER}"),
        &[&zid, &q.tids, &q.moderation_value, &strict],
    )?
    .try_get(0)?)
}
fn rows(c: &mut Client, q: &Query, zid: i32, strict: bool) -> Result<Vec<Js>> {
    // SELECT * and the original created-only ordering retain Node's tied-row
    // behavior. A stronger ordering would be an observable contract change.
    let rows = c.query(
        &format!("select * from comments where {FILTER} order by created limit $5 offset $6"),
        &[
            &zid,
            &q.tids,
            &q.moderation_value,
            &strict,
            &q.limit,
            &q.offset,
        ],
    )?;
    rows.iter().map(project).collect()
}
// Node deliberately uses different modIn/mod_gt rules for its count and row
// queries. In rows, strictCheck resolves the absent request strict_moderation,
// so modIn tests the non-strict threshold even for a strict conversation, and
// Node applies `mod_gt` in rows whenever `mod_gt > -2` (including `0`).
// `apply_row_mod_gt` enables that row predicate on the newly served participant
// token path while keeping switch-off behavior unchanged from edge.
fn moderation_filter(
    q: &Query,
    strict: bool,
    visible: bool,
    counting: bool,
    apply_row_mod_gt: bool,
) -> String {
    let mut filter = String::from("comments.zid = ($1)");
    if let Some(value) = q.moderation_value {
        filter.push_str(&format!(" and comments.mod = {value}"));
    } else if let Some(value) = q
        .mod_gt
        .filter(|&v| counting || (apply_row_mod_gt && v > -2))
    {
        filter.push_str(&format!(" and comments.mod > {value}"));
    } else if let Some(included) = q.mod_in {
        let predicate = match (included, counting && strict) {
            (true, true) => "> 0",
            (true, false) => ">= 0",
            (false, true) => "<= 0",
            (false, false) => "< 0",
        };
        filter.push_str(&format!(" and comments.mod {predicate}"));
    }
    if visible {
        filter.push_str(" and comments.active = true and comments.velocity > 0");
        filter.push_str(if strict {
            " and comments.mod = 1"
        } else {
            " and comments.mod != -1"
        });
    }
    filter
}
fn moderation_count(
    c: &mut Client,
    q: &Query,
    zid: i32,
    strict: bool,
    visible: bool,
) -> Result<i64> {
    Ok(c.query_one(
        &format!(
            "select count(*) from comments where {}",
            moderation_filter(q, strict, visible, true, false)
        ),
        &[&zid],
    )?
    .try_get(0)?)
}
fn moderation_rows(
    c: &mut Client,
    q: &Query,
    zid: i32,
    strict: bool,
    visible: bool,
    apply_row_mod_gt: bool,
) -> Result<Vec<Js>> {
    let from = if q.voting_patterns {
        "(select tid, vote, count(*) from votes_latest_unique where zid = ($1) group by tid, vote) as foo full outer join comments on foo.tid = comments.tid"
    } else {
        "comments"
    };
    // Preserve the legacy join, lack of ORDER BY and pagination BEFORE merging
    // vote buckets. Reordering/aggregating in SQL would change served bytes.
    let columns = if q.voting_patterns {
        "foo.vote, foo.count, comments.*, comments.velocity::text AS node_velocity"
    } else {
        "comments.*, comments.velocity::text AS node_velocity"
    };
    let mut sql = format!(
        "select {columns} from {from} where {}",
        moderation_filter(q, strict, visible, false, apply_row_mod_gt)
    );
    if q.paginated {
        sql.push_str(&format!(" LIMIT {} OFFSET {}", q.limit, q.offset));
    }
    let rows = c.query(&sql, &[&zid])?;
    let mut counts = std::collections::HashMap::<i32, [f64; 3]>::new();
    if q.voting_patterns {
        for row in &rows {
            let tid = row.try_get::<_, i32>("tid")?;
            let bins = counts.entry(tid).or_default();
            let index = match votes::StorageConvention::CURRENT
                .decode(row.try_get::<_, Option<i16>>("vote")?.map(i32::from))
            {
                Some(votes::VoteChoice::Agree) => Some(0),
                Some(votes::VoteChoice::Disagree) => Some(1),
                Some(votes::VoteChoice::Pass) => Some(2),
                None => None,
            };
            if let Some(index) = index {
                bins[index] = row.try_get::<_, Option<i64>>("count")?.unwrap_or(0) as f64;
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut values = Vec::new();
    for row in rows {
        let tid = row.try_get::<_, i32>("tid")?;
        if q.voting_patterns && !seen.insert(tid) {
            continue;
        }
        let Js::Obj(mut value) = project(&row)? else {
            unreachable!()
        };
        if !visible {
            value.set(
                "velocity",
                row.try_get::<_, Option<String>>("node_velocity")?
                    .map(|n| Js::Num(crate::js::string_to_number(&n)))
                    .unwrap_or(Js::Null),
            );
            value.set(
                "mod",
                row.try_get::<_, Option<i32>>("mod")?
                    .map(|n| Js::Num(f64::from(n)))
                    .unwrap_or(Js::Null),
            );
            value.set(
                "active",
                row.try_get::<_, Option<bool>>("active")?
                    .map(Js::Bool)
                    .unwrap_or(Js::Null),
            );
        }
        if q.voting_patterns {
            let bins = counts.get(&tid).copied().unwrap_or_default();
            for (field, n) in ["agree_count", "disagree_count", "pass_count"]
                .into_iter()
                .zip(bins)
            {
                value.set(field, Js::Num(n));
            }
            value.set("count", Js::Num(bins.iter().sum()));
        }
        // finishArray/addConversationIds removes zid, appending this key after
        // the projected count fields for moderator responses only.
        if !visible {
            value.set("conversation_id", Js::Str(q.cid.clone()));
        }
        values.push(Js::Obj(value));
    }
    Ok(values)
}
pub(crate) fn project(r: &postgres::Row) -> Result<Js> {
    let mut o = Obj::new();
    o.set(
        "txt",
        r.try_get::<_, Option<String>>("txt")?
            .map(Js::Str)
            .unwrap_or(Js::Null),
    );
    o.set("tid", Js::Num(f64::from(r.try_get::<_, i32>("tid")?)));
    o.set(
        "created",
        r.try_get::<_, Option<i64>>("created")?
            .map(|n| Js::Str(n.to_string()))
            .unwrap_or(Js::Null),
    );
    o.set(
        "quote_src_url",
        r.try_get::<_, Option<String>>("quote_src_url")?
            .map(Js::Str)
            .unwrap_or(Js::Null),
    );
    for field in ["is_seed", "is_meta"] {
        o.set(
            field,
            r.try_get::<_, Option<bool>>(field)?
                .map(Js::Bool)
                .unwrap_or(Js::Null),
        );
    }
    o.set(
        "lang",
        r.try_get::<_, Option<String>>("lang")?
            .map(Js::Str)
            .unwrap_or(Js::Null),
    );
    o.set(
        "pid",
        r.try_get::<_, Option<i32>>("pid")?
            .map(|n| Js::Num(f64::from(n)))
            .unwrap_or(Js::Null),
    );
    o.set(
        "original_id",
        r.try_get::<_, Option<uuid::Uuid>>("original_id")?
            .map(|v| Js::Str(v.to_string()))
            .unwrap_or(Js::Null),
    );
    Ok(Js::Obj(o))
}
fn participant_verifier(app: &App) -> Option<&polis_auth::participant::Verifier> {
    app.comment_participant_verifier
        .as_deref()
        .or(app.participant_verifier.as_deref())
}

pub(crate) async fn handle(app: &App, req: &Request, body: &Js, res: Res) -> Outgoing {
    let (Some(pool), Some(read_pool)) = (&app.comments_db, &app.comments_count_db) else {
        return reads::handback("unconfigured");
    };
    let q = match Query::parse_reasoned(req, body) {
        Ok(q) => q,
        Err(reason) => return reads::handback(reason),
    };
    let participant = participant_verifier(app);
    // Preserve the participant-read opt-in for authenticated plain lists.
    if !q.moderation && req.headers.get("authorization").is_some() && participant.is_none() {
        return reads::handback("participant_reads_off");
    }
    // Keep plain-list account routing unchanged when participant reads are
    // enabled: OIDC account tokens continue handing back to Node on plain
    // lists, while moderation lists keep using signed-in account moderators.
    let oidc = if q.moderation {
        app.read_oidc.as_deref()
    } else {
        None
    };
    let Some(identity) = crate::hybrid_read::resolve_scoped(
        req.headers.get("authorization"),
        participant,
        oidc,
        pool,
        Some(&q.cid),
    )
    .await
    else {
        return reads::handback(reads::credential_reason(|| {
            crate::hybrid_read::handoff_class(
                req.headers.get("authorization"),
                participant.is_some(),
                oidc.is_some(),
                Some(&q.cid),
            )
        }));
    };
    let participant_caller = req
        .headers
        .get("authorization")
        .and_then(polis_auth::observability::credential_hints)
        .is_some_and(|payload| {
            payload.get("anonymous_participant").is_some()
                || payload.get("standard_user_participant").is_some()
        });
    let uid = if q.moderation { identity.uid() } else { None };
    let cid = q.cid.clone();
    let (zid, strict) = match pool.with(move |c| context(c, &cid)).await {
        Ok(Some(found)) => found,
        Ok(None) => return reads::handback("unknown_conversation"),
        Err(error) => return reads::handback(reads::database_reason(&error)),
    };
    reads::record(|record| record.zid = Some(zid));
    let visible = if let Some(uid) = uid {
        let admins = app.legacy_admin_uids.clone();
        match read_pool
            .with(move |c| crate::treevite_read::permits(c, zid, uid, &admins))
            .await
        {
            Ok(permitted) => !permitted,
            Err(error) => return reads::handback(reads::database_reason(&error)),
        }
    } else {
        true
    };
    let total = if q.paginated {
        let copy = q.clone();
        match read_pool
            .with(move |c| {
                if copy.moderation {
                    moderation_count(c, &copy, zid, strict, visible)
                } else {
                    count(c, &copy, zid, strict)
                }
            })
            .await
        {
            Ok(n) => Some(n),
            Err(error) => return reads::handback(reads::database_reason(&error)),
        }
    } else {
        None
    };
    let copy = q.clone();
    let values = match pool
        .with(move |c| {
            if copy.moderation {
                moderation_rows(c, &copy, zid, strict, visible, participant_caller)
            } else {
                rows(c, &copy, zid, strict)
            }
        })
        .await
    {
        Ok(values) => values,
        Err(error) => return reads::handback(reads::database_reason(&error)),
    };
    reads::record(|record| record.rows = Some(reads::Rows::of(values.len())));
    let payload = if let Some(total) = total {
        let mut pagination = Obj::new();
        pagination.set("limit", Js::Num(q.limit as f64));
        pagination.set("offset", Js::Num(q.offset as f64));
        pagination.set("total", Js::Num(total as f64));
        pagination.set("hasMore", Js::Bool(q.offset + q.limit < total));
        let mut result = Obj::new();
        result.set("comments", Js::Arr(values));
        result.set("pagination", Js::Obj(pagination));
        Js::Obj(result)
    } else {
        Js::Arr(values)
    };
    route::json(req, res, &payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Headers;
    fn request(query: &str) -> Request {
        Request {
            method: "GET".into(),
            target: format!("{PATH}?{query}"),
            headers: Headers::default(),
            body: vec![],
        }
    }
    #[test]
    fn comments_authenticated_ignored_keys_and_json_parameters() {
        let mut req = request("conversation_id=abc&unused=value");
        req.headers = Headers::from_raw([("authorization", "Bearer fixture")]);
        assert!(Query::parse(&req, &Js::Null).is_some());
        req = request("conversation_id=abc&limit=1");
        req.body = br#"{"limit":2,"tids":[]}"#.to_vec();
        let length = req.body.len().to_string();
        req.headers = Headers::from_raw([
            ("authorization", "Bearer fixture"),
            ("content-type", "application/json"),
            ("content-length", &length),
        ]);
        let body = crate::js::parse(std::str::from_utf8(&req.body).unwrap()).unwrap();
        let q = Query::parse(&req, &body).unwrap();
        assert_eq!(q.limit, 1);
        assert_eq!(q.tids, Some(vec![]));
        // A numeric, incorrect length must fail independently of parsing it.
        let mismatch = (req.body.len() + 1).to_string();
        req.headers = Headers::from_raw([
            ("authorization", "Bearer fixture"),
            ("content-type", "application/json"),
            ("content-length", &mismatch),
        ]);
        assert!(Query::parse(&req, &body).is_none());
    }
    #[test]
    fn public_query_parsing_keeps_legacy_and_paginated_rules() {
        let q = Query::parse(
            &request("conversation_id=abc&limit=0&offset=-2&tids=1,0x2,bad&mod=0"),
            &Js::Null,
        )
        .unwrap();
        assert_eq!(q.limit, 50);
        assert_eq!(q.offset, 0);
        assert!(q.paginated);
        assert_eq!(q.tids, Some(vec![1, 2, 0]));
        assert_eq!(q.moderation_value, Some(0));
        let q = Query::parse(
            &request("conversation_id=abc&offset=2&unknown=x"),
            &Js::Null,
        )
        .unwrap();
        assert!(!q.paginated);
        assert_eq!(q.limit, 999);
        assert_eq!(q.offset, 2);
        assert_eq!(to_i32(&Js::Bool(true)), 1);
        assert_eq!(to_i32(&Js::Str("4294967297".into())), 1);
    }
    #[test]
    fn unmoved_boundaries_return_to_node_before_database_work() {
        for query in [
            "",
            "conversation_id=abc&moderation=true&mod_gt=1",
            "conversation_id=abc&report_id=x",
            "conversation_id=abc&limit[]=1",
            "conversation_id=abc&mod=bad",
            "conversation_id=abc&offset=-1",
            "conversation_id=abc&modIn=bad",
        ] {
            assert!(
                Query::parse(&request(query), &Js::Null).is_none(),
                "{query}"
            );
        }
        for name in ["content-length", "transfer-encoding"] {
            let mut req = request("conversation_id=abc");
            req.headers = Headers::from_raw([(name, "value")]);
            assert!(Query::parse(&req, &Js::Null).is_none(), "{name}");
        }
    }
    /// Node reads no cookie, so the analytics cookies a browser sends with
    /// every request change nothing: the same query, or the same reason to
    /// hand back, as the request without them.
    #[test]
    fn an_analytics_cookie_is_read_as_no_cookie() {
        for query in [
            "conversation_id=abc",
            "conversation_id=abc&limit=2&tids=1,2",
            "conversation_id=abc&moderation=true&include_voting_patterns=true",
            "conversation_id=abc&report_id=x",
            "conversation_id=abc&offset=-1",
        ] {
            let bare = Query::parse_reasoned(&request(query), &Js::Null);
            let mut req = request(query);
            req.headers = Headers::from_raw([(
                "cookie",
                "_ga=GA1.1.1234567890.1700000000; _ga_FIXTURE01=GS1.1.1700000000.1.1.1700000000.0.0.0",
            )]);
            let with = Query::parse_reasoned(&req, &Js::Null);
            assert_eq!(format!("{with:?}"), format!("{bare:?}"), "{query}");
        }
        assert!(Query::parse_reasoned(&request("conversation_id=abc"), &Js::Null).is_ok());
    }
    #[cfg(feature = "db-tests")]
    #[test]
    fn typed_comment_queries_preserve_visibility_projection_and_pagination() {
        let url =
            std::env::var("POLIS_API_TEST_DATABASE_URL").expect("db-tests requires PostgreSQL");
        let mut c = Client::connect(&url, postgres::NoTls).unwrap();
        let schema = format!("comment_read_test_{}", std::process::id());
        c.batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema};
        CREATE TABLE zinvites(zid integer,zinvite text);
        CREATE TABLE conversations(zid integer,strict_moderation boolean);
        CREATE TABLE comments(zid integer,tid integer,txt text,created bigint,quote_src_url text,is_seed boolean,is_meta boolean,lang text,pid integer,original_id uuid,active boolean,velocity real,mod integer);
        INSERT INTO zinvites VALUES(1,'abc'); INSERT INTO conversations VALUES(1,false);
        INSERT INTO comments VALUES
        (1,0,'pending',10,null,true,false,'en',0,null,true,1,0),
        (1,1,'approved',20,null,false,false,'en',1,'11111111-2222-4333-8444-555555555555',true,1,1),
        (1,2,'hidden',30,null,false,false,'en',2,null,true,1,-1),
        (1,3,'inactive',40,null,false,false,'en',3,null,false,1,1),
        (1,4,'muted',50,null,false,false,'en',4,null,true,0,1);" )).unwrap();
        assert_eq!(context(&mut c, "abc").unwrap(), Some((1, false)));
        assert_eq!(context(&mut c, "absent").unwrap(), None);
        let q = Query::parse(&request("conversation_id=abc&limit=1&offset=1"), &Js::Null).unwrap();
        assert_eq!(count(&mut c, &q, 1, false).unwrap(), 2);
        assert_eq!(count(&mut c, &q, 1, true).unwrap(), 1);
        let selected = rows(&mut c, &q, 1, false).unwrap();
        assert_eq!(selected.len(), 1);
        let o = selected[0].as_obj().unwrap();
        assert_eq!(o.get("created"), Some(&Js::Str("20".into())));
        assert_eq!(
            o.get("original_id"),
            Some(&Js::Str("11111111-2222-4333-8444-555555555555".into()))
        );
        assert!(o.get("zid").is_none());
        assert!(o.get("uid").is_none());
        let q = Query::parse(&request("conversation_id=abc&tids=0"), &Js::Null).unwrap();
        assert_eq!(rows(&mut c, &q, 1, false).unwrap().len(), 1);
        assert!(rows(&mut c, &q, 1, true).unwrap().is_empty());
        c.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .unwrap();
    }
    #[cfg(feature = "db-tests")]
    #[test]
    fn moderation_visibility_counts_and_legacy_pagination() {
        let url = std::env::var("POLIS_API_TEST_DATABASE_URL").unwrap();
        let mut c = Client::connect(&url, postgres::NoTls).unwrap();
        let schema = format!("comment_moderation_{}", std::process::id());
        c.batch_execute(&format!("CREATE SCHEMA {schema}; SET search_path={schema};
        CREATE TABLE comments(zid integer,tid integer,txt text,created bigint,quote_src_url text,is_seed boolean,is_meta boolean,lang text,pid integer,original_id uuid,active boolean,velocity real,mod integer);
        CREATE TABLE votes_latest_unique(zid integer,tid integer,vote smallint);
        INSERT INTO comments VALUES
        (1,0,'pending',10,null,true,false,'en',0,null,true,1,0),
        (1,1,'approved',20,null,false,false,'en',1,null,true,0.1,1),
        (1,2,'hidden',30,null,false,false,'en',2,null,true,1,-1),
        (1,3,'inactive',40,null,false,false,'en',3,null,false,1,1),
        (1,4,'muted',50,null,false,false,'en',4,null,true,0,1);")).unwrap();
        // All valid fixture values pass through the declared storage boundary.
        for vote in [
            votes::VoteChoice::Agree,
            votes::VoteChoice::Agree,
            votes::VoteChoice::Disagree,
            votes::VoteChoice::Pass,
        ] {
            let stored = i16::try_from(votes::StorageConvention::CURRENT.encode(vote)).unwrap();
            c.execute(
                "INSERT INTO votes_latest_unique VALUES (1,1,$1)",
                &[&stored],
            )
            .unwrap();
        }
        let q = Query::parse(
            &request("conversation_id=abc&moderation=true&include_voting_patterns=true"),
            &Js::Null,
        )
        .unwrap();
        let values = moderation_rows(&mut c, &q, 1, true, true, false).unwrap();
        assert_eq!(values.len(), 1);
        let v = values[0].as_obj().unwrap();
        assert_eq!(v.get("tid"), Some(&Js::Num(1.0)));
        for (field, n) in [
            ("agree_count", 2.0),
            ("disagree_count", 1.0),
            ("pass_count", 1.0),
            ("count", 4.0),
        ] {
            assert_eq!(v.get(field), Some(&Js::Num(n)));
        }
        for field in ["mod", "active", "velocity", "conversation_id", "uid", "zid"] {
            assert!(v.get(field).is_none(), "{field}");
        }
        assert_eq!(moderation_count(&mut c, &q, 1, true, true).unwrap(), 1);
        assert_eq!(moderation_count(&mut c, &q, 1, false, true).unwrap(), 2);
        let all = moderation_rows(&mut c, &q, 1, true, false, false).unwrap();
        assert_eq!(all.len(), 5);
        let approved = all
            .iter()
            .find(|v| v.as_obj().unwrap().get("tid") == Some(&Js::Num(1.0)))
            .unwrap();
        assert_eq!(
            approved.as_obj().unwrap().get("velocity"),
            Some(&Js::Num(0.1))
        );
        for v in all {
            assert_eq!(
                v.as_obj().unwrap().get("conversation_id"),
                Some(&Js::Str("abc".into()))
            );
        }
        for strict in [false, true] {
            for query in ["&mod=-1", "&modIn=false"] {
                let q = Query::parse(
                    &request(&format!("conversation_id=abc&moderation=true{query}")),
                    &Js::Null,
                )
                .unwrap();
                assert!(
                    moderation_rows(&mut c, &q, 1, strict, true, false)
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(moderation_count(&mut c, &q, 1, strict, true).unwrap(), 0);
            }
        }
        // Node ignores tids on moderation and does not use offset without limit.
        let q = Query::parse(
            &request("conversation_id=abc&moderation=true&tids=99&offset=99"),
            &Js::Null,
        )
        .unwrap();
        assert_eq!(
            moderation_rows(&mut c, &q, 1, false, true, false)
                .unwrap()
                .len(),
            2
        );
        // On the participant-token path, mod_gt=0 filters rows with mod > 0
        // (matching Node), explicit mod still takes precedence, and mod_gt=-2
        // still falls through to modIn in rows while filtering count.
        let q = Query::parse(
            &request("conversation_id=abc&moderation=true&mod_gt=0"),
            &Js::Null,
        )
        .unwrap();
        let nonmod = moderation_rows(&mut c, &q, 1, false, true, true).unwrap();
        assert_eq!(nonmod.len(), 1);
        assert_eq!(nonmod[0].as_obj().unwrap().get("tid"), Some(&Js::Num(1.0)));
        assert_eq!(moderation_count(&mut c, &q, 1, false, true).unwrap(), 1);
        let owner_rows = moderation_rows(&mut c, &q, 1, false, false, true).unwrap();
        let owner_tids: Vec<f64> = owner_rows
            .iter()
            .map(|r| match r.as_obj().unwrap().get("tid") {
                Some(Js::Num(n)) => *n,
                other => panic!("unexpected tid {other:?}"),
            })
            .collect();
        assert_eq!(owner_tids, vec![1.0, 3.0, 4.0]);
        assert_eq!(moderation_count(&mut c, &q, 1, false, false).unwrap(), 3);
        let q_mod = Query::parse(
            &request("conversation_id=abc&moderation=true&mod=0&mod_gt=0"),
            &Js::Null,
        )
        .unwrap();
        let mod_override = moderation_rows(&mut c, &q_mod, 1, false, false, true).unwrap();
        assert_eq!(mod_override.len(), 1);
        assert_eq!(
            mod_override[0].as_obj().unwrap().get("tid"),
            Some(&Js::Num(0.0))
        );
        assert_eq!(
            moderation_count(&mut c, &q_mod, 1, false, false).unwrap(),
            1
        );
        let q_neg2 = Query::parse(
            &request("conversation_id=abc&moderation=true&mod_gt=-2&modIn=false"),
            &Js::Null,
        )
        .unwrap();
        let neg2_rows = moderation_rows(&mut c, &q_neg2, 1, false, false, true).unwrap();
        assert_eq!(neg2_rows.len(), 1);
        assert_eq!(
            neg2_rows[0].as_obj().unwrap().get("tid"),
            Some(&Js::Num(2.0))
        );
        assert_eq!(
            moderation_count(&mut c, &q_neg2, 1, false, false).unwrap(),
            5
        );
        let q = Query::parse(
            &request(
                "conversation_id=abc&moderation=true&include_voting_patterns=true&mod=1&limit=1",
            ),
            &Js::Null,
        )
        .unwrap();
        let values = moderation_rows(&mut c, &q, 1, true, true, false).unwrap();
        assert_eq!(values.len(), 1);
        // A one-row page contains one vote bucket, not the full statement total.
        let total = values[0].as_obj().unwrap().get("count").unwrap();
        assert!(total == &Js::Num(1.0) || total == &Js::Num(2.0));
        c.batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
            .unwrap();
    }
}
