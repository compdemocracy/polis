//! Disabled-by-default stored blocs reader. No numerical computation or private atom transfer.
use crate::{
    http::{Outgoing, Request},
    route::{self, App, Res},
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[path = "delphi_blocs_contract.rs"]
mod contract;
#[path = "delphi_blocs_document.rs"]
mod document;
pub const PATH: &str = "/api/v3/delphi/blocs";
use contract::{NoReport, Refused};
use document::Document as Report;
#[path = "delphi_blocs_store.rs"]
mod store;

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
/// Requests that are making a form or waiting to make one. Any other whose
/// form is not kept is answered 503, so those whose form is kept have a place.
pub const MAX_MAKING: usize = MAX_IN_FLIGHT - 1;
/// After making a form the process makes none for this many times as long as
/// it took: over time a tenth of one CPU, while a form takes 222 ms or less...
pub const REST: u32 = 9;
/// ...because it never rests longer than this, so that one form a busy host
/// made slowly does not close the route.
pub const REST_MOST: Duration = Duration::from_secs(2);

/// How long no form is made after one that took `took`.
fn rest(took: Duration) -> Duration {
    took.saturating_mul(REST).min(REST_MOST)
}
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
    /// Captured atom envelopes, keyed by the numbers digest of the job that
    /// published each document. The store must verify that job/atom binding.
    /// Older stored reports may have no atom or no freshness in their atom.
    pub(crate) captures: BTreeMap<String, Vec<u8>>,
}
impl Stored {
    fn bytes(&self) -> usize {
        self.documents.iter().map(Vec::len).sum::<usize>()
            + self.captures.values().map(Vec::len).sum::<usize>()
    }
    fn digest(&self) -> [u8; 32] {
        let mut sha = Sha256::new();
        for bytes in self.documents.iter().chain(self.captures.values()) {
            sha.update((bytes.len() as u64).to_be_bytes());
            sha.update(bytes);
        }
        sha.finalize().into()
    }
}

/// The bounded numbers-family read. Text result families are not published
/// yet; their lists remain empty. Test fixtures exercise text assembly alone.
fn stored(
    c: &mut postgres::Client,
    env: &str,
    zid: i32,
    _state: &State,
    version: Option<&str>,
) -> anyhow::Result<store::Read> {
    #[cfg(test)]
    if let Some(stored) = lock(&_state.0.fixture).clone() {
        return Ok(store::Read::Stored(stored()));
    }
    store::read(c, env, zid, version)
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

/// Raw history rows and all submitted comments, never latest-answer totals.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Activity {
    votes: Option<u64>,
    comments: Option<u64>,
    checked_at_ms: u64,
}

impl Activity {
    fn unavailable() -> Self {
        Self {
            votes: None,
            comments: None,
            checked_at_ms: crate::clock::now_ms() as u64,
        }
    }

    // Keep an actual observation time, never a rounded invented timestamp.
    // Identical counts reuse that observation only within its clock minute.
    fn matches(&self, other: &Self) -> bool {
        self.votes == other.votes
            && self.comments == other.comments
            && self.checked_at_ms / 60_000 == other.checked_at_ms / 60_000
    }
}

/// One statement takes one MVCC snapshot and counts each table once. The
/// conversation indexes bound the scan; this uses only the report read pool.
/// Its statement timeout is capped by the remaining request deadline.
fn activity(c: &mut postgres::Client, zid: i32, deadline: Instant) -> anyhow::Result<Activity> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(
        !remaining.is_zero(),
        crate::db::Unavailable("report deadline".into())
    );
    // One transport deadline covers BEGIN, timeout setup, the count, and
    // COMMIT (or rollback on error). Expiry closes the socket before the pool
    // can reuse it. Clear the deadline after the complete transaction phase.
    c.set_deadline(Some(deadline));
    let result = (|| {
        let mut tx = c.transaction()?;
        let timeout = remaining
            .min(pool_limits().statement_timeout)
            .as_millis()
            .max(1);
        tx.query_one(
            "SELECT set_config('statement_timeout', $1, true)",
            &[&format!("{timeout}ms")],
        )?;
        let row = tx.query_one(
            "SELECT (SELECT count(*) FROM public.votes WHERE zid=$1), \
                (SELECT count(*) FROM public.comments WHERE zid=$1), \
                floor(extract(epoch FROM statement_timestamp()) * 1000)::bigint",
            &[&zid],
        )?;
        let counts = Activity {
            votes: Some(u64::try_from(row.try_get::<_, i64>(0)?)?),
            comments: Some(u64::try_from(row.try_get::<_, i64>(1)?)?),
            checked_at_ms: u64::try_from(row.try_get::<_, i64>(2)?)?,
        };
        tx.commit()?;
        Ok(counts)
    })();
    c.set_deadline(None);
    result
}

// Decode only capture metadata; the immutable numbers schema stays unchanged.
#[derive(serde::Deserialize)]
struct Capture {
    schema: String,
    #[serde(flatten)]
    inputs: CaptureInputs,
}
#[derive(serde::Deserialize)]
struct CaptureInputs {
    read_at_ms: u64,
    freshness: Option<CaptureCounts>,
}
#[derive(serde::Deserialize)]
struct CaptureCounts {
    vote_count: u64,
    comment_count: u64,
    newest_vote_created_ms: Option<u64>,
}

fn freshness(
    report: &Report,
    stored: &Stored,
    current: Option<&Activity>,
) -> Result<contract::Freshness, Refused> {
    let digest = report.digest.clone();
    let baseline = stored
        .captures
        .get(&digest)
        .map(|wire| {
            let capture: Capture = serde_json::from_slice(wire).map_err(|_| Refused::Unreadable)?;
            if capture.schema != "polis-blocs.metadata/1"
                || capture.inputs.read_at_ms != report.source.capture_ms
            {
                return Err(Refused::Unreadable);
            }
            Ok(capture.inputs.freshness)
        })
        .transpose()?
        .flatten();
    // A failed attempt is stamped by the API clock; successful counts carry
    // the database statement time. Neither invents counts for an unknown.
    let checked_at_ms = current.map_or_else(|| crate::clock::now_ms() as u64, |c| c.checked_at_ms);
    let unknown = |reason| {
        Ok(contract::Freshness::Unknown {
            captured_at_ms: report.source.capture_ms,
            checked_at_ms,
            reason,
        })
    };
    let Some(baseline) = baseline else {
        return unknown(contract::UnknownReason::CaptureBoundaryUnavailable);
    };
    // Creation time is provenance, not an event boundary: equal timestamps
    // and transactions committed after capture still count by raw row delta.
    let _ = baseline.newest_vote_created_ms;
    let Some(current) = current else {
        return unknown(contract::UnknownReason::ObservationUnavailable);
    };
    let (Some(votes), Some(comments)) = (current.votes, current.comments) else {
        return unknown(contract::UnknownReason::ObservationUnavailable);
    };
    let (Some(new_votes), Some(new_comments)) = (
        votes.checked_sub(baseline.vote_count),
        comments.checked_sub(baseline.comment_count),
    ) else {
        return unknown(contract::UnknownReason::ObservationIncomparable);
    };
    if current.checked_at_ms < report.source.capture_ms {
        return unknown(contract::UnknownReason::ObservationIncomparable);
    }
    Ok(if new_votes == 0 && new_comments == 0 {
        contract::Freshness::Fresh {
            captured_at_ms: report.source.capture_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes,
            new_comments,
        }
    } else {
        contract::Freshness::Stale {
            captured_at_ms: report.source.capture_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes,
            new_comments,
        }
    })
}

/// What one request read.
struct Read {
    stored: Stored,
    shown: Vec<i32>,
    version: Option<String>,
    activity: Option<Activity>,
}

enum Found {
    UnknownReport,
    NotStored,
    TooLarge,
    Unreadable,
    Read(Box<Read>),
}

fn read(
    c: &mut postgres::Client,
    env: &str,
    report_id: &str,
    state: &State,
    version: Option<String>,
    deadline: Instant,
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
    let stored = match stored(c, env, zid, state, version.as_deref())? {
        store::Read::Stored(stored) => stored,
        store::Read::TooLarge => return Ok(Found::TooLarge),
        store::Read::Unreadable => return Ok(Found::Unreadable),
    };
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
    let needs_activity = stored.captures.iter().any(|(digest, wire)| {
        version.as_ref().is_none_or(|v| v == digest)
            && serde_json::from_slice::<Capture>(wire)
                .is_ok_and(|capture| capture.inputs.freshness.is_some())
    });
    let activity = if needs_activity {
        // Leave room to assemble the already-read report after an optional
        // observation fails. Its one absolute deadline still covers setup,
        // counts, commit and rollback, within the whole request's deadline.
        let observation_deadline = deadline
            .checked_sub(Duration::from_millis(500))
            .unwrap_or(deadline);
        Some(activity(c, zid, observation_deadline).unwrap_or_else(|_| Activity::unavailable()))
    } else {
        None
    };
    Ok(Found::Read(Box::new(Read {
        stored,
        shown,
        version,
        activity,
    })))
}

fn choose(candidates: &[Report]) -> Option<usize> {
    let mut best = None;
    for (i, report) in candidates.iter().enumerate() {
        if best.is_none_or(|b: usize| report.source.capture_ms > candidates[b].source.capture_ms) {
            best = Some(i);
        }
    }
    best
}

/// The bytes of a form, ready to send.
struct Body {
    plain: Vec<u8>,
    gzip: Vec<u8>,
    /// The SHA-256 of `plain`. It says nothing `plain` does not.
    tag: String,
}

/// What was made, kept: a form, or why there is none.
struct Form {
    /// What it was made from: [`Stored::digest`], the document's comments, and
    /// those of them that were not shown. Without a document, no comments.
    stored: [u8; 32],
    version: Option<String>,
    activity: Option<Activity>,
    comments: Vec<i32>,
    held_back: BTreeSet<i32>,
    body: Result<Body, Refused>,
}

impl Form {
    fn bytes(&self) -> usize {
        self.body
            .as_ref()
            .map_or(0, |b| b.plain.len() + b.gzip.len())
    }
}

fn not_shown(comments: &[i32], shown: &[i32]) -> BTreeSet<i32> {
    comments
        .iter()
        .copied()
        .filter(|id| shown.binary_search(id).is_err())
        .collect()
}

fn body(
    report: &Report,
    held_back: &BTreeSet<i32>,
    versions: Vec<contract::Version>,
    freshness: contract::Freshness,
) -> Result<Body, Refused> {
    let version = report.digest.clone();
    let response = contract::ReportResponse {
        report: report.for_reader(held_back),
        version,
        versions,
        freshness,
    };
    let plain = serde_json::to_vec(&response).map_err(|_| Refused::Unreadable)?;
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
    Ok(Body { plain, gzip, tag })
}

fn make(read: &Read, stored: [u8; 32]) -> Form {
    let reports: Result<Vec<Report>, _> = read
        .stored
        .documents
        .iter()
        .map(|bytes| {
            let mut doc = document::decode(bytes)?;
            if let Some(metadata) = read.stored.captures.get(&doc.digest) {
                let meta: serde_json::Value =
                    serde_json::from_slice(metadata).map_err(|_| Refused::Unreadable)?;
                doc.source_created_at = meta["source_created_at"].as_str().map(str::to_owned);
            }
            Ok(doc)
        })
        .collect();
    let result = reports.and_then(|reports| {
        let newest = choose(&reports);
        let chosen = match &read.version {
            None => newest,
            Some(version) => reports.iter().position(|r| &r.digest == version),
        };
        let report = chosen
            .and_then(|i| reports.get(i))
            .ok_or(if read.version.is_some() {
                Refused::UnknownVersion
            } else {
                Refused::Unreadable
            })?;
        let comments: Vec<i32> = report.statements.iter().map(|s| s.id as i32).collect();
        let held_back = not_shown(&comments, &read.shown);
        let mut versions: Vec<_> = reports
            .iter()
            .map(|r| contract::Version {
                numbers_sha256: r.digest.clone(),
                read_at_ms: r.source.capture_ms,
            })
            .collect();
        versions.sort_by_key(|v| std::cmp::Reverse(v.read_at_ms));
        let freshness = freshness(report, &read.stored, read.activity.as_ref())?;
        Ok((
            comments,
            held_back.clone(),
            body(report, &held_back, versions, freshness),
        ))
    });
    let (comments, held_back, body) = match result {
        Ok(value) => value,
        Err(err) => (Vec::new(), BTreeSet::new(), Err(err)),
    };
    Form {
        stored,
        version: read.version.clone(),
        activity: read.activity.clone(),
        comments,
        held_back,
        body,
    }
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
    /// [`MAX_MAKING`].
    making: Arc<Semaphore>,
    /// Held while a form is made. When the next may be.
    maker: Arc<tokio::sync::Mutex<Option<Instant>>>,
    /// Least recently used first.
    forms: Mutex<VecDeque<Arc<Form>>>,
    /// What a test says is stored.
    #[cfg(test)]
    fixture: Mutex<Option<Arc<dyn Fn() -> Stored + Send + Sync>>>,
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
            making: Arc::new(Semaphore::new(MAX_MAKING)),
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
    pub(crate) fn with_budget(maker: Arc<tokio::sync::Mutex<Option<Instant>>>) -> Self {
        let mut state = Self::default();
        if let Some(inner) = Arc::get_mut(&mut state.0) {
            inner.maker = maker;
        }
        state
    }

    fn admit(&self) -> Option<Place> {
        self.0.places.clone().try_acquire_owned().ok().map(Arc::new)
    }

    /// The kept form of what was read, if it still is that form: the same
    /// stored bytes, and the same of its comments not shown.
    fn kept(
        &self,
        stored: &[u8; 32],
        shown: &[i32],
        version: Option<&str>,
        activity: Option<&Activity>,
    ) -> Option<Arc<Form>> {
        let mut forms = lock(&self.0.forms);
        let at = forms.iter().position(|f| {
            f.stored == *stored
                && match (f.activity.as_ref(), activity) {
                    (Some(previous), Some(current)) => previous.matches(current),
                    (None, None) => true,
                    _ => false,
                }
                && f.version.as_deref() == version
                && f.held_back == not_shown(&f.comments, shown)
        })?;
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
        if let Some(form) = self.kept(
            &stored,
            &read.shown,
            read.version.as_deref(),
            read.activity.as_ref(),
        ) {
            return Ok(form);
        }
        let Ok(making) = self.0.making.clone().try_acquire_owned() else {
            return Err(Refused::Busy);
        };
        let mut maker = self.0.maker.clone().lock_owned().await;
        // Another request may have made it meanwhile.
        if let Some(form) = self.kept(
            &stored,
            &read.shown,
            read.version.as_deref(),
            read.activity.as_ref(),
        ) {
            return Ok(form);
        }
        if let Some(next) = *maker {
            tokio::time::sleep_until(next.into()).await;
        }
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _held = (place, making);
            let started = Instant::now();
            // Were the making to end any other way, the rest still follows it.
            *maker = Some(started + REST_MOST);
            let form = make(&read, stored);
            state.0.made.fetch_add(1, Ordering::Relaxed);
            let form = Arc::new(form);
            state.keep(form.clone());
            *maker = Some(Instant::now() + rest(started.elapsed()));
            form
        })
        .await
        .map_err(|_| Refused::Busy)
    }
}

/// The report capability and optional immutable numbers digest.
pub struct Query {
    report_id: Option<String>,
    version: Option<String>,
}

/// The report asked for. `None`
/// hands the request back to Node, whose answer for this path is 404: another
/// method or path, a body, or a query this route does not read.
pub fn parse(app: &App, req: &Request) -> Option<Query> {
    if app.delphi_blocs_db.is_none()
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
    let mut version = None;
    for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
        if k == "version" {
            if version.is_some()
                || v.len() != 64
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
            version = Some(v.into_owned());
            continue;
        }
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
    Some(Query {
        report_id: report_id.filter(|id| !id.is_empty()),
        version,
    })
}

enum Answer {
    NoReport(NoReport),
    Form(Arc<Form>),
}

pub async fn handle(app: &App, req: &Request, res: Res) -> Outgoing {
    let deadline = Instant::now() + DEADLINE;
    let (Some(report_id), Some(pool)) = (parse(app, req), &app.delphi_blocs_db) else {
        return route::bad_gateway();
    };
    let state = &app.delphi_blocs;
    let Some(place) = state.admit() else {
        return refuse(state, req, res, Refused::Busy);
    };
    let env = app.delphi_blocs_env.clone();
    let answer = answer(state, pool, env, report_id, place.clone(), deadline);
    match tokio::time::timeout_at(deadline.into(), answer)
        .await
        .unwrap_or(Err(Refused::Busy))
    {
        Err(refused) => refuse(state, req, res, refused),
        Ok(Answer::NoReport(body)) => match crate::wire::to_json(&body) {
            Ok(body) => route::json_text(req, res, 200, body),
            Err(_) => route::bad_gateway(),
        },
        Ok(Answer::Form(form)) => {
            let body = match &form.body {
                Ok(body) => body,
                Err(refused) => return refuse(state, req, res, refused.clone()),
            };
            let gzip = route::negotiate_gzip(req);
            let held = crate::delphi_topic_map::client_tags(req)
                .iter()
                .any(|tag| tag == "*" || *tag == body.tag);
            let bytes = if held {
                state.0.not_modified.fetch_add(1, Ordering::Relaxed);
                None
            } else {
                state.0.sent.fetch_add(1, Ordering::Relaxed);
                // The places bound the bytes still on their way to clients.
                crate::http::hold_until_written(place);
                Some(if gzip {
                    body.gzip.clone()
                } else {
                    body.plain.clone()
                })
            };
            let etag = format!("W/\"{}\"", body.tag);
            route::stored_json(req, res, bytes, gzip, &etag, false)
        }
    }
}

async fn answer(
    state: &State,
    pool: &Arc<crate::db::Pool>,
    env: String,
    query: Query,
    place: Place,
    deadline: Instant,
) -> Result<Answer, Refused> {
    let report_id = query.report_id.ok_or(Refused::MissingReport)?;
    let requested_version = query.version.is_some();
    let (asked, reading, held) = (report_id.clone(), state.clone(), place.clone());
    let found = pool
        .with(move |c| {
            let _place = held;
            c.set_deadline(Some(deadline));
            let result = crate::delphi_topic_map::classified(read(
                c,
                &env,
                &asked,
                &reading,
                query.version,
                deadline,
            ));
            c.set_deadline(None);
            result
        })
        .await
        // No connection, or the database slower than its limits.
        .map_err(|_| Refused::Busy)?
        // A statement this login may not run, or a value that does not read.
        .map_err(|_| Refused::Unreadable)?;
    match found {
        Found::UnknownReport => Err(Refused::UnknownReport(report_id)),
        Found::NotStored if requested_version => Err(Refused::UnknownVersion),
        Found::NotStored => Ok(Answer::NoReport(NoReport::new(report_id))),
        Found::TooLarge => Err(Refused::TooLarge),
        Found::Unreadable => Err(Refused::Unreadable),
        Found::Read(read) => state.form(*read, place).await.map(Answer::Form),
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
#[path = "delphi_blocs_tests.rs"]
pub(crate) mod tests;
