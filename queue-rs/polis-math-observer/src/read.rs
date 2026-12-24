//! One sample: everything the pair is made of, read in one
//! `REPEATABLE READ READ ONLY` transaction that ends before this returns
//! (the module's notes in `lib.rs`).
use crate::pair::{self, CaptureRecord, Chain, Proven, Records, Run};
use crate::votes::{self, VotesFailure};
use crate::{Identity, Reason, Refusal, Settings};
use polis_math_outputs::moderation::CommentRow;
use polis_pca_kmeans::Tid;
use polis_pca_kmeans::state::read_pca;
use polis_queue_adapter::jobs::math::MathKind;
use polis_queue_adapter::jobs::math::admission::Manifest;
use polis_queue_adapter::jobs::math::due::chain_key;
use polis_queue_adapter::jobs::math::steps::RunRecord;
use polis_queue_adapter::jobs::math::store::{self, ChainKey, ResultRow};
use polis_queue_adapter::math::capture::{CaptureError, DEFAULT_PROJECTION_LIMIT, read_capture_in};
use polis_queue_adapter::math::votes::{VOTES_SCHEMA, VotesIdentity, VotesRead};
use postgres::{Client, IsolationLevel, Transaction};
use std::time::Instant;
use uuid::Uuid;

/// Everything one pair is made of.
pub struct Read {
    pub identity: Identity,
    /// The three results and the manifest, as [`pair::prove`] returned them.
    pub pair: Proven,
    /// Python's whole document, as the column gives it back as text.
    pub python: String,
    /// `json` or `jsonb`: how the column keeps the document (a `jsonb`
    /// column keeps no negative zero, so identity is then out of reach).
    pub column: String,
    /// The comments' moderation rows of the same moment.
    pub comments: Vec<CommentRow>,
    pub votes: VotesRead,
}

/// A refused sample: the update, when it got that far, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub identity: Option<Identity>,
    pub refusal: Refusal,
}

/// The active chains' keys, the PCA's first.
pub const ACTIVE_ROOT_SQL: &str = "SELECT root_job_id FROM public.math_job_chains \
     WHERE env=$1 AND zid=$2 AND kind=$3 AND chain_key=$4 AND state='active'";

/// Python's document and its size with the comments' rows, in one
/// statement: the document leaves the database only within the bound.
/// `$1` the conversation, `$2` the label, `$3` the bound in bytes.
pub const DOCUMENT_SQL: &str = "\
SELECT m.math_tick, d.bytes, pg_typeof(m.data)::text AS column_type, c.n AS comments, \
       CASE WHEN d.bytes + 16 * c.n <= $3::bigint THEN d.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT m.data::text AS doc, octet_length(m.data::text)::bigint AS bytes OFFSET 0) d \
CROSS JOIN LATERAL (SELECT count(*)::bigint AS n FROM public.comments WHERE zid = $1::integer) c \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

/// The comments' moderation rows: the columns the math login may read.
pub const COMMENTS_SQL: &str =
    "SELECT tid, mod, is_meta FROM public.comments WHERE zid = $1::integer ORDER BY tid";

fn of_database(e: &postgres::Error) -> Refusal {
    match e.code().map(postgres::error::SqlState::code) {
        // query_canceled (statement_timeout), lock_not_available
        // (lock_timeout), idle_in_transaction_session_timeout.
        Some("57014" | "55P03" | "25P03") => Refusal::of(Reason::ReadTimeout),
        _ => Refusal::of(Reason::ReadFailed),
    }
}

fn of_anyhow(e: &anyhow::Error) -> Refusal {
    e.downcast_ref::<postgres::Error>()
        .map_or(Refusal::of(Reason::ReadFailed), of_database)
}

struct Sampling<'a, 'b> {
    tx: &'a mut Transaction<'b>,
    settings: &'a Settings,
    zid: i32,
    began: Instant,
}

impl Sampling<'_, '_> {
    /// Whether the read is still inside its limit: asked before each
    /// statement and after it, so a statement that ends past the limit
    /// refuses the sample as one that would start past it does.
    fn in_time(&self) -> Result<(), Refusal> {
        if self.began.elapsed() > self.settings.timeouts.read {
            return Err(Refusal::at(Reason::ReadTimeout, "read_deadline"));
        }
        Ok(())
    }

    fn active_root(&mut self, kind: MathKind, key: &ChainKey) -> Result<Option<Uuid>, Refusal> {
        self.in_time()?;
        let row = self
            .tx
            .query_opt(
                ACTIVE_ROOT_SQL,
                &[&self.settings.env, &self.zid, &kind.name(), &key.as_str()],
            )
            .map_err(|e| of_database(&e))?;
        self.in_time()?;
        row.map(|r| r.try_get(0))
            .transpose()
            .map_err(|e| of_database(&e))
    }

    fn result(&mut self, job: Uuid, field: &'static str) -> Result<ResultRow, Refusal> {
        self.in_time()?;
        let row = store::result(self.tx, &self.settings.env, job).map_err(|e| of_anyhow(&e))?;
        self.in_time()?;
        row.ok_or(Refusal::at(Reason::ResultRemoved, field))
    }

    fn input(&mut self, digest: &str, field: &'static str) -> Result<Vec<u8>, Refusal> {
        self.in_time()?;
        let bytes = store::input(self.tx, &self.settings.env, self.zid, digest)
            .map_err(|e| of_anyhow(&e))?;
        self.in_time()?;
        bytes.ok_or(Refusal::at(Reason::ResultRemoved, field))
    }

    /// A run as stored: the result, the run record it names and the
    /// manifest that record names, each read (a refusal of the database
    /// ends the sample; one of the stored data is kept for the proof).
    fn run(
        &mut self,
        result: ResultRow,
        record_field: &'static str,
        manifest_field: &'static str,
    ) -> Result<Run, Refusal> {
        let record = match result.input_digest.clone() {
            None => Err(Refusal::at(Reason::DigestMismatch, record_field)),
            Some(digest) => kept(self.input(&digest, record_field))?.and_then(|bytes| {
                RunRecord::parse(&bytes).ok_or(Refusal::at(Reason::DigestMismatch, record_field))
            }),
        };
        let manifest = match &record {
            Err(e) => Err(*e),
            Ok(run) => kept(self.input(&run.manifest_sha256, manifest_field))?.and_then(|bytes| {
                Manifest::parse(&bytes)
                    .map_err(|_| Refusal::at(Reason::DigestMismatch, manifest_field))
            }),
        };
        Ok(Run {
            result,
            record,
            manifest,
        })
    }

    /// The run of the result a reference names, by its job.
    fn named_run(
        &mut self,
        job: &str,
        result_field: &'static str,
        record_field: &'static str,
        manifest_field: &'static str,
    ) -> Result<Result<Run, Refusal>, Refusal> {
        let Ok(job) = Uuid::parse_str(job) else {
            return Ok(Err(Refusal::at(Reason::DigestMismatch, result_field)));
        };
        match kept(self.result(job, result_field))? {
            Err(e) => Ok(Err(e)),
            Ok(row) => self.run(row, record_field, manifest_field).map(Ok),
        }
    }
}

/// A refusal of the stored data is kept for the proof to reach in its own
/// order; one of the database or the read's limit ends the sample at once.
fn kept<T>(got: Result<T, Refusal>) -> Result<Result<T, Refusal>, Refusal> {
    match got {
        Err(e) if e.reason.transient() => Err(e),
        other => Ok(other),
    }
}

/// Whether a read's identity is the one a run recorded.
pub fn same_votes(
    recorded: &polis_queue_adapter::jobs::math::steps::VotesRef,
    read: &VotesIdentity,
) -> bool {
    recorded.schema == VOTES_SCHEMA
        && recorded.t == read.t
        && recorded.storage_agree == read.storage_agree
        && recorded.rows == read.rows
        && recorded.exact_duplicates == read.exact_duplicates
        && recorded.sha256 == read.sha256
}

/// One sample of conversation `zid` on `client`: one read-only
/// transaction, ended (committed, or rolled back by dropping it) before
/// this returns. The caller closes the connection before it computes.
pub fn sample(client: &mut Client, settings: &Settings, zid: i32) -> Result<Read, Box<Refused>> {
    let mut identity = None;
    let got = sample_into(client, settings, zid, &mut identity);
    got.map_err(|refusal| Box::new(Refused { identity, refusal }))
}

fn sample_into(
    client: &mut Client,
    settings: &Settings,
    zid: i32,
    identity: &mut Option<Identity>,
) -> Result<Read, Refusal> {
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .map_err(|e| of_database(&e))?;
    tx.batch_execute(&settings.timeouts.sql())
        .map_err(|e| of_database(&e))?;
    let mut s = Sampling {
        tx: &mut tx,
        settings,
        zid,
        began: Instant::now(),
    };
    let label = settings.math_env.as_str();

    // The active chains, each under the root of the one above it.
    let pca_key = chain_key(zid, label, MathKind::Pca, None);
    let pca_root = s
        .active_root(MathKind::Pca, &pca_key)?
        .ok_or(Refusal::at(Reason::NoActiveChain, "math_pca"))?;
    let kmeans_key = chain_key(zid, label, MathKind::Kmeans, Some(pca_root));
    let kmeans_root = s
        .active_root(MathKind::Kmeans, &kmeans_key)?
        .ok_or(Refusal::at(Reason::NoActiveChain, "math_kmeans"))?;
    let repness_key = chain_key(zid, label, MathKind::Repness, Some(kmeans_root));
    let repness_root = s
        .active_root(MathKind::Repness, &repness_key)?
        .ok_or(Refusal::at(Reason::NoActiveChain, "math_repness"))?;

    // The newest representativeness result, by the daemon's index.
    s.in_time()?;
    let job = store::newest_result(s.tx, &settings.env, &repness_key)
        .map_err(|e| of_anyhow(&e))?
        .ok_or(Refusal::of(Reason::NoResult))?;
    s.in_time()?;
    let repness = s.result(job, "math_repness")?;
    let tick = repness.order_key;
    *identity = Some(Identity {
        env: settings.env.clone(),
        job_id: job,
        chain_root: repness_root,
        math_tick: tick,
        t: None,
    });

    // Its own references, and nothing chosen independently: the result's
    // run record and the manifest that names, the k-means result the
    // manifest names and its run, the PCA result the k-means run folded its
    // votes in and its run, and the capture the manifest names, now. Each
    // is only read here; every relation among them is proven by
    // `pair::prove` before anything is judged.
    let repness = s.run(repness, "repness_run_record", "manifest")?;
    if let (Ok(m), Some(id)) = (&repness.manifest, identity.as_mut()) {
        id.t = Some(m.capture.t);
    }
    let kmeans = match repness.manifest.as_ref().map(|m| m.upstream.clone()) {
        Err(e) => Err(*e),
        Ok(None) => Err(Refusal::at(Reason::DigestMismatch, "manifest")),
        Ok(Some(up)) => s.named_run(
            &up.job_id,
            "math_kmeans",
            "kmeans_run_record",
            "kmeans_manifest",
        )?,
    };
    let pca = match &kmeans {
        Err(e) => Err(*e),
        Ok(k) => match k.record.as_ref().map(|r| r.folded_in.clone()) {
            Err(e) => Err(*e),
            Ok(None) => Err(Refusal::at(Reason::DigestMismatch, "kmeans_run_record")),
            Ok(Some(f)) => s.named_run(&f.job_id, "math_pca", "pca_run_record", "pca_manifest")?,
        },
    };
    let capture = match repness.manifest.as_ref().map(|m| m.capture.sha256.clone()) {
        Err(e) => Err(*e),
        Ok(sha256) => capture_now(&mut s, &sha256, tick)?,
    };
    let pair = pair::prove(Records {
        zid,
        math_env: label.to_owned(),
        pca_chain: Chain {
            root: pca_root,
            key: pca_key,
        },
        kmeans_chain: Chain {
            root: kmeans_root,
            key: kmeans_key,
        },
        repness_chain: Chain {
            root: repness_root,
            key: repness_key,
        },
        repness,
        kmeans,
        pca,
        capture,
    })?;

    // Python's whole document and the moderation rows, within the bound.
    s.in_time()?;
    let row =
        s.tx.query_opt(
            DOCUMENT_SQL,
            &[&zid, &label, &settings.bounds.document_bytes],
        )
        .map_err(|e| of_database(&e))?
        .ok_or(Refusal::of(Reason::PythonAbsent))?;
    s.in_time()?;
    let get = |e: postgres::Error| of_database(&e);
    let doc_tick: i64 = row.try_get(0).map_err(get)?;
    if doc_tick != pair.tick() {
        return Err(moved(doc_tick, pair.tick()));
    }
    let column: String = row.try_get(2).map_err(get)?;
    let python: String = row
        .try_get::<_, Option<String>>(4)
        .map_err(get)?
        .ok_or(Refusal::at(Reason::OverBound, "document"))?;
    s.in_time()?;
    let comments =
        s.tx.query(COMMENTS_SQL, &[&zid])
            .map_err(|e| of_database(&e))?
            .iter()
            .map(|r| {
                Ok(CommentRow {
                    tid: Tid(r.try_get(0)?),
                    moderation: r.try_get::<_, Option<i32>>(1)?.unwrap_or(0),
                    is_meta: r.try_get::<_, Option<bool>>(2)?.unwrap_or(false),
                    modified: None,
                })
            })
            .collect::<Result<Vec<_>, postgres::Error>>()
            .map_err(|e| of_database(&e))?;
    s.in_time()?;

    // The cells' bound, before any vote is read.
    let order = read_pca(&pair.pca().output)
        .map_err(|_| Refusal::at(Reason::ResultUnreadable, "math_pca"))?;
    if order
        .order
        .rows
        .len()
        .saturating_mul(order.order.cols.len())
        > settings.bounds.cells
    {
        return Err(Refusal::at(Reason::OverBound, "cells"));
    }

    // The votes up to T, the run's own.
    s.in_time()?;
    let deadline = s.began + settings.timeouts.read;
    let votes = match votes::read_in(s.tx, zid, pair.t(), settings.bounds.votes, deadline) {
        Ok(votes) => votes,
        Err(VotesFailure::TooMany) => return Err(Refusal::at(Reason::OverBound, "votes")),
        Err(VotesFailure::Undecodable) => return Err(Refusal::of(Reason::VotesUnreadable)),
        Err(VotesFailure::Deadline) => {
            return Err(Refusal::at(Reason::ReadTimeout, "read_deadline"));
        }
        Err(VotesFailure::Database(e)) => return Err(of_database(&e)),
    };
    if votes.identity.storage_agree != pair.storage_agree() {
        return Err(Refusal::at(Reason::Inputs, "vote_sign"));
    }
    if !same_votes(pair.votes(), &votes.identity) {
        return Err(Refusal::of(Reason::VotesMoved));
    }
    // The read is accepted only inside its limit, the commit included: a
    // read that ends past it is refused, whatever it read.
    s.in_time()?;
    let began = s.began;
    let identity = identity.clone().ok_or(Refusal::of(Reason::ReadFailed))?;
    tx.commit().map_err(|e| of_database(&e))?;
    if began.elapsed() > settings.timeouts.read {
        return Err(Refusal::at(Reason::ReadTimeout, "read_deadline"));
    }
    Ok(Read {
        identity,
        pair,
        python,
        column,
        comments,
        votes,
    })
}

/// The capture the manifest names, still stored, and Python's row now in
/// this snapshot, as a record for the proof.
fn capture_now(
    s: &mut Sampling<'_, '_>,
    sha256: &str,
    tick: i64,
) -> Result<Result<CaptureRecord, Refusal>, Refusal> {
    if let Err(e) = kept(s.input(sha256, "capture"))? {
        return Ok(Err(e));
    }
    s.in_time()?;
    let now = match read_capture_in(s.tx, s.zid, &s.settings.math_env, DEFAULT_PROJECTION_LIMIT) {
        Ok(capture) => capture,
        Err(CaptureError::Absent | CaptureError::Uncommitted { .. }) => {
            return Ok(Err(Refusal::of(Reason::PythonAbsent)));
        }
        Err(CaptureError::TooLarge { math_tick, .. }) if math_tick != tick => {
            return Ok(Err(moved(math_tick, tick)));
        }
        Err(CaptureError::TooLarge { .. }) => {
            return Ok(Err(Refusal::at(Reason::OverBound, "capture")));
        }
        Err(CaptureError::Database(e)) => return Err(of_database(&e)),
        Err(_) => return Ok(Err(Refusal::of(Reason::PythonUnreadable))),
    };
    s.in_time()?;
    Ok(Ok(CaptureRecord {
        zid: now.zid(),
        math_env: now.math_env().to_owned(),
        math_tick: now.math_tick(),
        t: now.t(),
        sha256: now.digest(),
    }))
}

fn moved(python_tick: i64, tick: i64) -> Refusal {
    Refusal::at(
        Reason::PythonMoved,
        if python_tick > tick {
            "ahead"
        } else {
            "behind"
        },
    )
}
