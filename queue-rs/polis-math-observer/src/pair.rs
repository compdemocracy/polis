//! The pair, proven: one function ([`prove`]) takes the records of the three
//! runs of one update (each result, its run record and the manifest the run
//! names) and the record of the capture of Python's row, and returns either
//! a proven pair or a refusal with a fixed reason. The observer judges only
//! what it returns: a [`Proven`] cannot be made anywhere else.
//!
//! Every relation the design names is required, and nothing else is chosen:
//!
//! - **identities**: each result's output is the digest it carries, each run
//!   record is the digest its result names, each manifest is the digest its
//!   run record names; each run record is of its result's kind and code;
//! - **the same conversation, label and chain**: every result and manifest
//!   is of the conversation, the label (`math_main.math_env`) and its active
//!   chain (the queue environment is the one every row was read under); the
//!   capture is of the same conversation and label;
//! - **the links**: the representativeness manifest and run name exactly the
//!   k-means result judged, the k-means manifest and run name exactly the PCA
//!   result judged, and both later runs folded their votes in that PCA result;
//!   the PCA names no upstream;
//! - **the predecessors**: a manifest's previous job is of its own chain, of
//!   an earlier tick and never the job itself, and a PCA or k-means run read
//!   exactly the predecessor (or the seed) its manifest names; a
//!   representativeness run reads none; a PCA's start of a seeded chain is of
//!   another chain;
//! - **the ticks and cutoffs**: every result is of the update's tick; every
//!   manifest names the same capture, and the capture now is of that tick,
//!   that digest and that T; every run's votes were read up to that T under
//!   that sign, and all three runs read the same votes;
//! - **one job per id**: every job id the proof reads (a result's, and each
//!   job and chain root a manifest or a run record names, the PCA's start
//!   included) is parsed to its one canonical form before anything is
//!   compared, so a job written without its dashes is the same job; an id
//!   that is no UUID refuses the pair. Across the whole proof one job has
//!   one kind, one output digest, and, wherever it is named with them, one
//!   chain root and one tick: a job named twice with two of any of these
//!   (a k-means job named both as the representativeness run's upstream and
//!   as its predecessor, or as the PCA's predecessor) refuses the pair
//!   ([`JOB_IDS`]), and so does a job named as its own predecessor in any
//!   written form.
use crate::{Reason, Refusal};
use polis_queue_adapter::jobs::math::MathKind;
use polis_queue_adapter::jobs::math::admission::{JobRef, Manifest};
use polis_queue_adapter::jobs::math::steps::{ResultRef, RunRecord, VotesRef};
use polis_queue_adapter::jobs::math::store::{ChainKey, ResultRow};
use polis_queue_adapter::jobs::sha256_hex;
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use uuid::Uuid;

/// An active chain: its root job and its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chain {
    pub root: Uuid,
    pub key: ChainKey,
}

/// One run as stored: the result, its run record and the manifest the run
/// record names, each as read, or the refusal its reading gave.
#[derive(Clone, Debug)]
pub struct Run {
    pub result: ResultRow,
    pub record: Result<RunRecord, Refusal>,
    pub manifest: Result<Manifest, Refusal>,
}

/// The capture of Python's row now, as read in the sample's snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRecord {
    pub zid: i32,
    pub math_env: String,
    pub math_tick: i64,
    /// T: the moment the update's votes run up to.
    pub t: i64,
    pub sha256: String,
}

/// Everything a pair is proven from. A part that could not be read carries
/// the refusal its reading gave; it is returned when the proof reaches it.
#[derive(Clone, Debug)]
pub struct Records {
    pub zid: i32,
    /// The math label.
    pub math_env: String,
    pub pca_chain: Chain,
    pub kmeans_chain: Chain,
    pub repness_chain: Chain,
    pub repness: Run,
    pub kmeans: Result<Run, Refusal>,
    pub pca: Result<Run, Refusal>,
    pub capture: Result<CaptureRecord, Refusal>,
}

/// A pair proven to be of one update. Made only by [`prove`].
#[derive(Clone, Debug)]
pub struct Proven {
    tick: i64,
    t: i64,
    storage_agree: i32,
    votes: VotesRef,
    manifest: Manifest,
    pca: ResultRow,
    kmeans: ResultRow,
    repness: ResultRow,
}

impl Proven {
    /// The update's tick.
    pub fn tick(&self) -> i64 {
        self.tick
    }

    /// T, the capture's and every run's.
    pub fn t(&self) -> i64 {
        self.t
    }

    /// The storage convention's agree value all three runs were computed
    /// under.
    pub fn storage_agree(&self) -> i32 {
        self.storage_agree
    }

    /// The votes all three runs read.
    pub fn votes(&self) -> &VotesRef {
        &self.votes
    }

    /// The representativeness run's manifest.
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn pca(&self) -> &ResultRow {
        &self.pca
    }

    pub fn kmeans(&self) -> &ResultRow {
        &self.kmeans
    }

    pub fn repness(&self) -> &ResultRow {
        &self.repness
    }
}

/// The proof: every relation, in a fixed order, the first that fails
/// refused with its fixed reason and field.
pub fn prove(records: Records) -> Result<Proven, Refusal> {
    let checked = check(&records)?;
    let Records {
        repness,
        kmeans: Ok(kmeans),
        pca: Ok(pca),
        ..
    } = records
    else {
        return Err(Refusal::of(Reason::ReadFailed));
    };
    let Ok(manifest) = repness.manifest else {
        return Err(Refusal::of(Reason::ReadFailed));
    };
    Ok(Proven {
        tick: checked.tick,
        t: checked.t,
        storage_agree: manifest.storage_agree,
        votes: checked.votes,
        manifest,
        pca: pca.result,
        kmeans: kmeans.result,
        repness: repness.result,
    })
}

struct Checked {
    tick: i64,
    t: i64,
    votes: VotesRef,
}

/// The field of the refusal of a job id that does not parse, or of one job
/// named with two kinds, outputs, chain roots or ticks.
pub const JOB_IDS: &str = "job_ids";

fn job_ids() -> Refusal {
    Refusal::at(Reason::NotTheUpdate, JOB_IDS)
}

/// A job id as written, in its one canonical form; none for a string that
/// is no UUID (every id is parsed by [`mentions`] before any comparison,
/// so a comparison never meets one).
fn id(written: &str) -> Option<Uuid> {
    Uuid::parse_str(written).ok()
}

/// One mention of a job in what the proof reads: a stored result, or a
/// reference a manifest or a run record writes. Its kind and output digest
/// are always known; its chain root and tick only where the mention names
/// them (a run record's reference names neither).
#[derive(Clone, Copy, Debug)]
struct Mention<'a> {
    job: Uuid,
    kind: MathKind,
    digest: &'a str,
    root: Option<Uuid>,
    tick: Option<i64>,
}

/// The kind of the job a run of `kind` names as its upstream.
fn upstream_of(kind: MathKind) -> MathKind {
    match kind {
        MathKind::Repness => MathKind::Kmeans,
        _ => MathKind::Pca,
    }
}

/// Every job the proof reads, each id parsed: the three results, and each
/// read run record's and manifest's references. A job id or chain root
/// that is no UUID refuses the pair ([`JOB_IDS`]).
fn mentions(r: &Records) -> Result<Vec<Mention<'_>>, Refusal> {
    let parse = |written: &str| id(written).ok_or_else(job_ids);
    let mut out = Vec::new();
    let runs = [
        Some((&r.repness, MathKind::Repness)),
        r.kmeans.as_ref().ok().map(|run| (run, MathKind::Kmeans)),
        r.pca.as_ref().ok().map(|run| (run, MathKind::Pca)),
    ];
    for (run, kind) in runs.into_iter().flatten() {
        out.push(Mention {
            job: run.result.job_id,
            kind,
            digest: &run.result.output_sha256,
            root: Some(run.result.root_job_id),
            tick: Some(run.result.order_key),
        });
        if let Ok(m) = &run.manifest {
            let named = [
                (m.previous.as_ref(), kind),
                (m.upstream.as_ref(), upstream_of(kind)),
                (m.pca_start.as_ref(), MathKind::Pca),
            ];
            for (job, kind) in named {
                if let Some(j) = job {
                    out.push(Mention {
                        job: parse(&j.job_id)?,
                        kind,
                        digest: &j.output_sha256,
                        root: Some(parse(&j.root_job_id)?),
                        tick: Some(j.math_tick),
                    });
                }
            }
        }
        if let Ok(record) = &run.record {
            let named = [
                (record.previous.as_ref(), kind),
                (record.upstream.as_ref(), upstream_of(kind)),
                (record.folded_in.as_ref(), MathKind::Pca),
            ];
            for (job, kind) in named {
                if let Some(j) = job {
                    out.push(Mention {
                        job: parse(&j.job_id)?,
                        kind,
                        digest: &j.output_sha256,
                        root: None,
                        tick: None,
                    });
                }
            }
        }
    }
    Ok(out)
}

/// One table of job to what it is, over every mention: a job mentioned
/// with another kind, another output digest, or another chain root or tick
/// where both mentions name one, refuses the pair ([`JOB_IDS`]).
fn one_job_per_id(mentions: &[Mention<'_>]) -> Result<(), Refusal> {
    fn apart<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
        matches!((a, b), (Some(a), Some(b)) if a != b)
    }
    let mut table: BTreeMap<Uuid, Mention<'_>> = BTreeMap::new();
    for m in mentions {
        match table.entry(m.job) {
            Entry::Vacant(e) => {
                e.insert(*m);
            }
            Entry::Occupied(mut e) => {
                let held = e.get_mut();
                if held.kind != m.kind
                    || held.digest != m.digest
                    || apart(held.root, m.root)
                    || apart(held.tick, m.tick)
                {
                    return Err(job_ids());
                }
                held.root = held.root.or(m.root);
                held.tick = held.tick.or(m.tick);
            }
        }
    }
    Ok(())
}

fn digest(field: &'static str) -> Refusal {
    Refusal::at(Reason::DigestMismatch, field)
}

fn not_the_update(field: &'static str) -> Refusal {
    Refusal::at(Reason::NotTheUpdate, field)
}

/// The fields one run's refusals are named by.
struct Names {
    kind: MathKind,
    result: &'static str,
    record: &'static str,
    manifest: &'static str,
}

const REPNESS: Names = Names {
    kind: MathKind::Repness,
    result: "math_repness",
    record: "repness_run_record",
    manifest: "manifest",
};
const KMEANS: Names = Names {
    kind: MathKind::Kmeans,
    result: "math_kmeans",
    record: "kmeans_run_record",
    manifest: "kmeans_manifest",
};
const PCA: Names = Names {
    kind: MathKind::Pca,
    result: "math_pca",
    record: "pca_run_record",
    manifest: "pca_manifest",
};

/// A result: its output is its digest, and it is of the conversation, its
/// active chain and the update's tick.
fn result_is(
    row: &ResultRow,
    zid: i32,
    chain: &Chain,
    tick: i64,
    n: &Names,
) -> Result<(), Refusal> {
    if sha256_hex(&row.output) != row.output_sha256 {
        return Err(digest(n.result));
    }
    if row.zid != zid
        || row.root_job_id != chain.root
        || row.chain_key != chain.key
        || row.order_key != tick
    {
        return Err(not_the_update(n.result));
    }
    Ok(())
}

/// A result named by a reference: the job and the output named.
fn named_is(row: &ResultRow, job_id: &str, output_sha256: &str, n: &Names) -> Result<(), Refusal> {
    if id(job_id) != Some(row.job_id) || row.output_sha256 != output_sha256 {
        return Err(digest(n.result));
    }
    Ok(())
}

/// A run's record: the digest its result names, of the result's kind and
/// code.
fn record_is<'a>(run: &'a Run, n: &Names) -> Result<&'a RunRecord, Refusal> {
    let record = run.record.as_ref().map_err(|e| *e)?;
    if run.result.input_digest.as_deref() != Some(sha256_hex(&record.bytes()).as_str())
        || record.kind != n.kind.name()
        || record.code_digest != run.result.code_digest
    {
        return Err(digest(n.record));
    }
    Ok(record)
}

/// A run's manifest: the digest its record names, of its kind, the
/// conversation, the label and the chain.
fn manifest_is<'a>(
    run: &'a Run,
    record: &RunRecord,
    zid: i32,
    math_env: &str,
    chain: &Chain,
    n: &Names,
) -> Result<&'a Manifest, Refusal> {
    let manifest = run.manifest.as_ref().map_err(|e| *e)?;
    let bytes = manifest.bytes().map_err(|_| digest(n.manifest))?;
    if sha256_hex(&bytes) != record.manifest_sha256 {
        return Err(digest(n.manifest));
    }
    if manifest.kind != n.kind.name()
        || manifest.zid != zid
        || manifest.math_env != math_env
        || manifest.chain_key != chain.key.as_str()
    {
        return Err(not_the_update(n.manifest));
    }
    Ok(manifest)
}

/// Whether a manifest's reference names this result: its job, its output,
/// its chain's root and its tick.
fn same_job(a: &JobRef, job: &ResultRow) -> bool {
    id(&a.job_id) == Some(job.job_id)
        && a.output_sha256 == job.output_sha256
        && id(&a.root_job_id) == Some(job.root_job_id)
        && a.math_tick == job.order_key
}

fn same_ref(a: Option<&ResultRef>, job: &ResultRow) -> bool {
    a.is_some_and(|r| id(&r.job_id) == Some(job.job_id) && r.output_sha256 == job.output_sha256)
}

/// A run's predecessor: the manifest's previous job is of the run's own
/// chain, of an earlier tick and never the job itself; a PCA's start is of
/// another chain; a PCA or k-means run read exactly the previous job or the
/// seed its manifest names, and a representativeness run reads neither.
fn predecessor_is(
    run: &Run,
    record: &RunRecord,
    manifest: &Manifest,
    n: &Names,
) -> Result<(), Refusal> {
    let job = Some(run.result.job_id);
    let root = Some(run.result.root_job_id);
    if let Some(p) = &manifest.previous
        && (id(&p.job_id) == job
            || id(&p.root_job_id) != root
            || p.math_tick >= run.result.order_key)
    {
        return Err(not_the_update(n.manifest));
    }
    if let Some(s) = &manifest.pca_start
        && (id(&s.job_id) == job || id(&s.root_job_id) == root)
    {
        return Err(not_the_update(n.manifest));
    }
    let read = match n.kind {
        MathKind::Repness => record.previous.is_none() && record.seed_sha256.is_none(),
        _ => match (&manifest.previous, &manifest.seed) {
            (Some(p), None) => {
                record.seed_sha256.is_none()
                    && record.previous.as_ref().is_some_and(|r| {
                        id(&r.job_id) == id(&p.job_id) && r.output_sha256 == p.output_sha256
                    })
            }
            (None, Some(s)) => {
                record.previous.is_none()
                    && record.seed_sha256.as_deref() == Some(s.sha256.as_str())
            }
            _ => false,
        },
    };
    if !read {
        return Err(digest(n.record));
    }
    Ok(())
}

/// A run's votes: read up to its manifest's T, under its manifest's sign.
fn cutoff_is(record: &RunRecord, manifest: &Manifest, n: &Names) -> Result<(), Refusal> {
    if record.votes.t != manifest.capture.t || record.votes.storage_agree != manifest.storage_agree
    {
        return Err(digest(n.record));
    }
    Ok(())
}

fn check(r: &Records) -> Result<Checked, Refusal> {
    let (zid, label) = (r.zid, r.math_env.as_str());
    // Every job id parsed before anything is compared.
    let mentions = mentions(r)?;

    // The representativeness run: its result fixes the update's tick.
    let tick = r.repness.result.order_key;
    result_is(&r.repness.result, zid, &r.repness_chain, tick, &REPNESS)?;
    let rr = record_is(&r.repness, &REPNESS)?;
    let rm = manifest_is(&r.repness, rr, zid, label, &r.repness_chain, &REPNESS)?;
    if rm.capture.math_tick != tick {
        return Err(not_the_update(REPNESS.manifest));
    }
    predecessor_is(&r.repness, rr, rm, &REPNESS)?;
    cutoff_is(rr, rm, &REPNESS)?;

    // The k-means run its manifest names.
    let up = rm.upstream.as_ref().ok_or(digest(REPNESS.manifest))?;
    let kmeans = r.kmeans.as_ref().map_err(|e| *e)?;
    named_is(&kmeans.result, &up.job_id, &up.output_sha256, &KMEANS)?;
    result_is(&kmeans.result, zid, &r.kmeans_chain, tick, &KMEANS)?;
    if !same_job(up, &kmeans.result) {
        return Err(not_the_update(REPNESS.manifest));
    }
    if !same_ref(rr.upstream.as_ref(), &kmeans.result) {
        return Err(digest(REPNESS.record));
    }
    let kr = record_is(kmeans, &KMEANS)?;
    let km = manifest_is(kmeans, kr, zid, label, &r.kmeans_chain, &KMEANS)?;
    if km.capture != rm.capture || km.storage_agree != rm.storage_agree {
        return Err(not_the_update(KMEANS.manifest));
    }
    predecessor_is(kmeans, kr, km, &KMEANS)?;
    cutoff_is(kr, km, &KMEANS)?;

    // The PCA run the k-means run folded its votes in.
    let folded = kr.folded_in.as_ref().ok_or(digest(KMEANS.record))?;
    let pca = r.pca.as_ref().map_err(|e| *e)?;
    named_is(&pca.result, &folded.job_id, &folded.output_sha256, &PCA)?;
    result_is(&pca.result, zid, &r.pca_chain, tick, &PCA)?;
    if !km
        .upstream
        .as_ref()
        .is_some_and(|up| same_job(up, &pca.result))
    {
        return Err(not_the_update(KMEANS.manifest));
    }
    if !same_ref(kr.upstream.as_ref(), &pca.result) {
        return Err(digest(KMEANS.record));
    }
    if !same_ref(rr.folded_in.as_ref(), &pca.result) || kr.votes != rr.votes {
        return Err(digest(REPNESS.record));
    }
    let pr = record_is(pca, &PCA)?;
    let pm = manifest_is(pca, pr, zid, label, &r.pca_chain, &PCA)?;
    if pm.capture != rm.capture || pm.storage_agree != rm.storage_agree || pm.upstream.is_some() {
        return Err(not_the_update(PCA.manifest));
    }
    if pr.upstream.is_some() || pr.folded_in.is_some() || pr.votes != rr.votes {
        return Err(digest(PCA.record));
    }
    predecessor_is(pca, pr, pm, &PCA)?;
    cutoff_is(pr, pm, &PCA)?;

    // The capture now: of the update's tick, the manifests' digest, T, the
    // conversation and the label.
    let now = r.capture.as_ref().map_err(|e| *e)?;
    if now.math_tick != tick {
        return Err(Refusal::at(
            Reason::PythonMoved,
            if now.math_tick > tick {
                "ahead"
            } else {
                "behind"
            },
        ));
    }
    if now.sha256 != rm.capture.sha256 {
        return Err(digest("capture"));
    }
    if now.t != rm.capture.t || now.zid != zid || now.math_env != label {
        return Err(not_the_update(REPNESS.manifest));
    }

    // One job, one kind, output, chain root and tick, across the proof.
    one_job_per_id(&mentions)?;
    Ok(Checked {
        tick,
        t: now.t,
        votes: rr.votes.clone(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use polis_pca_kmeans::votes::StorageConvention;
    use polis_queue_adapter::jobs::math::admission::{CaptureRef, MANIFEST_SCHEMA};
    use polis_queue_adapter::jobs::math::due::chain_key;
    use polis_queue_adapter::jobs::math::steps::RUN_SCHEMA;
    use serde_json::json;

    const ZID: i32 = 7;
    const LABEL: &str = "prod";
    const TICK: i64 = 5;
    const T: i64 = 100;
    /// The agree value of storage, through the convention module.
    const AGREE: i32 = StorageConvention::CURRENT.agree;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn row(job: Uuid, chain: &Chain, output: &[u8]) -> ResultRow {
        ResultRow {
            job_id: job,
            zid: ZID,
            root_job_id: chain.root,
            chain_key: chain.key.clone(),
            order_key: TICK,
            code_digest: "code".into(),
            input_digest: None,
            output: output.to_vec(),
            output_sha256: sha256_hex(output),
            facts: json!({}),
        }
    }

    fn job_ref(r: &ResultRow) -> JobRef {
        JobRef {
            root_job_id: r.root_job_id.to_string(),
            job_id: r.job_id.to_string(),
            output_sha256: r.output_sha256.clone(),
            math_tick: r.order_key,
        }
    }

    fn result_ref(r: &ResultRow) -> ResultRef {
        ResultRef {
            job_id: r.job_id.to_string(),
            output_sha256: r.output_sha256.clone(),
        }
    }

    fn previous(chain: &Chain, job: u128) -> JobRef {
        JobRef {
            root_job_id: chain.root.to_string(),
            job_id: id(job).to_string(),
            output_sha256: "earlier".into(),
            math_tick: TICK - 1,
        }
    }

    fn manifest(
        kind: MathKind,
        chain: &Chain,
        upstream: Option<JobRef>,
        previous: JobRef,
    ) -> Manifest {
        Manifest {
            schema: MANIFEST_SCHEMA.into(),
            kind: kind.name().into(),
            zid: ZID,
            math_env: LABEL.into(),
            chain_key: chain.key.as_str().into(),
            capture: CaptureRef {
                sha256: "capture".into(),
                schema: "capture-schema".into(),
                math_tick: TICK,
                t: T,
            },
            upstream,
            previous: Some(previous),
            seed: None,
            skipped_updates: 0,
            storage_agree: AGREE,
            reseed: None,
            pca_start: None,
        }
    }

    fn record(
        kind: MathKind,
        previous: Option<ResultRef>,
        upstream: Option<ResultRef>,
        folded_in: Option<ResultRef>,
    ) -> RunRecord {
        RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: kind.name().into(),
            manifest_sha256: String::new(),
            code_digest: "code".into(),
            votes: VotesRef {
                schema: "votes".into(),
                t: T,
                storage_agree: AGREE,
                rows: 3,
                exact_duplicates: 0,
                sha256: "votes".into(),
            },
            previous,
            seed_sha256: None,
            upstream,
            folded_in,
        }
    }

    fn pca_of(r: &mut Records) -> &mut Run {
        r.pca.as_mut().unwrap()
    }

    fn kmeans_of(r: &mut Records) -> &mut Run {
        r.kmeans.as_mut().unwrap()
    }

    fn runs(r: &mut Records) -> [&mut Run; 3] {
        let Records {
            repness,
            kmeans: Ok(kmeans),
            pca: Ok(pca),
            ..
        } = r
        else {
            panic!("the records are complete")
        };
        [pca, kmeans, repness]
    }

    /// Each record stored under its own digest again, as a consistent store
    /// would hold it.
    fn seal(r: &mut Records) {
        for run in runs(r) {
            let (Ok(record), Ok(manifest)) = (&mut run.record, &run.manifest) else {
                continue;
            };
            record.manifest_sha256 = sha256_hex(&manifest.bytes().unwrap());
            run.result.input_digest = Some(sha256_hex(&record.bytes()));
        }
    }

    /// Three runs of one update and its capture, every relation holding.
    fn records() -> Records {
        let pca_chain = Chain {
            root: id(10),
            key: chain_key(ZID, LABEL, MathKind::Pca, None),
        };
        let kmeans_chain = Chain {
            root: id(20),
            key: chain_key(ZID, LABEL, MathKind::Kmeans, Some(id(10))),
        };
        let repness_chain = Chain {
            root: id(30),
            key: chain_key(ZID, LABEL, MathKind::Repness, Some(id(20))),
        };
        let pca = row(id(11), &pca_chain, b"pca");
        let kmeans = row(id(21), &kmeans_chain, b"kmeans");
        let repness = row(id(31), &repness_chain, b"repness");
        let run = |result: &ResultRow, record: RunRecord, manifest: Manifest| Run {
            result: result.clone(),
            record: Ok(record),
            manifest: Ok(manifest),
        };
        let mut r = Records {
            zid: ZID,
            math_env: LABEL.into(),
            repness: run(
                &repness,
                record(
                    MathKind::Repness,
                    None,
                    Some(result_ref(&kmeans)),
                    Some(result_ref(&pca)),
                ),
                manifest(
                    MathKind::Repness,
                    &repness_chain,
                    Some(job_ref(&kmeans)),
                    previous(&repness_chain, 32),
                ),
            ),
            kmeans: Ok(run(
                &kmeans,
                record(
                    MathKind::Kmeans,
                    Some(result_ref(&row(id(22), &kmeans_chain, b"earlier"))),
                    Some(result_ref(&pca)),
                    Some(result_ref(&pca)),
                ),
                manifest(
                    MathKind::Kmeans,
                    &kmeans_chain,
                    Some(job_ref(&pca)),
                    previous(&kmeans_chain, 22),
                ),
            )),
            pca: Ok(run(
                &pca,
                record(
                    MathKind::Pca,
                    Some(result_ref(&row(id(12), &pca_chain, b"earlier"))),
                    None,
                    None,
                ),
                manifest(MathKind::Pca, &pca_chain, None, previous(&pca_chain, 12)),
            )),
            capture: Ok(CaptureRecord {
                zid: ZID,
                math_env: LABEL.into(),
                math_tick: TICK,
                t: T,
                sha256: "capture".into(),
            }),
            pca_chain,
            kmeans_chain,
            repness_chain,
        };
        // The earlier jobs' outputs as the references name them.
        for run in runs(&mut r) {
            if let Ok(record) = &mut run.record
                && let Some(p) = &mut record.previous
            {
                p.output_sha256 = "earlier".into();
            }
        }
        seal(&mut r);
        r
    }

    #[test]
    fn records_holding_every_relation_are_a_proven_pair() {
        let proven = prove(records()).unwrap();
        assert_eq!(
            (proven.tick(), proven.t(), proven.storage_agree()),
            (TICK, T, AGREE)
        );
        assert_eq!(proven.pca().job_id, id(11));
        assert_eq!(proven.kmeans().job_id, id(21));
        assert_eq!(proven.repness().job_id, id(31));
    }

    /// Every relation broken on its own, the records stored consistently
    /// again where the case says so: each is refused, with its fixed reason
    /// and field.
    #[test]
    fn every_relation_broken_is_refused_with_its_fixed_reason() {
        use Reason::{DigestMismatch as D, NotTheUpdate as N, PythonMoved as M};
        type Change = Box<dyn Fn(&mut Records)>;
        let self_ref = |run: &Run| ResultRef {
            job_id: run.result.job_id.to_string(),
            output_sha256: run.result.output_sha256.clone(),
        };
        let cases: Vec<(&str, bool, Change, Reason, &str)> = vec![
            // The re-read's case: the PCA run names itself as its predecessor.
            (
                "pca run names itself",
                true,
                Box::new(move |r| {
                    let run = pca_of(r);
                    let me = self_ref(run);
                    run.record.as_mut().unwrap().previous = Some(me);
                }),
                D,
                "pca_run_record",
            ),
            (
                "k-means run names itself",
                true,
                Box::new(move |r| {
                    let run = kmeans_of(r);
                    let me = self_ref(run);
                    run.record.as_mut().unwrap().previous = Some(me);
                }),
                D,
                "kmeans_run_record",
            ),
            (
                "pca manifest and run name the job itself",
                true,
                Box::new(move |r| {
                    let run = pca_of(r);
                    let me = self_ref(run);
                    let m = run.manifest.as_mut().unwrap();
                    let p = m.previous.as_mut().unwrap();
                    p.job_id = me.job_id.clone();
                    p.output_sha256 = me.output_sha256.clone();
                    run.record.as_mut().unwrap().previous = Some(me);
                }),
                N,
                "pca_manifest",
            ),
            (
                "k-means predecessor of the same tick",
                true,
                Box::new(|r| {
                    kmeans_of(r)
                        .manifest
                        .as_mut()
                        .unwrap()
                        .previous
                        .as_mut()
                        .unwrap()
                        .math_tick = TICK;
                }),
                N,
                "kmeans_manifest",
            ),
            (
                "representativeness predecessor of another chain",
                true,
                Box::new(|r| {
                    r.repness
                        .manifest
                        .as_mut()
                        .unwrap()
                        .previous
                        .as_mut()
                        .unwrap()
                        .root_job_id = id(99).to_string();
                }),
                N,
                "manifest",
            ),
            (
                "representativeness run reads a predecessor",
                true,
                Box::new(|r| {
                    r.repness.record.as_mut().unwrap().previous = Some(ResultRef {
                        job_id: id(32).to_string(),
                        output_sha256: "earlier".into(),
                    });
                }),
                D,
                "repness_run_record",
            ),
            (
                "pca run reads a seed its manifest does not name",
                true,
                Box::new(|r| {
                    pca_of(r).record.as_mut().unwrap().seed_sha256 = Some("seed".into());
                }),
                D,
                "pca_run_record",
            ),
            (
                "pca start of its own chain",
                true,
                Box::new(|r| {
                    let m = pca_of(r).manifest.as_mut().unwrap();
                    m.pca_start = Some(JobRef {
                        root_job_id: id(10).to_string(),
                        job_id: id(12).to_string(),
                        output_sha256: "earlier".into(),
                        math_tick: TICK - 1,
                    });
                }),
                N,
                "pca_manifest",
            ),
            // The re-read's case: all three cutoffs one above the capture's.
            (
                "all three cutoffs one above the capture's",
                true,
                Box::new(|r| {
                    for run in runs(r) {
                        run.manifest.as_mut().unwrap().capture.t += 1;
                        run.record.as_mut().unwrap().votes.t += 1;
                    }
                }),
                N,
                "manifest",
            ),
            (
                "the capture's T one above",
                false,
                Box::new(|r| {
                    r.capture.as_mut().unwrap().t += 1;
                }),
                N,
                "manifest",
            ),
            (
                "the capture of another conversation",
                false,
                Box::new(|r| {
                    r.capture.as_mut().unwrap().zid += 1;
                }),
                N,
                "manifest",
            ),
            (
                "the capture of another label",
                false,
                Box::new(|r| {
                    r.capture.as_mut().unwrap().math_env = "other".into();
                }),
                N,
                "manifest",
            ),
            (
                "the capture ahead",
                false,
                Box::new(|r| {
                    r.capture.as_mut().unwrap().math_tick += 1;
                }),
                M,
                "ahead",
            ),
            (
                "the capture another digest",
                false,
                Box::new(|r| {
                    r.capture.as_mut().unwrap().sha256 = "other".into();
                }),
                D,
                "capture",
            ),
            (
                "one run's cutoff one above its manifest's",
                true,
                Box::new(|r| {
                    kmeans_of(r).record.as_mut().unwrap().votes.t += 1;
                }),
                D,
                "kmeans_run_record",
            ),
            (
                "one run's sign not its manifest's",
                true,
                Box::new(|r| {
                    pca_of(r).record.as_mut().unwrap().votes.storage_agree = -AGREE;
                }),
                D,
                "pca_run_record",
            ),
            (
                "one run's votes not the others'",
                true,
                Box::new(|r| {
                    pca_of(r).record.as_mut().unwrap().votes.rows += 1;
                }),
                D,
                "pca_run_record",
            ),
            (
                "one manifest's sign not the others'",
                true,
                Box::new(|r| {
                    pca_of(r).manifest.as_mut().unwrap().storage_agree = -AGREE;
                }),
                N,
                "pca_manifest",
            ),
            (
                "one manifest's capture not the others'",
                true,
                Box::new(|r| {
                    kmeans_of(r).manifest.as_mut().unwrap().capture.math_tick -= 1;
                }),
                N,
                "kmeans_manifest",
            ),
            (
                "the representativeness manifest of another tick",
                true,
                Box::new(|r| {
                    for run in runs(r) {
                        run.manifest.as_mut().unwrap().capture.math_tick -= 1;
                    }
                }),
                N,
                "manifest",
            ),
            (
                "a result of another tick",
                false,
                Box::new(|r| {
                    pca_of(r).result.order_key -= 1;
                }),
                N,
                "math_pca",
            ),
            (
                "a result of another chain",
                false,
                Box::new(|r| {
                    r.kmeans_chain.root = id(99);
                }),
                N,
                "math_kmeans",
            ),
            (
                "a result of another conversation",
                false,
                Box::new(|r| {
                    r.repness.result.zid += 1;
                }),
                N,
                "math_repness",
            ),
            (
                "a result not its digest",
                false,
                Box::new(|r| {
                    pca_of(r).result.output = b"changed".to_vec();
                }),
                D,
                "math_pca",
            ),
            (
                "a run record not its digest",
                false,
                Box::new(|r| {
                    kmeans_of(r).record.as_mut().unwrap().code_digest = "changed".into();
                }),
                D,
                "kmeans_run_record",
            ),
            (
                "a run record of another kind",
                true,
                Box::new(|r| {
                    pca_of(r).record.as_mut().unwrap().kind = MathKind::Kmeans.name().into();
                }),
                D,
                "pca_run_record",
            ),
            (
                "a manifest not its digest",
                false,
                Box::new(|r| {
                    kmeans_of(r).manifest.as_mut().unwrap().skipped_updates += 1;
                }),
                D,
                "kmeans_manifest",
            ),
            (
                "a manifest of another label",
                true,
                Box::new(|r| {
                    r.repness.manifest.as_mut().unwrap().math_env = "other".into();
                }),
                N,
                "manifest",
            ),
            (
                "a manifest of another kind",
                true,
                Box::new(|r| {
                    pca_of(r).manifest.as_mut().unwrap().kind = MathKind::Kmeans.name().into();
                }),
                N,
                "pca_manifest",
            ),
            (
                "the k-means manifest names another PCA job",
                true,
                Box::new(|r| {
                    kmeans_of(r)
                        .manifest
                        .as_mut()
                        .unwrap()
                        .upstream
                        .as_mut()
                        .unwrap()
                        .math_tick -= 1;
                }),
                N,
                "kmeans_manifest",
            ),
            (
                "the representativeness run folded in another PCA result",
                true,
                Box::new(|r| {
                    r.repness
                        .record
                        .as_mut()
                        .unwrap()
                        .folded_in
                        .as_mut()
                        .unwrap()
                        .job_id = id(99).to_string();
                }),
                D,
                "repness_run_record",
            ),
            (
                "the representativeness run names another k-means result",
                true,
                Box::new(|r| {
                    r.repness.record.as_mut().unwrap().upstream = None;
                }),
                D,
                "repness_run_record",
            ),
            (
                "the PCA run names an upstream",
                true,
                Box::new(|r| {
                    let k = kmeans_of(r).result.clone();
                    pca_of(r).record.as_mut().unwrap().upstream = Some(result_ref(&k));
                }),
                D,
                "pca_run_record",
            ),
            (
                "the PCA manifest names an upstream",
                true,
                Box::new(|r| {
                    let k = kmeans_of(r).result.clone();
                    pca_of(r).manifest.as_mut().unwrap().upstream = Some(job_ref(&k));
                }),
                N,
                "pca_manifest",
            ),
            (
                "the k-means result not the one named",
                false,
                Box::new(|r| {
                    kmeans_of(r).result.job_id = id(23);
                }),
                D,
                "math_kmeans",
            ),
            // The confirming read's cases: one job named as two.
            (
                "pca manifest and run name the job itself without its dashes",
                true,
                Box::new(move |r| {
                    let run = pca_of(r);
                    let mut me = self_ref(run);
                    me.job_id = run.result.job_id.simple().to_string();
                    let p = run.manifest.as_mut().unwrap().previous.as_mut().unwrap();
                    p.job_id = me.job_id.clone();
                    p.output_sha256 = me.output_sha256.clone();
                    run.record.as_mut().unwrap().previous = Some(me);
                }),
                N,
                "pca_manifest",
            ),
            (
                "the update's k-means job as the PCA's predecessor",
                true,
                Box::new(|r| {
                    let k = kmeans_of(r).result.clone();
                    let run = pca_of(r);
                    let p = run.manifest.as_mut().unwrap().previous.as_mut().unwrap();
                    p.job_id = k.job_id.to_string();
                    p.output_sha256 = k.output_sha256.clone();
                    run.record.as_mut().unwrap().previous = Some(result_ref(&k));
                }),
                N,
                JOB_IDS,
            ),
            (
                "the k-means job as the representativeness run's upstream and predecessor",
                true,
                Box::new(|r| {
                    let k = kmeans_of(r).result.clone();
                    let p = r
                        .repness
                        .manifest
                        .as_mut()
                        .unwrap()
                        .previous
                        .as_mut()
                        .unwrap();
                    p.job_id = k.job_id.to_string();
                    p.output_sha256 = k.output_sha256.clone();
                }),
                N,
                JOB_IDS,
            ),
            (
                "the PCA's predecessor also its start, under another root",
                true,
                Box::new(|r| {
                    let m = pca_of(r).manifest.as_mut().unwrap();
                    let mut start = m.previous.clone().unwrap();
                    start.root_job_id = id(40).to_string();
                    m.pca_start = Some(start);
                }),
                N,
                JOB_IDS,
            ),
            (
                "the PCA's predecessor named as the k-means run's predecessor",
                true,
                Box::new(|r| {
                    let k = kmeans_of(r);
                    let p = k.manifest.as_mut().unwrap().previous.as_mut().unwrap();
                    p.job_id = id(12).to_string();
                    p.root_job_id = id(20).to_string();
                    k.record.as_mut().unwrap().previous = Some(ResultRef {
                        job_id: id(12).to_string(),
                        output_sha256: "earlier".into(),
                    });
                }),
                N,
                JOB_IDS,
            ),
            (
                "a job id that is no UUID",
                true,
                Box::new(|r| {
                    r.repness
                        .manifest
                        .as_mut()
                        .unwrap()
                        .previous
                        .as_mut()
                        .unwrap()
                        .job_id = "not-a-job".into();
                }),
                N,
                JOB_IDS,
            ),
            (
                "a chain root that is no UUID",
                true,
                Box::new(|r| {
                    kmeans_of(r)
                        .manifest
                        .as_mut()
                        .unwrap()
                        .previous
                        .as_mut()
                        .unwrap()
                        .root_job_id = "not-a-root".into();
                }),
                N,
                JOB_IDS,
            ),
        ];
        for (name, sealed, change, reason, field) in cases {
            let mut r = records();
            change(&mut r);
            if sealed {
                seal(&mut r);
            }
            assert_eq!(
                prove(r).map(|_| ()),
                Err(Refusal::at(reason, field)),
                "{name}"
            );
        }
    }

    /// Each id is parsed to its one canonical form before it is compared: a
    /// reference that names the right job in another written form (no
    /// dashes, upper case) is that job.
    #[test]
    fn a_job_in_another_written_form_is_the_same_job() {
        let mut r = records();
        let up = r
            .repness
            .manifest
            .as_mut()
            .unwrap()
            .upstream
            .as_mut()
            .unwrap();
        up.job_id = id(21).simple().to_string();
        up.root_job_id = id(20).to_string().to_uppercase();
        let folded = kmeans_of(&mut r)
            .record
            .as_mut()
            .unwrap()
            .folded_in
            .as_mut()
            .unwrap();
        folded.job_id = id(11).simple().to_string();
        seal(&mut r);
        assert_eq!(prove(r).unwrap().kmeans().job_id, id(21));
    }

    /// A part that could not be read is refused with its own reading's
    /// refusal, when the proof reaches it.
    #[test]
    fn a_part_not_read_is_refused_as_read() {
        let removed = Refusal::at(Reason::ResultRemoved, "pca_manifest");
        let mut r = records();
        pca_of(&mut r).manifest = Err(removed);
        assert_eq!(prove(r).map(|_| ()), Err(removed));
        let mut r = records();
        r.capture = Err(Refusal::of(Reason::PythonAbsent));
        assert_eq!(prove(r).map(|_| ()), Err(Refusal::of(Reason::PythonAbsent)));
        // The representativeness run's own record comes first.
        let mut r = records();
        r.repness.record.as_mut().unwrap().kind = MathKind::Kmeans.name().into();
        seal(&mut r);
        r.pca = Err(removed);
        assert_eq!(
            prove(r).map(|_| ()),
            Err(Refusal::at(Reason::DigestMismatch, "repness_run_record"))
        );
    }
}
