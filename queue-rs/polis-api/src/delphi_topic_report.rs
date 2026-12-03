//! `GET /api/v3/delphi/topicReport?report_id=<id>`: the topic report of a
//! report's conversation, one `polis-topic-report/1` document ([`document`]).
//!
//! The jobs store the numbers as one document and each text by itself. A
//! request reads what is stored and which comments participants are shown now,
//! and the answer is put together from that ([`assemble`]):
//!
//! 1. Each stored document is checked whole ([`document::Report::check`]) and
//!    given the texts that name it and hold. A text that does not hold is left
//!    out and logged; the others stay.
//! 2. One document is chosen ([`choose`]): the one with the largest share of
//!    its texts written, and of equals the newest. So while the texts of a
//!    newer document are being written, readers keep the older one whole. The
//!    answer is never put together from two documents.
//! 3. The comments participants are not shown now go out of it, with every
//!    sentence that cites them ([`document::Report::for_reader`]). Nothing is
//!    worked out again.
//!
//! **Where it is stored** is one function, [`stored`], which today finds
//! nothing: the result store has no family for the numbers yet. Everything
//! else here is as it will be.
//!
//! **Who**: anyone who holds the report id, and everyone gets the same form,
//! moderators too. The route reads no identity.
//!
//! **Comments not shown now** are those the participants' comment list leaves
//! out (`server/src/comment.ts`, `participantVisibleClause`): inactive, muted,
//! moderated out, and under strict moderation those not accepted. The report
//! has the comments' words in it, so it shows none that list does not. A
//! comment that is not found is not shown. It is read with each request, so a
//! moderation reaches the next one.
//!
//! **The participation path** (votes, comments, the next comment) shares no
//! connection and no place with this route. A request takes one of
//! [`MAX_IN_FLIGHT`] places before anything is read, or is answered 503 at
//! once. It reads on the route's own pool ([`pool_limits`]) and gives the
//! connection back before anything is put together. Putting a form together
//! takes CPU the other routes need, so one is made at a time, off the
//! runtime's threads, and after each the process makes none for
//! [`REST`] times as long as it took. Forms are kept ([`FORMS_KEPT`]), so a
//! form is made once until something it is made from changes.
use crate::{
    http::{Outgoing, Request},
    route::{self, App, Res},
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

// Both workspaces compile the same contract modules.
#[allow(dead_code)]
#[path = "../../polis-contracts/src/delphi_topic_report.rs"]
pub(crate) mod contract;
#[allow(dead_code)]
#[path = "../../polis-contracts/src/topic_report/mod.rs"]
pub(crate) mod document;
pub use contract::PATH;
use contract::{NoReport, Refused};
use document::{GroupsText, Invalid, Narrative, Report, Statement, TextName, Texts};

/// The env whose results are read: the one the topic map reads its named runs
/// from, because a report is made from such a run.
pub const ENV: &str = "POLIS_API_DELPHI_TOPIC_MAP_SHADOW_ENV";

/// Requests in the process at once; any other is answered 503.
pub const MAX_IN_FLIGHT: usize = 4;
/// The whole request, from its place to the bytes it sends.
pub const DEADLINE: Duration = Duration::from_millis(3000);
/// Documents one conversation's answer is chosen from, newest first.
pub const MAX_DOCUMENTS: usize = 4;
/// Bytes of everything read for one answer. More is refused (422).
pub const MAX_STORED_BYTES: usize = 4 * 1024 * 1024;
/// Bytes of the form sent, before compression. More is refused (422). A stored
/// document is at most 1 MiB, and its texts are a few KB each.
pub const MAX_FORM_BYTES: usize = 1_572_864;
/// Comments a conversation can show for a report of it to be served: the ids
/// of those shown now are read.
pub const MAX_SHOWN: usize = 25_000;
/// After making a form the process makes none for this many times as long as
/// it took, so over time at most a tenth of one CPU...
pub const REST: u32 = 9;
/// ...but never for longer than this, so that one form that a busy host made
/// slowly does not close the route.
pub const REST_MOST: Duration = Duration::from_secs(2);
/// Forms a process keeps, least recently used out first: at most this many...
pub const FORMS_KEPT: usize = 64;
/// ...and at most this many bytes of them, the form and its gzip.
pub const FORM_BYTES_KEPT: usize = 16 * 1024 * 1024;

/// Two connections, short waits: the route sheds rather than queues.
pub fn pool_limits() -> crate::db::Limits {
    crate::db::Limits {
        size: 2,
        acquire_timeout: Duration::from_millis(50),
        statement_timeout: Duration::from_millis(1000),
        max_lifetime: Duration::from_secs(300),
    }
}

/// The env from the deployment's setting ([`ENV`]). Only a shadow's.
pub fn env_from_setting(value: Option<&str>) -> anyhow::Result<String> {
    match value.filter(|v| v.starts_with(crate::delphi_topic_map::SHADOW_PREFIX)) {
        Some(env) => Ok(env.to_owned()),
        None => anyhow::bail!("topic report reads need {ENV}, a shadow- env"),
    }
}

/// What the jobs stored for one conversation, as the bytes they stored.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stored {
    /// Numbers documents, newest first, without texts.
    pub(crate) documents: Vec<Vec<u8>>,
    /// Texts, newest first in each list: the first that holds is in.
    pub(crate) how_groups_differ: Vec<Vec<u8>>,
    pub(crate) narratives: Vec<Vec<u8>>,
    pub(crate) statements: Vec<Vec<u8>>,
}

impl Stored {
    fn parts(&self) -> [&Vec<Vec<u8>>; 4] {
        [
            &self.documents,
            &self.how_groups_differ,
            &self.narratives,
            &self.statements,
        ]
    }

    fn bytes(&self) -> usize {
        self.parts().into_iter().flatten().map(Vec::len).sum()
    }

    /// The SHA-256 of all of it: what a form is kept under.
    fn digest(&self) -> [u8; 32] {
        let mut sha = Sha256::new();
        for list in self.parts() {
            sha.update((list.len() as u64).to_be_bytes());
            for bytes in list {
                sha.update((bytes.len() as u64).to_be_bytes());
                sha.update(bytes);
            }
        }
        sha.finalize().into()
    }
}

/// **The storage read**: everything stored for the conversation, at most
/// [`MAX_DOCUMENTS`] documents and [`MAX_STORED_BYTES`], counted in the
/// statement before any of it crosses the connection.
///
/// It finds nothing today, and sends no statement. The result store takes a
/// document only under a family of its catalog, and there is none for the
/// numbers. When there is one, this function reads, in `env` for `zid`:
///
/// - the numbers job's published documents, newest first, and any older one a
///   stored text names;
/// - the texts published for them: how the groups differ, each topic's
///   narrative and each topic's statement, newest first.
///
/// Every row must name the job that published it, as the topic map's do.
fn stored(
    _c: &mut postgres::Client,
    _env: &str,
    _zid: i32,
    _state: &State,
) -> anyhow::Result<Stored> {
    #[cfg(test)]
    if let Some(stored) = lock(&_state.0.fixture).clone() {
        return Ok(stored);
    }
    Ok(Stored::default())
}

/// The ids of the conversation's comments participants are shown now, in
/// order, read at most one past [`MAX_SHOWN`].
fn shown(c: &mut postgres::Client, zid: i32) -> anyhow::Result<Vec<i32>> {
    let row = c.query_one(
        "SELECT COALESCE(array_agg(s.tid ORDER BY s.tid), '{}'::integer[]) FROM \
         (SELECT c.tid FROM public.comments c JOIN public.conversations v ON v.zid=c.zid \
          WHERE c.zid=$1 AND c.active AND c.velocity>0 \
           AND CASE WHEN v.strict_moderation THEN c.mod=1 ELSE c.mod<>-1 END LIMIT $2) s",
        &[&zid, &(MAX_SHOWN as i64 + 1)],
    )?;
    Ok(row.try_get(0)?)
}

/// What one request read.
struct Read {
    stored: Stored,
    shown: Vec<i32>,
}

enum Found {
    UnknownReport,
    NotStored,
    TooLarge,
    Read(Read),
}

fn read(
    c: &mut postgres::Client,
    env: &str,
    report_id: &str,
    state: &State,
) -> anyhow::Result<Found> {
    // As getZidFromReport: no row, a null and a zero name no conversation.
    let zid = c
        .query_opt(
            "SELECT zid FROM public.reports WHERE report_id=$1 LIMIT 1",
            &[&report_id],
        )?
        .map(|r| r.try_get::<_, Option<i32>>(0))
        .transpose()?
        .flatten()
        .filter(|zid| *zid != 0);
    let Some(zid) = zid else {
        return Ok(Found::UnknownReport);
    };
    let stored = stored(c, env, zid, state)?;
    if stored.documents.is_empty() {
        return Ok(Found::NotStored);
    }
    if stored.documents.len() > MAX_DOCUMENTS || stored.bytes() > MAX_STORED_BYTES {
        return Ok(Found::TooLarge);
    }
    // After the report, so that a moderation is never older than the read.
    let shown = shown(c, zid)?;
    if shown.len() > MAX_SHOWN {
        return Ok(Found::TooLarge);
    }
    Ok(Found::Read(Read { stored, shown }))
}

/// One document with its texts, before any comment is taken out.
pub(crate) struct Candidate {
    pub(crate) report: Report,
    /// Texts in it, and texts its rule gives it.
    written: usize,
    given: usize,
}

/// Something stored that is not in the answer, for the log. It names topics
/// and comment ids and never a comment's or a text's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeftOut {
    pub(crate) what: String,
    pub(crate) why: String,
}

/// The texts of `lists` that parse, each with the digest of the document it
/// names. One that does not parse is left out.
fn parse_texts<T: serde::de::DeserializeOwned>(
    list: &[Vec<u8>],
    what: &str,
    left_out: &mut Vec<LeftOut>,
) -> Vec<T> {
    list.iter()
        .filter_map(|bytes| match serde_json::from_slice(bytes) {
            Ok(text) => Some(text),
            // Not serde's own words: they can quote the text.
            Err(_) => {
                left_out.push(LeftOut {
                    what: what.to_owned(),
                    why: "it does not read as its type".into(),
                });
                None
            }
        })
        .collect()
}

/// Each stored document that is whole, with the texts that name it and hold,
/// newest first; and what was left out.
pub(crate) fn assemble(stored: &Stored) -> (Vec<Candidate>, Vec<LeftOut>) {
    let mut left_out = Vec::new();
    let groups: Vec<GroupsText> = parse_texts(
        &stored.how_groups_differ,
        "how the groups differ",
        &mut left_out,
    );
    let narratives: Vec<Narrative> = parse_texts(&stored.narratives, "a narrative", &mut left_out);
    let statements: Vec<Statement> = parse_texts(&stored.statements, "a statement", &mut left_out);
    let mut candidates = Vec::new();
    for (i, bytes) in stored.documents.iter().enumerate() {
        let built = serde_json::from_slice::<Report>(bytes)
            .map_err(|_| Invalid("it does not read as a report".into()))
            .and_then(|report| {
                report.check()?;
                let sha = report.numbers_sha256()?;
                let of_it = |made: &document::Made| made.numbers_sha256 == sha;
                // Of several for one place the first that holds is in; how the
                // groups differ has one place, so the others are not offered.
                let mut groups = groups.iter().filter(|t| of_it(&t.made)).cloned();
                let mut texts = Texts {
                    how_groups_differ: groups.next(),
                    narratives: narratives
                        .iter()
                        .filter(|t| of_it(&t.made))
                        .cloned()
                        .collect(),
                    statements: statements
                        .iter()
                        .filter(|t| of_it(&t.made))
                        .cloned()
                        .collect(),
                };
                let mut refused = Vec::new();
                loop {
                    let (report, not_held) = report.with_texts_that_hold(texts.clone())?;
                    let next = not_held
                        .iter()
                        .any(|t| t.text == TextName::HowGroupsDiffer)
                        .then(|| groups.next());
                    match next {
                        Some(Some(older)) => {
                            refused.extend(
                                not_held
                                    .into_iter()
                                    .filter(|t| t.text == TextName::HowGroupsDiffer),
                            );
                            texts.how_groups_differ = Some(older);
                        }
                        _ => {
                            refused.extend(not_held);
                            return Ok((report, refused));
                        }
                    }
                }
            });
        match built {
            Ok((report, refused)) => {
                left_out.extend(refused.into_iter().map(|t| LeftOut {
                    what: match t.text {
                        TextName::HowGroupsDiffer => "how the groups differ".into(),
                        TextName::Narrative(topic) => format!("narrative {topic}"),
                        TextName::Statement(topic) => format!("statement {topic}"),
                    },
                    why: t.why.0,
                }));
                candidates.push(Candidate::of(report));
            }
            Err(why) => left_out.push(LeftOut {
                what: format!("document {} of {}", i + 1, stored.documents.len()),
                why: why.0,
            }),
        }
    }
    (candidates, left_out)
}

impl Candidate {
    fn of(report: Report) -> Self {
        let count =
            |of: fn(&document::Topic) -> bool| report.topics.iter().filter(|t| of(t)).count();
        let written = usize::from(report.how_groups_differ.is_some())
            + count(|t| t.narrative.is_some())
            + count(|t| t.statement.is_some());
        let given = usize::from(report.groups.len() > 1)
            + count(|t| t.chosen.narrative)
            + count(|t| t.chosen.statement);
        Self {
            report,
            written,
            given,
        }
    }
}

/// Which document is served, of candidates newest first: the one with the
/// largest share of its texts written, and of equals the newest.
pub(crate) fn choose(candidates: Vec<Candidate>) -> Option<Report> {
    let mut best: Option<Candidate> = None;
    for c in candidates {
        // written / given, compared across; a document given no text is 0.
        let more = best
            .as_ref()
            .is_none_or(|b| c.written * b.given.max(1) > b.written * c.given.max(1));
        if more {
            best = Some(c);
        }
    }
    best.map(|c| c.report)
}

/// A form ready to send, kept.
struct Form {
    /// What it was made from: [`Stored::digest`], the document's comments, and
    /// those of them that were not shown.
    stored: [u8; 32],
    comments: Vec<i32>,
    held_back: BTreeSet<i32>,
    plain: Vec<u8>,
    gzip: Vec<u8>,
    /// The SHA-256 of `plain`. It says nothing `plain` does not.
    tag: String,
}

impl Form {
    fn bytes(&self) -> usize {
        self.plain.len() + self.gzip.len()
    }
}

fn not_shown(comments: &[i32], shown: &[i32]) -> BTreeSet<i32> {
    comments
        .iter()
        .copied()
        .filter(|id| shown.binary_search(id).is_err())
        .collect()
}

/// The form of what was read, made from nothing but that.
fn make(read: &Read, stored: [u8; 32]) -> (Result<Form, Refused>, Vec<LeftOut>) {
    let (candidates, left_out) = assemble(&read.stored);
    let form = choose(candidates)
        .ok_or(Refused::Unreadable)
        .and_then(|report| {
            let comments: Vec<i32> = report.comments.iter().map(|c| c.id).collect();
            let held_back = not_shown(&comments, &read.shown);
            let plain = serde_json::to_vec(&report.for_reader(&held_back))
                .map_err(|_| Refused::Unreadable)?;
            if plain.len() > MAX_FORM_BYTES {
                return Err(Refused::TooLarge);
            }
            let gzip = crate::compress::node_stream(&plain, true)
                .map_err(|_| Refused::Unreadable)?
                .concat();
            let tag = Sha256::digest(&plain)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            Ok(Form {
                stored,
                comments,
                held_back,
                plain,
                gzip,
                tag,
            })
        });
    (form, left_out)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Inner {
    places: Arc<Semaphore>,
    busy: AtomicU64,
    sent: AtomicU64,
    not_modified: AtomicU64,
    made: AtomicU64,
    left_out: AtomicU64,
    /// Held while a form is made. When the next may be.
    maker: Arc<tokio::sync::Mutex<Option<Instant>>>,
    /// Least recently used first.
    forms: Mutex<VecDeque<Arc<Form>>>,
    /// What a test says is stored.
    #[cfg(test)]
    fixture: Mutex<Option<Stored>>,
}

/// The route's places, kept forms and counters. Nothing else takes them.
#[derive(Clone)]
pub struct State(Arc<Inner>);

impl Default for State {
    fn default() -> Self {
        Self(Arc::new(Inner {
            places: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            busy: AtomicU64::new(0),
            sent: AtomicU64::new(0),
            not_modified: AtomicU64::new(0),
            made: AtomicU64::new(0),
            left_out: AtomicU64::new(0),
            maker: Arc::default(),
            forms: Mutex::default(),
            #[cfg(test)]
            fixture: Mutex::default(),
        }))
    }
}

/// A request's place, shared with its work off the runtime's threads, so a
/// request that gives up does not free it while that work runs.
type Place = Arc<OwnedSemaphorePermit>;

impl State {
    fn admit(&self) -> Option<Place> {
        self.0.places.clone().try_acquire_owned().ok().map(Arc::new)
    }

    /// The kept form of what was read, if it still is that form: the same
    /// stored bytes, and the same of its comments not shown.
    fn kept(&self, stored: &[u8; 32], shown: &[i32]) -> Option<Arc<Form>> {
        let mut forms = lock(&self.0.forms);
        let at = forms
            .iter()
            .position(|f| f.stored == *stored && f.held_back == not_shown(&f.comments, shown))?;
        let form = forms.remove(at)?;
        forms.push_back(form.clone());
        Some(form)
    }

    fn keep(&self, form: Arc<Form>) {
        let mut forms = lock(&self.0.forms);
        forms.push_back(form);
        while forms.len() > FORMS_KEPT
            || forms.iter().map(|f| f.bytes()).sum::<usize>() > FORM_BYTES_KEPT
        {
            forms.pop_front();
        }
    }

    /// For `/health`.
    pub(crate) fn health(&self) -> crate::js::Js {
        let mut body = crate::js::Obj::new();
        let places = MAX_IN_FLIGHT - self.0.places.available_permits();
        body.set("inFlight", crate::js::Js::Num(places as f64));
        for (key, value) in [
            ("busy", &self.0.busy),
            ("sent", &self.0.sent),
            ("notModified", &self.0.not_modified),
            ("made", &self.0.made),
            ("leftOut", &self.0.left_out),
        ] {
            body.set(
                key,
                crate::js::Js::Num(value.load(Ordering::Relaxed) as f64),
            );
        }
        body.set(
            "formsKept",
            crate::js::Js::Num(lock(&self.0.forms).len() as f64),
        );
        crate::js::Js::Obj(body)
    }

    /// The form of what was read: a kept one, or made here, one at a time in
    /// the process and with a rest after each ([`REST`]). Every wait is within
    /// the request's deadline. Once begun, a form is finished and kept even
    /// when its request has given up.
    async fn form(&self, read: Read, place: Place) -> Result<Arc<Form>, Refused> {
        let digested = place.clone();
        let (read, stored) = tokio::task::spawn_blocking(move || {
            let _place = digested;
            let stored = read.stored.digest();
            (read, stored)
        })
        .await
        .map_err(|_| Refused::Busy)?;
        if let Some(form) = self.kept(&stored, &read.shown) {
            return Ok(form);
        }
        let mut maker = self.0.maker.clone().lock_owned().await;
        // Another request may have made it meanwhile.
        if let Some(form) = self.kept(&stored, &read.shown) {
            return Ok(form);
        }
        if let Some(next) = *maker {
            tokio::time::sleep_until(next.into()).await;
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _place = place;
            let started = Instant::now();
            let (form, left_out) = make(&read, stored);
            state.0.made.fetch_add(1, Ordering::Relaxed);
            for text in &left_out {
                state.0.left_out.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "event": "delphi_topic_report_left_out",
                        "what": text.what,
                        "why": text.why,
                    })
                );
            }
            let form = form.map(Arc::new);
            if let Ok(form) = &form {
                state.keep(form.clone());
            }
            *maker = Some(Instant::now() + (started.elapsed() * REST).min(REST_MOST));
            form
        })
        .await
        .map_err(|_| Refused::Busy)?
    }
}

/// The report id asked for: `Some(None)` is a request without one. `None`
/// hands the request back to Node, whose answer for this path is 404: another
/// method or path, a body, or a query this route does not read.
pub fn parse(app: &App, req: &Request) -> Option<Option<String>> {
    if app.delphi_topic_report_db.is_none()
        || req.path() != PATH
        || !matches!(req.method.as_str(), "GET" | "HEAD")
        || !req.body.is_empty()
        || req.headers.get("transfer-encoding").is_some()
        || req.headers.get("content-length").is_some_and(|s| s != "0")
    {
        return None;
    }
    let raw = req.query().unwrap_or("");
    if raw.len() > 1024 {
        return None;
    }
    let mut report_id = None;
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if k != "report_id"
            || report_id.is_some()
            || v.len() > 100
            || !v
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        report_id = Some(v.into_owned());
    }
    Some(report_id.filter(|id| !id.is_empty()))
}

enum Answer {
    NoReport(NoReport),
    Form(Arc<Form>),
}

pub async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    let (Some(report_id), Some(pool)) = (parse(app, req), &app.delphi_topic_report_db) else {
        return route::bad_gateway();
    };
    let state = &app.delphi_topic_report;
    let Some(place) = state.admit() else {
        return refuse(state, req, res, Refused::Busy);
    };
    let env = app.delphi_topic_report_env.clone();
    let answer = answer(state, pool, env, report_id, place.clone());
    match tokio::time::timeout(DEADLINE, answer)
        .await
        .unwrap_or(Err(Refused::Busy))
    {
        Err(refused) => refuse(state, req, res, refused),
        Ok(Answer::NoReport(body)) => match crate::wire::to_json(&body) {
            Ok(body) => route::json_text(req, res, 200, body),
            Err(_) => route::bad_gateway(),
        },
        Ok(Answer::Form(form)) => {
            let gzip = route::negotiate_gzip(req);
            let held = crate::delphi_topic_map::client_tags(req)
                .iter()
                .any(|tag| tag == "*" || *tag == form.tag);
            let body = if held {
                state.0.not_modified.fetch_add(1, Ordering::Relaxed);
                None
            } else {
                state.0.sent.fetch_add(1, Ordering::Relaxed);
                // The places bound the bytes still on their way to clients.
                crate::http::hold_until_written(place);
                Some(if gzip {
                    form.gzip.clone()
                } else {
                    form.plain.clone()
                })
            };
            route::stored_json(req, res, body, gzip, &format!("W/\"{}\"", form.tag), false)
        }
    }
}

async fn answer(
    state: &State,
    pool: &Arc<crate::db::Pool>,
    env: String,
    report_id: Option<String>,
    place: Place,
) -> Result<Answer, Refused> {
    let report_id = report_id.ok_or(Refused::MissingReport)?;
    let (asked, reading, held) = (report_id.clone(), state.clone(), place.clone());
    let found = pool
        .with(move |c| {
            let _place = held;
            crate::delphi_topic_map::classified(read(c, &env, &asked, &reading))
        })
        .await
        // No connection, or the database slower than its limits.
        .map_err(|_| Refused::Busy)?
        // A statement this login may not run, or a value that does not read.
        .map_err(|_| Refused::Unreadable)?;
    match found {
        Found::UnknownReport => Err(Refused::UnknownReport(report_id)),
        Found::NotStored => Ok(Answer::NoReport(NoReport::new(report_id))),
        Found::TooLarge => Err(Refused::TooLarge),
        Found::Read(read) => state.form(read, place).await.map(Answer::Form),
    }
}

fn refuse(state: &State, req: &Request, mut res: Res, refused: Refused) -> Outgoing {
    res.set("Cache-Control", "no-store");
    if refused == Refused::Busy {
        state.0.busy.fetch_add(1, Ordering::Relaxed);
        res.set("Retry-After", contract::RETRY_AFTER);
    }
    match crate::wire::to_json(&refused.body()) {
        Ok(body) => route::json_text(req, res, refused.status(), body),
        Err(_) => route::bad_gateway(),
    }
}

#[cfg(test)]
#[path = "delphi_topic_report_tests.rs"]
pub(crate) mod tests;
