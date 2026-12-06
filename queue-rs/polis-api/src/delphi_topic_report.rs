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
//! 2. The newest complete numbers are chosen by capture time ([`choose`]),
//!    with only their matching texts. A version query selects a saved digest.
//!    The answer is never put together from two documents.
//! 3. The comments participants are not shown now go out of it. If any captured
//!    comment is hidden, all generated prose is suppressed: citations cannot
//!    establish that uncited words are independent of removed evidence. Nothing
//!    is worked out again.
//!
//! **Where it is stored** is [`store`]: published numbers in the result store,
//! paired with their producing job's immutable input atom.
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
//! [`REST`] times as long as it took. What was made is kept ([`FORMS_KEPT`]),
//! a refusal too, so it is made once until something it is made from changes.
//! A place is left for what is already kept ([`MAX_MAKING`]). What the route
//! does share with the other routes is the CPU and the database server.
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

// Both workspaces compile the same contract modules.
#[allow(dead_code)]
#[path = "../../polis-contracts/src/delphi_topic_report.rs"]
pub(crate) mod contract;
#[allow(dead_code)]
#[path = "../../polis-contracts/src/topic_report/mod.rs"]
pub(crate) mod document;
pub use contract::PATH;
use contract::{NoReport, Refused};
use document::{GroupsText, Invalid, Made, Narrative, Report, Statement, TextName, Texts};

#[path = "delphi_topic_report_store.rs"]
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
        self.parts()
            .into_iter()
            .flatten()
            .map(Vec::len)
            .sum::<usize>()
            + self
                .captures
                .iter()
                .map(|(key, value)| key.len() + value.len())
                .sum::<usize>()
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
        for (key, value) in &self.captures {
            sha.update((key.len() as u64).to_be_bytes());
            sha.update(key);
            sha.update((value.len() as u64).to_be_bytes());
            sha.update(value);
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
    let digest = report.numbers_sha256().map_err(|_| Refused::Unreadable)?;
    let baseline = stored
        .captures
        .get(&digest)
        .map(|wire| {
            let capture: Capture = serde_json::from_slice(wire).map_err(|_| Refused::Unreadable)?;
            if capture.schema != "polis-topic-report.inputs/1"
                || capture.inputs.read_at_ms != report.read_at_ms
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
            captured_at_ms: report.read_at_ms,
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
    if current.checked_at_ms < report.read_at_ms {
        return unknown(contract::UnknownReason::ObservationIncomparable);
    }
    Ok(if new_votes == 0 && new_comments == 0 {
        contract::Freshness::Fresh {
            captured_at_ms: report.read_at_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes,
            new_comments,
        }
    } else {
        contract::Freshness::Stale {
            captured_at_ms: report.read_at_ms,
            checked_at_ms: current.checked_at_ms,
            new_votes,
            new_comments,
        }
    })
}

/// What one request read.
struct Read {
    zid: i32,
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
        zid,
        stored,
        shown,
        version,
        activity,
    })))
}

/// One document with its texts, before any comment is taken out.
pub(crate) struct Candidate {
    pub(crate) report: Report,
}

/// Something stored that does not hold and so is not in the answer, for the
/// log. It names jobs, topics and comment ids and never a comment's or a
/// text's words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LeftOut {
    pub(crate) what: String,
    /// The job that made the text, and the document it names.
    pub(crate) job: Option<String>,
    pub(crate) document: Option<String>,
    pub(crate) why: String,
}

impl LeftOut {
    fn text(what: String, made: &Made, why: &str) -> Self {
        Self {
            what,
            job: Some(made.job_id.clone()),
            document: Some(made.numbers_sha256.clone()),
            why: why.to_owned(),
        }
    }
}

/// A stored text of any kind.
trait Text: serde::de::DeserializeOwned + Clone + PartialEq {
    fn made(&self) -> &Made;
    fn name(&self) -> String;
}

impl Text for GroupsText {
    fn made(&self) -> &Made {
        &self.made
    }
    fn name(&self) -> String {
        "how the groups differ".into()
    }
}

impl Text for Narrative {
    fn made(&self) -> &Made {
        &self.made
    }
    fn name(&self) -> String {
        format!("narrative {}", self.topic)
    }
}

impl Text for Statement {
    fn made(&self) -> &Made {
        &self.made
    }
    fn name(&self) -> String {
        format!("statement {}", self.topic)
    }
}

/// The texts of `list` that read as their type. One that does not is left out.
fn parse_texts<T: Text>(list: &[Vec<u8>], what: &str, left_out: &mut Vec<LeftOut>) -> Vec<T> {
    list.iter()
        .filter_map(|bytes| match serde_json::from_slice(bytes) {
            Ok(text) => Some(text),
            // Not serde's own words: they can quote the text.
            Err(_) => {
                left_out.push(LeftOut {
                    what: what.to_owned(),
                    job: None,
                    document: None,
                    why: "it does not read as its type".into(),
                });
                None
            }
        })
        .collect()
}

fn of<T: Text>(texts: &[T], sha: &str) -> Vec<T> {
    texts
        .iter()
        .filter(|t| t.made().numbers_sha256 == sha)
        .cloned()
        .collect()
}

/// Which of `offered` (of one document, newest first) do not hold, when `holds`
/// are the ones that are in it and `not_in` says why each other one is not, in
/// the same order. One older than the text that is in its place is not in, and
/// nothing is wrong with it.
fn refused<T: Text>(offered: &[T], holds: &[&T], not_in: &[Invalid]) -> Vec<LeftOut> {
    let mut not_in = not_in.iter();
    let mut filled: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for text in offered {
        let name = text.name();
        if !filled.contains(&name) && holds.contains(&text) {
            filled.insert(name);
        } else if let Some(why) = not_in.next()
            && !filled.contains(&name)
        {
            out.push(LeftOut::text(name, text.made(), &why.0));
        }
    }
    out
}

/// The document with the texts of it that hold, and those that do not.
fn with_texts(
    report: &Report,
    groups: &[GroupsText],
    narratives: Vec<Narrative>,
    statements: Vec<Statement>,
) -> Result<(Report, Vec<LeftOut>), Invalid> {
    let mut left_out = Vec::new();
    let mut texts = Texts::default();
    // There is one place for how the groups differ: the first that holds.
    for text in groups {
        let (_, not_in) = report.with_texts_that_hold(Texts {
            how_groups_differ: Some(text.clone()),
            ..Texts::default()
        })?;
        match not_in.first() {
            None => {
                texts.how_groups_differ = Some(text.clone());
                break;
            }
            Some(not_in) => left_out.push(LeftOut::text(text.name(), &text.made, &not_in.why.0)),
        }
    }
    texts.narratives = narratives.clone();
    texts.statements = statements.clone();
    let (report, not_in) = report.with_texts_that_hold(texts)?;
    let why = |narrative: bool| -> Vec<Invalid> {
        not_in
            .iter()
            .filter(|t| matches!(t.text, TextName::Narrative(_)) == narrative)
            .map(|t| t.why.clone())
            .collect()
    };
    let topics = &report.topics;
    let holds: Vec<&Narrative> = topics.iter().filter_map(|t| t.narrative.as_ref()).collect();
    left_out.extend(refused(&narratives, &holds, &why(true)));
    let holds: Vec<&Statement> = topics.iter().filter_map(|t| t.statement.as_ref()).collect();
    left_out.extend(refused(&statements, &holds, &why(false)));
    Ok((report, left_out))
}

/// Each stored document that is whole, with the texts that name it and hold,
/// newest first; and what does not hold.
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
    let mut documents = BTreeSet::new();
    for (i, bytes) in stored.documents.iter().enumerate() {
        let mut sha = None;
        let built = serde_json::from_slice::<Report>(bytes)
            .map_err(|_| Invalid("it does not read as a report".into()))
            .and_then(|report| {
                let digest = sha.insert(report.numbers_sha256()?);
                report.check()?;
                with_texts(
                    &report,
                    &of(&groups, digest),
                    of(&narratives, digest),
                    of(&statements, digest),
                )
            });
        match built {
            Ok((report, refused)) => {
                left_out.extend(refused);
                candidates.push(Candidate::of(report));
            }
            Err(why) => left_out.push(LeftOut {
                what: format!("document {} of {}", i + 1, stored.documents.len()),
                job: None,
                document: sha.clone(),
                why: why.0,
            }),
        }
        documents.extend(sha);
    }
    let mut unknown = |name: String, made: &Made| {
        if !documents.contains(&made.numbers_sha256) {
            let why = "the document it was written from is not among those read";
            left_out.push(LeftOut::text(name, made, why));
        }
    };
    groups.iter().for_each(|t| unknown(t.name(), &t.made));
    narratives.iter().for_each(|t| unknown(t.name(), &t.made));
    statements.iter().for_each(|t| unknown(t.name(), &t.made));
    (candidates, left_out)
}

impl Candidate {
    fn of(report: Report) -> Self {
        Self { report }
    }
}

/// The newest complete capture wins even if its text has not been written.
/// Stored order breaks equal capture-time ties; completion order cannot move
/// the default backwards to an older capture.
pub(crate) fn choose(candidates: &[Candidate]) -> Option<usize> {
    let mut best: Option<usize> = None;
    for (i, candidate) in candidates.iter().enumerate() {
        if best.is_none_or(|b| candidate.report.read_at_ms > candidates[b].report.read_at_ms) {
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
    let version = report.numbers_sha256().map_err(|_| Refused::Unreadable)?;
    // Citation validation cannot prove that uncited prose or paragraph titles
    // are independent of removed evidence. Suppress all generated prose from
    // this capture if any of its comments is now hidden; keep its numbers.
    let readable = if report.comments.iter().any(|c| held_back.contains(&c.id)) {
        report.without_texts()
    } else {
        report.clone()
    };
    let response = contract::ReportResponse {
        report: readable.for_reader(held_back),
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

/// What [`make`] says of its work.
struct Making {
    left_out: Vec<LeftOut>,
    /// Whether a newer document than the one chosen is whole.
    older: bool,
}

/// The form of what was read, made from nothing but that.
fn make(read: &Read, stored: [u8; 32]) -> (Form, Making) {
    let (candidates, left_out) = assemble(&read.stored);
    let mut versions: Vec<contract::Version> = candidates
        .iter()
        .filter_map(|c| {
            c.report
                .numbers_sha256()
                .ok()
                .map(|numbers_sha256| contract::Version {
                    numbers_sha256,
                    read_at_ms: c.report.read_at_ms,
                })
        })
        .collect();
    versions.sort_by_key(|v| std::cmp::Reverse(v.read_at_ms));
    let mut listed = BTreeSet::new();
    versions.retain(|v| listed.insert(v.numbers_sha256.clone()));
    let newest = choose(&candidates);
    let chosen = match &read.version {
        None => newest,
        Some(version) => candidates
            .iter()
            .position(|c| c.report.numbers_sha256().is_ok_and(|sha| sha == *version)),
    };
    let report = chosen.and_then(|i| candidates.get(i)).map(|c| &c.report);
    let comments: Vec<i32> = report
        .map(|r| r.comments.iter().map(|c| c.id).collect())
        .unwrap_or_default();
    let held_back = not_shown(&comments, &read.shown);
    let form = Form {
        stored,
        version: read.version.clone(),
        activity: read.activity.clone(),
        body: report
            .ok_or(if read.version.is_some() {
                Refused::UnknownVersion
            } else {
                Refused::Unreadable
            })
            .and_then(|report| {
                let freshness = freshness(report, &read.stored, read.activity.as_ref())?;
                body(report, &held_back, versions, freshness)
            }),
        comments,
        held_back,
    };
    let older = chosen.is_some() && chosen != newest;
    (form, Making { left_out, older })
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
    made_of_older: AtomicU64,
    left_out: AtomicU64,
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
            made_of_older: AtomicU64::new(0),
            left_out: AtomicU64::new(0),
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
    pub(crate) fn assembly_budget(&self) -> Arc<tokio::sync::Mutex<Option<Instant>>> {
        self.0.maker.clone()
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
            // Forms made of another document than the newest whole one.
            ("madeOfOlder", &self.0.made_of_older),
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
            let (form, making) = make(&read, stored);
            let count = |counter: &AtomicU64| counter.fetch_add(1, Ordering::Relaxed);
            count(&state.0.made);
            if making.older {
                count(&state.0.made_of_older);
            }
            for text in &making.left_out {
                count(&state.0.left_out);
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "event": "delphi_topic_report_left_out",
                        "zid": read.zid,
                        "what": text.what,
                        "job_id": text.job,
                        "document": text.document,
                        "why": text.why,
                    })
                );
            }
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
    let (Some(report_id), Some(pool)) = (parse(app, req), &app.delphi_topic_report_db) else {
        return route::bad_gateway();
    };
    let state = &app.delphi_topic_report;
    let Some(place) = state.admit() else {
        return refuse(state, req, res, Refused::Busy);
    };
    let env = app.delphi_topic_report_env.clone();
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
#[path = "delphi_topic_report_tests.rs"]
pub(crate) mod tests;
