//! One sample: everything the pair is made of, read in one
//! `REPEATABLE READ READ ONLY` transaction that ends before this returns
//! (the module's notes in `lib.rs`).
use crate::votes::{self, VotesFailure};
use crate::{Identity, Reason, Refusal, Settings};
use polis_math_outputs::moderation::CommentRow;
use polis_pca_kmeans::Tid;
use polis_pca_kmeans::state::read_pca;
use polis_queue_adapter::jobs::math::MathKind;
use polis_queue_adapter::jobs::math::admission::{JobRef, Manifest};
use polis_queue_adapter::jobs::math::due::chain_key;
use polis_queue_adapter::jobs::math::steps::{ResultRef, RunRecord};
use polis_queue_adapter::jobs::math::store::{self, ChainKey, ResultRow};
use polis_queue_adapter::math::capture::{CaptureError, DEFAULT_PROJECTION_LIMIT, read_capture_in};
use polis_queue_adapter::math::votes::{VOTES_SCHEMA, VotesIdentity, VotesRead};
use postgres::{Client, IsolationLevel, Transaction};
use std::time::Instant;
use uuid::Uuid;

/// Everything one pair is made of.
pub struct Read {
    pub identity: Identity,
    pub manifest: Manifest,
    pub pca: ResultRow,
    pub kmeans: ResultRow,
    pub repness: ResultRow,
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

    /// The run record a result names: stored, of the result's kind and of
    /// the code that wrote the result.
    fn run_record(
        &mut self,
        row: &ResultRow,
        kind: MathKind,
        field: &'static str,
    ) -> Result<RunRecord, Refusal> {
        let digest = row
            .input_digest
            .clone()
            .ok_or(Refusal::at(Reason::DigestMismatch, field))?;
        let bytes = self.input(&digest, field)?;
        let run = RunRecord::parse(&bytes).ok_or(Refusal::at(Reason::DigestMismatch, field))?;
        if run.kind != kind.name() || run.code_digest != row.code_digest {
            return Err(Refusal::at(Reason::DigestMismatch, field));
        }
        Ok(run)
    }

    /// The admission manifest a run names: stored, of the run's kind, this
    /// conversation, this label and the run's chain.
    fn manifest(
        &mut self,
        run: &RunRecord,
        kind: MathKind,
        key: &ChainKey,
        field: &'static str,
    ) -> Result<Manifest, Refusal> {
        let bytes = self.input(&run.manifest_sha256, field)?;
        let manifest =
            Manifest::parse(&bytes).map_err(|_| Refusal::at(Reason::DigestMismatch, field))?;
        if manifest.kind != kind.name()
            || manifest.zid != self.zid
            || manifest.math_env != self.settings.math_env
            || manifest.chain_key != key.as_str()
        {
            return Err(Refusal::at(Reason::NotTheUpdate, field));
        }
        Ok(manifest)
    }

    /// A result named by a reference: present, of the reference's digest, of
    /// the update's tick, and of the active chain.
    fn named(
        &mut self,
        job: &str,
        sha256: &str,
        tick: i64,
        root: Uuid,
        key: &ChainKey,
        field: &'static str,
    ) -> Result<ResultRow, Refusal> {
        let job = Uuid::parse_str(job).map_err(|_| Refusal::at(Reason::DigestMismatch, field))?;
        let row = self.result(job, field)?;
        if row.output_sha256 != sha256 {
            return Err(Refusal::at(Reason::DigestMismatch, field));
        }
        if row.order_key != tick
            || row.root_job_id != root
            || &row.chain_key != key
            || row.zid != self.zid
        {
            return Err(Refusal::at(Reason::NotTheUpdate, field));
        }
        Ok(row)
    }
}

/// Whether a manifest's reference names this result: its job, its output,
/// its chain's root and its tick.
fn same_job(a: &JobRef, job: &ResultRow) -> bool {
    a.job_id == job.job_id.to_string()
        && a.output_sha256 == job.output_sha256
        && a.root_job_id == job.root_job_id.to_string()
        && a.math_tick == job.order_key
}

fn same_ref(a: Option<&ResultRef>, job: &ResultRow) -> bool {
    a.is_some_and(|r| r.job_id == job.job_id.to_string() && r.output_sha256 == job.output_sha256)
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
    if repness.root_job_id != repness_root || repness.zid != zid {
        return Err(Refusal::at(Reason::NotTheUpdate, "math_repness"));
    }

    // Its own references, and nothing chosen independently: each of the
    // three results, its own run record (of its kind and its code), the
    // manifest that run names (of its kind, the conversation, the label, its
    // chain and the same capture: the same update), and the links between
    // them, both ways, before anything is judged.
    let repness_run = s.run_record(&repness, MathKind::Repness, "repness_run_record")?;
    let manifest = s.manifest(&repness_run, MathKind::Repness, &repness_key, "manifest")?;
    if manifest.capture.math_tick != tick {
        return Err(Refusal::at(Reason::NotTheUpdate, "manifest"));
    }
    if let Some(id) = identity.as_mut() {
        id.t = Some(manifest.capture.t);
    }
    let upstream = manifest
        .upstream
        .clone()
        .ok_or(Refusal::at(Reason::DigestMismatch, "manifest"))?;
    let kmeans = s.named(
        &upstream.job_id,
        &upstream.output_sha256,
        tick,
        kmeans_root,
        &kmeans_key,
        "math_kmeans",
    )?;
    if !same_job(&upstream, &kmeans) {
        return Err(Refusal::at(Reason::NotTheUpdate, "manifest"));
    }
    if !same_ref(repness_run.upstream.as_ref(), &kmeans) {
        return Err(Refusal::at(Reason::DigestMismatch, "repness_run_record"));
    }
    let kmeans_run = s.run_record(&kmeans, MathKind::Kmeans, "kmeans_run_record")?;
    let kmeans_manifest = s.manifest(
        &kmeans_run,
        MathKind::Kmeans,
        &kmeans_key,
        "kmeans_manifest",
    )?;
    if kmeans_manifest.capture != manifest.capture
        || kmeans_manifest.storage_agree != manifest.storage_agree
    {
        return Err(Refusal::at(Reason::NotTheUpdate, "kmeans_manifest"));
    }
    let folded_in = kmeans_run
        .folded_in
        .clone()
        .ok_or(Refusal::at(Reason::DigestMismatch, "kmeans_run_record"))?;
    let pca = s.named(
        &folded_in.job_id,
        &folded_in.output_sha256,
        tick,
        pca_root,
        &pca_key,
        "math_pca",
    )?;
    if !kmeans_manifest
        .upstream
        .as_ref()
        .is_some_and(|up| same_job(up, &pca))
    {
        return Err(Refusal::at(Reason::NotTheUpdate, "kmeans_manifest"));
    }
    if !same_ref(kmeans_run.upstream.as_ref(), &pca) {
        return Err(Refusal::at(Reason::DigestMismatch, "kmeans_run_record"));
    }
    if !same_ref(repness_run.folded_in.as_ref(), &pca) || kmeans_run.votes != repness_run.votes {
        return Err(Refusal::at(Reason::DigestMismatch, "repness_run_record"));
    }
    let pca_run = s.run_record(&pca, MathKind::Pca, "pca_run_record")?;
    let pca_manifest = s.manifest(&pca_run, MathKind::Pca, &pca_key, "pca_manifest")?;
    if pca_manifest.capture != manifest.capture
        || pca_manifest.storage_agree != manifest.storage_agree
        || pca_manifest.upstream.is_some()
    {
        return Err(Refusal::at(Reason::NotTheUpdate, "pca_manifest"));
    }
    if pca_run.upstream.is_some()
        || pca_run.folded_in.is_some()
        || pca_run.votes != repness_run.votes
    {
        return Err(Refusal::at(Reason::DigestMismatch, "pca_run_record"));
    }
    // The capture the update was admitted from is still stored.
    s.input(&manifest.capture.sha256, "capture")?;

    // Python's row now, in this snapshot: the same update, or no pair.
    s.in_time()?;
    let now = match read_capture_in(s.tx, zid, label, DEFAULT_PROJECTION_LIMIT) {
        Ok(capture) => capture,
        Err(CaptureError::Absent | CaptureError::Uncommitted { .. }) => {
            return Err(Refusal::of(Reason::PythonAbsent));
        }
        Err(CaptureError::TooLarge { math_tick, .. }) if math_tick != tick => {
            return Err(moved(math_tick, tick));
        }
        Err(CaptureError::TooLarge { .. }) => {
            return Err(Refusal::at(Reason::OverBound, "capture"));
        }
        Err(CaptureError::Database(e)) => return Err(of_database(&e)),
        Err(_) => return Err(Refusal::of(Reason::PythonUnreadable)),
    };
    s.in_time()?;
    if now.math_tick() != tick {
        return Err(moved(now.math_tick(), tick));
    }
    if now.digest() != manifest.capture.sha256 {
        return Err(Refusal::at(Reason::DigestMismatch, "capture"));
    }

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
    if doc_tick != tick {
        return Err(moved(doc_tick, tick));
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
    let order =
        read_pca(&pca.output).map_err(|_| Refusal::at(Reason::ResultUnreadable, "math_pca"))?;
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
    let votes = match votes::read_in(
        s.tx,
        zid,
        manifest.capture.t,
        settings.bounds.votes,
        deadline,
    ) {
        Ok(votes) => votes,
        Err(VotesFailure::TooMany) => return Err(Refusal::at(Reason::OverBound, "votes")),
        Err(VotesFailure::Undecodable) => return Err(Refusal::of(Reason::VotesUnreadable)),
        Err(VotesFailure::Deadline) => {
            return Err(Refusal::at(Reason::ReadTimeout, "read_deadline"));
        }
        Err(VotesFailure::Database(e)) => return Err(of_database(&e)),
    };
    if votes.identity.storage_agree != manifest.storage_agree {
        return Err(Refusal::at(Reason::Inputs, "vote_sign"));
    }
    if !same_votes(&repness_run.votes, &votes.identity) {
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
        manifest,
        pca,
        kmeans,
        repness,
        python,
        column,
        comments,
        votes,
    })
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
