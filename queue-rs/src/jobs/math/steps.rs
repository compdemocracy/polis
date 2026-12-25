//! The three math steps the worker runs in process: the PCA, k-means and
//! representativeness of one Python update, each its own job, with
//! `polis-pca-kmeans`.
//!
//! **Reads only what admission bound.** A step reads its admission manifest
//! (`admission::Manifest`) and from it alone: the update's stored capture
//! (its moderated-out set and T), the chain's previous result or, for a
//! chain's first job, the seed (`seed_from_document` over Python's stored
//! PCA and clusters, put on the engine's axis by the library; a PCA chain
//! seeded again also reads the superseded chain's newest PCA result the
//! manifest binds, `Manifest::pca_start`, and starts its power iteration
//! from that result's components, as Python's restart does), and the
//! upstream job's result (k-means reads the PCA of the same update;
//! representativeness reads the k-means and, through the k-means run's own
//! record, the PCA whose order the votes are folded in). Every result is
//! checked against the output digest the manifest names. One first job
//! reads no seed for its k-means: a k-means chain begun cold
//! (`kmeans_start::begins_cold`, by the manifest and what the daemon was
//! told of the source of Python's updates, `JobContext::first_update`: only
//! at the first update of a source declared to compute it from empty state,
//! which only the controlled replays declare) computes that update from
//! nothing, exactly as the library's first update of a conversation does
//! (`polis_pca_kmeans::state::cold_kmeans`): no groups, no k, the smoother
//! as at a conversation's start, so its k and groups are its own; its PCA
//! still starts from the seed. With nothing declared (production) every
//! k-means chain starts from the seed. The votes up to T
//! come through the one votes reader (`crate::math::votes`), decoded by the
//! storage convention; nothing here states a vote's sign.
//!
//! **A seed after a gap is stored, not run.** The first PCA and k-means jobs
//! of a chain seeded again after updates passed over
//! (`Manifest::completes_a_seed`) store the seed itself as their result:
//! the document's centre and components over the fold's order, and its base
//! clusters and grouping at Python's k. Nothing is computed for that update;
//! the chain's next job computes the next one. The fold keeps the document's
//! comments as the first of its columns; a comment it appends (a vote at or
//! below T that committed after Python read) is aligned by comment id:
//! [`completed_pca`]. A k-means job whose previous result was stored by other
//! code without the fact `alternatives_unseeded` reads it again from its
//! chain's first job's own manifest (`store::root_manifest`).
//!
//! **Refuses a different multiset of votes.** A late vote with `created`
//! at or below T can commit between two steps' reads. A k-means or
//! representativeness step whose votes identity (T, the convention, the
//! row count and the SHA-256 over the rows) differs from its upstream
//! job's fails for good (`math_votes_identity_differs`), so the job is dead
//! and its chain stops with that reason; the next update starts again.
//!
//! **Read, release, compute.** `Step::read` runs on the worker's own
//! connection: the stored rows in one short read-only transaction, then the
//! votes in the reader's own read-only snapshot, each bounded by statement
//! and lock timeouts and committed before anything is computed. `Step::run`
//! computes on the step's thread with no connection at all. The finish
//! (`store::finish`) is then one short transaction.
//!
//! **What is stored.** The output is the library's stored form
//! (`polis_pca_kmeans::state`, schema `polis-math-state/1`: `write_pca`,
//! `write_kmeans`, `write_repness`), kept by `store::finish` as `bytea`,
//! never `jsonb`. The step's input row is its run record
//! (`polis-math.step-run/1`, canonical JSON): the manifest's digest, the
//! code digest, the votes identity and the results it read, so that a
//! downstream step can compare votes identities and a rerun of the same job
//! gives the same bytes.
//!
//! **The code identity** ([`code_digest`]): the SHA-256 over the source of
//! everything that decides a stored byte: the library's computation and
//! stored forms, polis-contracts' vote module, the votes reader, the
//! capture, the canonical JSON, the k-means start rule (`kmeans_start`)
//! and this file; and the `serde_json`
//! dependency line of each Cargo.toml in the steps' build that sets
//! `float_roundtrip` (this package's, polis-pca-kmeans' and
//! polis-contracts'): the seed's and the capture's floats are exact only
//! because serde_json reads every number correctly rounded, and a feature
//! is unified across the build, so any one of those lines keeps it on. Not
//! covered: the worker loop, admission, the due query, the Rust toolchain
//! and the dependencies' versions. The library's arithmetic is fixed-order
//! and uses no transcendental function: only `+`, `-`, `*`, `/`, `sqrt`
//! and `f64` to `f32` casts, each correctly rounded under IEEE 754, so
//! neither the toolchain nor the platform can move a bit; a test
//! (`serde_json_reads_every_float_correctly_rounded`) fails if the feature
//! is lost. A comment change in a covered file changes the digest.
use super::admission::{self, Manifest, Reseed, RootGap};
use super::kmeans_start;
use super::observe;
use super::store::{self, JobContext, Output};
use super::{MathKind, Read, Step, StepFailure, Steps};
use crate::math::canonical::canonical_json;
use crate::math::capture::Capture;
use crate::math::sha256_hex;
use crate::math::votes::{
    ReadLimits, VOTES_SCHEMA, VotesError, VotesIdentity, VotesRead, read_votes_up_to,
};
use polis_pca_kmeans::kmeans::{KmeansInput, Point, kmeans_update, vote_counts_before_moderation};
use polis_pca_kmeans::repness::{repness, unfold_groups};
use polis_pca_kmeans::state::{
    PcaOutput, cold_kmeans, read_kmeans, read_pca, write_kmeans, write_pca, write_repness,
};
use polis_pca_kmeans::{
    Pca, Pid, Seed, Tid, first_fold_rows, fold, pca, project, row_order_agrees, seed_from_document,
};
use postgres::{Client, IsolationLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

/// The schema of a step's run record (its stored input).
pub const RUN_SCHEMA: &str = "polis-math.step-run/1";

/// The source the code identity covers, by name, in this order.
const CODE: [(&str, &[u8]); 18] = [
    (
        "polis-pca-kmeans/src/lib.rs",
        include_bytes!("../../../polis-pca-kmeans/src/lib.rs"),
    ),
    (
        "polis-pca-kmeans/src/axis.rs",
        include_bytes!("../../../polis-pca-kmeans/src/axis.rs"),
    ),
    (
        "polis-pca-kmeans/src/fold.rs",
        include_bytes!("../../../polis-pca-kmeans/src/fold.rs"),
    ),
    (
        "polis-pca-kmeans/src/kmeans.rs",
        include_bytes!("../../../polis-pca-kmeans/src/kmeans.rs"),
    ),
    (
        "polis-pca-kmeans/src/order.rs",
        include_bytes!("../../../polis-pca-kmeans/src/order.rs"),
    ),
    (
        "polis-pca-kmeans/src/pca.rs",
        include_bytes!("../../../polis-pca-kmeans/src/pca.rs"),
    ),
    (
        "polis-pca-kmeans/src/repness.rs",
        include_bytes!("../../../polis-pca-kmeans/src/repness.rs"),
    ),
    (
        "polis-pca-kmeans/src/seed.rs",
        include_bytes!("../../../polis-pca-kmeans/src/seed.rs"),
    ),
    (
        "polis-pca-kmeans/src/silhouette.rs",
        include_bytes!("../../../polis-pca-kmeans/src/silhouette.rs"),
    ),
    (
        "polis-pca-kmeans/src/smoother.rs",
        include_bytes!("../../../polis-pca-kmeans/src/smoother.rs"),
    ),
    (
        "polis-pca-kmeans/src/state.rs",
        include_bytes!("../../../polis-pca-kmeans/src/state.rs"),
    ),
    (
        "polis-pca-kmeans/src/state/repness.rs",
        include_bytes!("../../../polis-pca-kmeans/src/state/repness.rs"),
    ),
    (
        "polis-contracts/src/votes.rs",
        include_bytes!("../../../polis-contracts/src/votes.rs"),
    ),
    ("src/math/votes.rs", include_bytes!("../../math/votes.rs")),
    (
        "src/math/capture.rs",
        include_bytes!("../../math/capture.rs"),
    ),
    (
        "src/math/canonical.rs",
        include_bytes!("../../math/canonical.rs"),
    ),
    (
        "src/jobs/math/kmeans_start.rs",
        include_bytes!("kmeans_start.rs"),
    ),
    ("src/jobs/math/steps.rs", include_bytes!("steps.rs")),
];

/// The manifests whose `serde_json` line the code identity covers: the
/// packages of the steps' build that turn on `float_roundtrip`.
const MANIFESTS: [(&str, &str); 3] = [
    ("Cargo.toml", include_str!("../../../Cargo.toml")),
    (
        "polis-pca-kmeans/Cargo.toml",
        include_str!("../../../polis-pca-kmeans/Cargo.toml"),
    ),
    (
        "polis-contracts/Cargo.toml",
        include_str!("../../../polis-contracts/Cargo.toml"),
    ),
];

/// A manifest's `serde_json` dependency line, trimmed (its features).
fn serde_json_line(manifest: &str) -> &str {
    manifest
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("serde_json"))
        .unwrap_or("")
}

/// The steps' code identity, stored in every result's `code_digest`: the
/// SHA-256 over each covered file's name, length and bytes, in order, then
/// over each manifest's name (with `#serde_json`), length and `serde_json`
/// line, in order.
pub fn code_digest() -> &'static str {
    static DIGEST: OnceLock<String> = OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut all = Vec::new();
        let mut add = |name: &str, bytes: &[u8]| {
            all.extend_from_slice(name.as_bytes());
            all.push(0);
            all.extend_from_slice(bytes.len().to_string().as_bytes());
            all.push(0);
            all.extend_from_slice(bytes);
        };
        for (name, bytes) in CODE {
            add(name, bytes);
        }
        for (name, manifest) in MANIFESTS {
            add(
                &format!("{name}#serde_json"),
                serde_json_line(manifest).as_bytes(),
            );
        }
        sha256_hex(&all)
    })
}

/// The three steps, with the votes reader's default limits.
pub fn built() -> Steps {
    let limits = ReadLimits::default();
    Steps::new()
        .with(Box::new(MathStep::new(MathKind::Pca, limits)))
        .with(Box::new(MathStep::new(MathKind::Kmeans, limits)))
        .with(Box::new(MathStep::new(MathKind::Repness, limits)))
}

/// A job a run record names: its id and its output digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultRef {
    pub job_id: String,
    pub output_sha256: String,
}

/// The votes identity as a run record keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VotesRef {
    pub schema: String,
    pub t: i64,
    pub storage_agree: i32,
    pub rows: u64,
    pub exact_duplicates: u64,
    pub sha256: String,
}

impl VotesRef {
    fn of(identity: &VotesIdentity) -> Self {
        Self {
            schema: VOTES_SCHEMA.into(),
            t: identity.t,
            storage_agree: identity.storage_agree,
            rows: identity.rows,
            exact_duplicates: identity.exact_duplicates,
            sha256: identity.sha256.clone(),
        }
    }
}

/// What a step read, stored as its input (`math_job_results.input_digest`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRecord {
    pub schema: String,
    pub kind: String,
    pub manifest_sha256: String,
    pub code_digest: String,
    pub votes: VotesRef,
    /// The chain's previous result read (PCA and k-means), or none.
    pub previous: Option<ResultRef>,
    /// The seed read for a chain's first job (PCA and k-means), or none.
    pub seed_sha256: Option<String>,
    /// The upstream result read (k-means: the PCA; representativeness: the
    /// k-means), or none.
    pub upstream: Option<ResultRef>,
    /// The PCA result whose row and column order the votes were folded in
    /// (k-means and representativeness), or none.
    pub folded_in: Option<ResultRef>,
}

impl RunRecord {
    pub fn bytes(&self) -> Vec<u8> {
        canonical_json(&serde_json::to_value(self).unwrap_or(Value::Null))
    }

    /// A stored run record, refused unless it is exactly the canonical bytes
    /// of one of this schema.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let r: Self = serde_json::from_slice(bytes).ok()?;
        (r.schema == RUN_SCHEMA && r.bytes() == bytes).then_some(r)
    }
}

/// Where a step starts: the chain's previous output, or the seed.
enum Start {
    Previous(ResultRef, Vec<u8>),
    Seed(String, Box<Seed>),
    /// Representativeness reads no previous result of its own.
    Nothing,
}

/// A result read with the reference it was checked against.
struct Got {
    at: ResultRef,
    output: Vec<u8>,
}

/// Everything one job read, handed to its computation.
struct Bound {
    manifest_sha256: String,
    skipped_updates: i64,
    moderated_out: BTreeSet<Tid>,
    /// The capture's `in-conv` list: Python's row order restricted to the
    /// participants its k-means saw at this update.
    python_in_conv: Vec<Pid>,
    /// A chain's first job after Python's state parted from the chain it
    /// replaces: the class the admission bound (`Manifest::reseed`).
    reseed: Option<Reseed>,
    /// A chain's first job seeded again after updates passed over
    /// (`Manifest::completes_a_seed`): the seed is stored as the result.
    completes: bool,
    /// k-means: the chain's first job, begun cold (`kmeans_start::begins_cold`:
    /// at the first update of a source declared to compute it from empty
    /// state): it computes from nothing, never from the seed.
    from_empty: bool,
    /// k-means: the chain's first job completed a seed after updates passed
    /// over, read from that job's manifest because the result this job
    /// continues from was stored by other code without the fact.
    unseeded: bool,
    /// k-means: whether the chain's PCA root completed a seed after updates
    /// passed over was not found within the read's bound
    /// (`RootGap::NotFound`), here or by the result this job continues from:
    /// read as `unseeded`, never as no gap (`observe::GAP_NOT_FOUND`).
    gap_not_found: bool,
    /// PCA and k-means: the chain holds a result of other code since this
    /// build last seeded it (the result this job continues from is one, or
    /// carries the fact), or this k-means chain's first job was admitted
    /// otherwise than this build admits it, or the result this job continues
    /// from (its previous result or its PCA start) is not at the update right
    /// before its own (`observe::OTHER_CODE`).
    other_code: bool,
    /// A PCA chain's first job seeded again: the superseded chain's newest
    /// PCA output (`Manifest::pca_start`), whose components start the
    /// power iteration.
    pca_start: Option<Vec<u8>>,
    votes: VotesRead,
    start: Start,
    upstream: Option<Got>,
    /// The PCA output the fold's order comes from (k-means: the upstream;
    /// representativeness: the PCA the k-means run read).
    folded_in: Option<Got>,
}

/// One of the three steps.
pub struct MathStep {
    kind: MathKind,
    limits: ReadLimits,
}

fn permanent(code: &str) -> StepFailure {
    StepFailure::permanent(code)
}

/// A seed after a gap stored as this update's PCA, over `matrix` (the fold
/// of this update's votes in the seed's order): the document's centre and
/// components, bit for bit, for every comment the document holds. The fold
/// keeps those comments as the first of its columns, in the document's
/// order, and appends any other comment voted on at or below T (a vote that
/// committed after Python read: Python's update does not hold it). Such a
/// comment is aligned by its id: its component values are 1.0 (0.0 in a
/// component that is all zeros), which is what the next update's power
/// iteration pads a comment added since with (`polis_pca_kmeans::pca`), so
/// the next update starts from exactly the vectors a chain that held the
/// document would; and its centre is the column's mean over this matrix, as
/// this update's PCA gives it (the centre depends on no start vector, and no
/// later update reads a stored one). A document with no PCA computed yet is
/// stored as it is: the next update starts cold, as Python's does.
fn completed_pca(matrix: &polis_pca_kmeans::Matrix, seed: &PcaOutput) -> Result<Pca, StepFailure> {
    let doc = &seed.pca;
    let n = seed.order.cols.len();
    let m = matrix.n_cols();
    // The fold's own rule (its order keeps the previous one's columns first):
    // a broken invariant, never a vote.
    if !matrix.cols().starts_with(&seed.order.cols) {
        return Err(permanent("math_fold_order_differs"));
    }
    if m == n || (doc.center.is_empty() && doc.comps.is_empty()) {
        return Ok(doc.clone());
    }
    let prefix = |values: &[f64]| -> Result<Vec<f64>, StepFailure> {
        values
            .get(..n)
            .map(<[f64]>::to_vec)
            .ok_or_else(|| permanent("math_seed_refused"))
    };
    let own = pca(matrix, &[]).center;
    let mut center = prefix(&doc.center)?;
    center.extend(own.iter().skip(n).copied());
    let comps = doc
        .comps
        .iter()
        .map(|c| {
            let pad = if c.iter().any(|x| *x != 0.0) {
                1.0
            } else {
                0.0
            };
            let mut aligned = prefix(c)?;
            aligned.resize(m, pad);
            Ok(aligned)
        })
        .collect::<Result<_, StepFailure>>()?;
    Ok(Pca { center, comps })
}

/// Aligns a superseded PCA result's components from `from.order.cols` to
/// `target_cols`, padding new comments with `1.0` to match `pca`'s warm-start
/// padding. Leaves all-zero components empty so `pca` still takes its
/// cold-start draw instead of warming from padded `1.0`s.
fn align_pca_start(from: &PcaOutput, target_cols: &[Tid]) -> Vec<Vec<f64>> {
    let at: BTreeMap<Tid, usize> = from
        .order
        .cols
        .iter()
        .enumerate()
        .map(|(i, &tid)| (tid, i))
        .collect();
    from.pca
        .comps
        .iter()
        .map(|comp| {
            if !comp.iter().any(|x| *x != 0.0) {
                return Vec::new();
            }
            target_cols
                .iter()
                .map(|tid| {
                    at.get(tid)
                        .and_then(|&i| comp.get(i).copied())
                        .unwrap_or(1.0)
                })
                .collect()
        })
        .collect()
}

impl MathStep {
    pub fn new(kind: MathKind, limits: ReadLimits) -> Self {
        assert!(
            matches!(kind, MathKind::Pca | MathKind::Kmeans | MathKind::Repness),
            "MathStep is the PCA, k-means or representativeness step"
        );
        Self { kind, limits }
    }

    /// The stored rows the manifest names, in one bounded read-only
    /// transaction; then the votes up to T in the reader's own snapshot.
    fn bind(&self, db: &mut Client, job: &JobContext) -> Result<Bound, StepFailure> {
        let m =
            Manifest::parse(job.manifest()).map_err(|_| permanent("math_manifest_unreadable"))?;
        if m.kind != job.kind().name()
            || job.kind() != self.kind
            || m.zid != job.zid()
            || m.chain_key != job.chain_key().as_str()
            || m.capture.math_tick != job.order_key()
        {
            return Err(permanent("math_manifest_mismatch"));
        }
        let (env, zid) = (job.env(), job.zid());
        let reads = |e: postgres::Error| {
            let _ = e;
            StepFailure::retry("math_reads_failed")
        };
        let mut tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .read_only(true)
            .start()
            .map_err(reads)?;
        tx.batch_execute(store::BOUNDS).map_err(reads)?;
        let result = |tx: &mut postgres::Transaction<'_>,
                      job_id: &str,
                      sha: &str,
                      missing: &'static str,
                      differs: &'static str|
         -> Result<(store::ResultRow, ResultRef), StepFailure> {
            let id =
                uuid::Uuid::parse_str(job_id).map_err(|_| permanent("math_manifest_unreadable"))?;
            let row = store::result(tx, env, id)
                .map_err(|_| StepFailure::retry("math_reads_failed"))?
                .ok_or_else(|| permanent(missing))?;
            if row.output_sha256 != sha || sha256_hex(&row.output) != sha {
                return Err(permanent(differs));
            }
            let at = ResultRef {
                job_id: job_id.to_owned(),
                output_sha256: sha.to_owned(),
            };
            Ok((row, at))
        };
        let input = |tx: &mut postgres::Transaction<'_>, digest: &str| {
            store::input(tx, env, zid, digest).map_err(|_| StepFailure::retry("math_reads_failed"))
        };
        let capture_bytes =
            input(&mut tx, &m.capture.sha256)?.ok_or_else(|| permanent("math_capture_missing"))?;
        // A k-means chain seeded after updates passed over carries the fact
        // from result to result (`observe::ALTERNATIVES_UNSEEDED`). A result
        // stored by other code (another build ran the chain's jobs between
        // two of this one's) may have dropped it: then it is read again from
        // the chain's first job's own manifest, which every build leaves as
        // it is and which stays while the chain does (`store::root_manifest`).
        let mut unseeded = false;
        let mut from_empty = false;
        let mut gap_not_found = false;
        let mut other_code = false;
        let root_gap = |tx: &mut postgres::Transaction<'_>, key: &str, root: uuid::Uuid| {
            admission::root_gap(tx, env, zid, key, root)
                .map_err(|_| StepFailure::retry("math_reads_failed"))
        };
        // The result a job continues from (`previous`, or a PCA chain's
        // `pca_start`) is at the update right before this job's, or an
        // update of the conversation lies between that no link of the chain
        // holds. This build never binds such a link: an update passed over
        // seeds the chain again, and a seed after a gap binds no start
        // (`admission`). So another build admitted it, whatever code digest
        // and skip count the rows carry, and what the chain held at the
        // update passed over is not known: `other_code`, from this job on.
        let crosses_a_missing_update =
            |row: &store::ResultRow| row.order_key < m.capture.math_tick - 1;
        let start = if self.kind == MathKind::Repness {
            Start::Nothing
        } else if let Some(p) = &m.previous {
            let (row, at) = result(
                &mut tx,
                &p.job_id,
                &p.output_sha256,
                "math_previous_missing",
                "math_previous_mismatch",
            )?;
            // Other code's result, or one after it: what that code carried
            // is not known, until this build seeds the chain again.
            other_code = row.code_digest != code_digest()
                || row.facts[observe::OTHER_CODE] == true
                || crosses_a_missing_update(&row);
            if self.kind == MathKind::Kmeans {
                gap_not_found = row.facts[observe::GAP_NOT_FOUND] == true;
            }
            if self.kind == MathKind::Kmeans
                && row.facts[observe::ALTERNATIVES_UNSEEDED] != true
                && row.code_digest != code_digest()
            {
                match root_gap(&mut tx, job.chain_key().as_str(), job.root_job_id())? {
                    RootGap::Gap { .. } => unseeded = true,
                    RootGap::NotFound => gap_not_found = true,
                    RootGap::None => {}
                }
            }
            Start::Previous(at, row.output)
        } else if let Some(s) = &m.seed {
            let bytes = input(&mut tx, &s.sha256)?.ok_or_else(|| permanent("math_seed_missing"))?;
            let doc: Value =
                serde_json::from_slice(&bytes).map_err(|_| permanent("math_seed_refused"))?;
            let seed = seed_from_document(&doc).map_err(|_| permanent("math_seed_refused"))?;
            from_empty =
                self.kind == MathKind::Kmeans && kmeans_start::begins_cold(&m, job.first_update());
            Start::Seed(s.sha256.clone(), Box::new(seed))
        } else {
            return Err(permanent("math_manifest_unreadable"));
        };
        let pca_start = match &m.pca_start {
            Some(p) if self.kind == MathKind::Pca => {
                let (row, _) = result(
                    &mut tx,
                    &p.job_id,
                    &p.output_sha256,
                    "math_pca_start_missing",
                    "math_pca_start_mismatch",
                )?;
                other_code = other_code || crosses_a_missing_update(&row);
                Some(row.output)
            }
            Some(_) => return Err(permanent("math_manifest_mismatch")),
            None => None,
        };
        let (mut upstream, mut upstream_votes, mut folded_in) = (None, None, None);
        if self.kind != MathKind::Pca {
            let u = m
                .upstream
                .as_ref()
                .ok_or_else(|| permanent("math_manifest_mismatch"))?;
            let (row, at) = result(
                &mut tx,
                &u.job_id,
                &u.output_sha256,
                "math_upstream_missing",
                "math_upstream_mismatch",
            )?;
            let record = match &row.input_digest {
                Some(d) => input(&mut tx, d)?.and_then(|b| RunRecord::parse(&b)),
                None => None,
            }
            .ok_or_else(|| permanent("math_upstream_run_missing"))?;
            upstream_votes = Some(record.votes.clone());
            // A k-means chain's first job admitted after its PCA chain's
            // first update that does not complete a seed: the admission found
            // no gap at the PCA root, or did not find the root's admission
            // within its bound and could not say so (`admission`). The root's
            // gap is read again here, in this read-only transaction; not
            // found, the chain's results carry `gap_not_found`, never no gap.
            // Found, this admission did not complete the seed this build's
            // would have (another build admitted it): `other_code`. Under
            // the PCA chain's first job itself, its own facts say whether it
            // completed a seed after a gap.
            if self.kind == MathKind::Kmeans && m.previous.is_none() && !m.completes_a_seed() {
                if row.job_id == row.root_job_id {
                    let pca_root = observe::PastUpdate::of_facts(true, &row.facts);
                    other_code = observe::completed_a_seed(&pca_root);
                } else {
                    match root_gap(&mut tx, row.chain_key.as_str(), row.root_job_id)? {
                        RootGap::NotFound => gap_not_found = true,
                        RootGap::Gap { .. } => other_code = true,
                        RootGap::None => {}
                    }
                }
            }
            let got = Got {
                at,
                output: row.output,
            };
            if self.kind == MathKind::Kmeans {
                folded_in = Some(Got {
                    at: got.at.clone(),
                    output: got.output.clone(),
                });
            } else {
                let p = record
                    .folded_in
                    .as_ref()
                    .ok_or_else(|| permanent("math_upstream_run_missing"))?;
                let (row, at) = result(
                    &mut tx,
                    &p.job_id,
                    &p.output_sha256,
                    "math_pca_missing",
                    "math_pca_mismatch",
                )?;
                folded_in = Some(Got {
                    at,
                    output: row.output,
                });
            }
            upstream = Some(got);
        }
        tx.commit().map_err(reads)?;
        let capture = Capture::from_stored(&capture_bytes)
            .map_err(|_| permanent("math_capture_unreadable"))?;
        if capture.digest() != m.capture.sha256
            || capture.math_tick() != m.capture.math_tick
            || capture.t() != m.capture.t
            || capture.zid() != zid
        {
            return Err(permanent("math_capture_mismatch"));
        }
        let votes = read_votes_up_to(db, zid, m.capture.t, &self.limits).map_err(|e| match e {
            VotesError::Undecodable { .. } => permanent("math_votes_undecodable"),
            _ => StepFailure::retry("math_votes_unreadable"),
        })?;
        if votes.identity.storage_agree != m.storage_agree {
            return Err(permanent("math_votes_convention_differs"));
        }
        if let Some(theirs) = &upstream_votes
            && *theirs != VotesRef::of(&votes.identity)
        {
            return Err(permanent("math_votes_identity_differs"));
        }
        Ok(Bound {
            manifest_sha256: sha256_hex(job.manifest()),
            skipped_updates: m.skipped_updates,
            moderated_out: capture.moderated_out().clone(),
            python_in_conv: capture.in_conv_order().to_vec(),
            reseed: m.reseed,
            completes: m.completes_a_seed(),
            from_empty,
            unseeded,
            gap_not_found,
            other_code,
            pca_start,
            votes,
            start,
            upstream,
            folded_in,
        })
    }

    /// The computation: no connection, no clock, no file.
    fn compute(&self, b: Bound) -> Result<Output, StepFailure> {
        let votes = &b.votes.votes;
        let (previous, seed_sha256) = match &b.start {
            Start::Previous(at, _) => (Some(at.clone()), None),
            Start::Seed(sha, _) => (None, Some(sha.clone())),
            Start::Nothing => (None, None),
        };
        let record = RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: self.kind.name().into(),
            manifest_sha256: b.manifest_sha256.clone(),
            code_digest: code_digest().into(),
            votes: VotesRef::of(&b.votes.identity),
            previous,
            seed_sha256,
            upstream: b.upstream.as_ref().map(|g| g.at.clone()),
            folded_in: b.folded_in.as_ref().map(|g| g.at.clone()),
        };
        let mut facts = json!({
            "votes": b.votes.identity.rows,
            "skipped_updates": b.skipped_updates,
        });
        if b.other_code {
            facts[observe::OTHER_CODE] = json!(true);
        }
        let stored = |e: polis_pca_kmeans::state::StateError| {
            let _ = e;
            permanent("math_output_refused")
        };
        let folded =
            |g: &Option<Got>| -> Result<(PcaOutput, polis_pca_kmeans::Matrix), StepFailure> {
                let g = g
                    .as_ref()
                    .ok_or_else(|| permanent("math_manifest_mismatch"))?;
                let p = read_pca(&g.output).map_err(|_| permanent("math_upstream_unreadable"))?;
                let matrix = fold(&p.order, votes, &b.moderated_out);
                // The same votes in the PCA's own order give the PCA's matrix:
                // nothing new is appended. The votes identity was checked
                // equal in the read, so this is a broken invariant (a PCA
                // result whose order does not cover its own votes), never a
                // late vote: its own code.
                if matrix.order() != &p.order {
                    return Err(permanent("math_fold_order_differs"));
                }
                Ok((p, matrix))
            };
        let output = match self.kind {
            MathKind::Pca => {
                let previous = match b.start {
                    Start::Previous(_, bytes) => {
                        read_pca(&bytes).map_err(|_| permanent("math_previous_unreadable"))?
                    }
                    Start::Seed(_, seed) => {
                        // The seed's rows are Python's in-conv list; the
                        // first fold takes the whole read order when the
                        // list follows it (polis_pca_kmeans::seed).
                        let mut first = seed.pca;
                        first.order.rows = first_fold_rows(&first.order.rows, votes);
                        first
                    }
                    Start::Nothing => return Err(permanent("math_manifest_mismatch")),
                };
                let matrix = fold(&previous.order, votes, &b.moderated_out);
                // A seed after a gap is Python's finished result: its centre
                // and components are stored as they are, over the matrix's
                // order, and no iteration runs; a comment the document does
                // not hold is aligned by its id (`completed_pca`).
                // After any other re-seed the iteration starts where
                // Python's did: from the components the superseded chain last
                // stored, aligned from that chain's column order to this
                // matrix's.
                let this = match &b.pca_start {
                    _ if b.completes => completed_pca(&matrix, &previous)?,
                    Some(bytes) => {
                        let from =
                            read_pca(bytes).map_err(|_| permanent("math_pca_start_unreadable"))?;
                        let start = align_pca_start(&from, matrix.cols());
                        pca(&matrix, &start)
                    }
                    None => pca(&matrix, &previous.pca.comps),
                };
                if let Some(class) = b.reseed {
                    facts["reseed"] = json!(class.name());
                }
                facts["rows"] = json!(matrix.n_rows());
                facts["comments"] = json!(matrix.n_cols());
                // Whether the k-means of this update takes its participants
                // in Python's order (the comparison reads it: an update whose
                // order differs is not held to Python's k and groups).
                facts["row_order"] = json!(if row_order_agrees(matrix.rows(), &b.python_in_conv) {
                    "agrees"
                } else {
                    "differs"
                });
                write_pca(&PcaOutput {
                    pca: this,
                    order: matrix.into_order(),
                })
                .map_err(stored)?
            }
            MathKind::Kmeans => {
                let (p, matrix) = folded(&b.folded_in)?;
                let previous = match b.start {
                    Start::Previous(_, bytes) => {
                        read_kmeans(&bytes).map_err(|_| permanent("math_previous_unreadable"))?
                    }
                    // A chain begun cold (at the first update of a source
                    // declared to compute it from empty state) computes it
                    // from nothing, as Python did: the seed's groups and its
                    // count of 1 are not read.
                    // After a rebuild Python's smoother starts cold: the
                    // seed counts the stored choice as it does. After a
                    // parting, a pending switch the document cannot show
                    // is lost (polis_pca_kmeans::seed, the module's notes).
                    Start::Seed(_, seed) => match b.reseed {
                        _ if b.from_empty => cold_kmeans(),
                        Some(Reseed::Rebuilt) if !b.completes => seed.after_rebuild().kmeans,
                        _ => seed.kmeans,
                    },
                    Start::Nothing => return Err(permanent("math_manifest_mismatch")),
                };
                if let Some(class) = b.reseed {
                    facts["reseed"] = json!(class.name());
                }
                if b.unseeded {
                    facts[observe::ALTERNATIVES_UNSEEDED] = json!(true);
                }
                if b.gap_not_found {
                    facts[observe::GAP_NOT_FOUND] = json!(true);
                }
                // A seed after a gap is Python's finished result: its base
                // clusters and its grouping at Python's k, stored as they
                // are; nothing is computed for its update.
                if b.completes {
                    facts["chosen_k"] = json!(previous.chosen_k);
                    facts["in_conv"] = json!(previous.state.in_conv.len());
                    facts["groups"] = json!(previous.group_clusters.len());
                    return Ok(Output {
                        output: write_kmeans(&previous).map_err(stored)?,
                        input: Some(record.bytes()),
                        facts,
                        code_digest: code_digest().into(),
                    });
                }
                let proj: Vec<(Pid, Point)> = matrix
                    .rows()
                    .iter()
                    .copied()
                    .zip(project(&matrix, &p.pca))
                    .collect();
                // Before moderation, from the votes: never from the matrix.
                let counts = vote_counts_before_moderation(matrix.rows(), votes);
                let out = kmeans_update(
                    &KmeansInput {
                        proj: &proj,
                        vote_counts: &counts,
                        n_comments: matrix.n_cols(),
                    },
                    &previous.state,
                );
                facts["chosen_k"] = json!(out.chosen_k);
                facts["in_conv"] = json!(out.state.in_conv.len());
                facts["groups"] = json!(out.group_clusters.len());
                write_kmeans(&out).map_err(stored)?
            }
            MathKind::Repness => {
                let k = b
                    .upstream
                    .as_ref()
                    .ok_or_else(|| permanent("math_manifest_mismatch"))?;
                let k =
                    read_kmeans(&k.output).map_err(|_| permanent("math_upstream_unreadable"))?;
                let (_, matrix) = folded(&b.folded_in)?;
                let groups = unfold_groups(&k.group_clusters, &k.state.base_clusters)
                    .map_err(|_| permanent("math_repness_refused"))?;
                let r = repness(&matrix, &groups, &b.moderated_out)
                    .map_err(|_| permanent("math_repness_refused"))?;
                facts["groups"] = json!(groups.len());
                facts["consensus_agree"] = json!(r.consensus.agree.len());
                facts["consensus_disagree"] = json!(r.consensus.disagree.len());
                write_repness(&r).map_err(stored)?
            }
            MathKind::RoutingWeights | MathKind::VoteFactors => {
                return Err(permanent("math_kind_without_step"));
            }
        };
        Ok(Output {
            output,
            input: Some(record.bytes()),
            facts,
            code_digest: code_digest().into(),
        })
    }
}

impl Step for MathStep {
    fn kind(&self) -> MathKind {
        self.kind
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.bind(db, job).map(Read::of)
    }

    fn run(&self, _job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        let bound = read
            .take::<Bound>()
            .ok_or_else(|| permanent("math_step_read_missing"))?;
        self.compute(bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use polis_pca_kmeans::{Order, Pca, Vote, VoteChoice};

    #[test]
    fn the_code_digest_is_a_sha256_and_covers_this_file() {
        let d = code_digest();
        assert_eq!(d.len(), 64);
        assert!(store::check_code_digest(d).is_ok());
        assert!(
            CODE.iter()
                .any(|(name, _)| *name == "src/jobs/math/steps.rs")
        );
        assert!(CODE.iter().all(|(_, bytes)| !bytes.is_empty()));
    }

    #[test]
    fn the_code_digest_covers_each_manifests_float_roundtrip_line() {
        for (name, manifest) in MANIFESTS {
            let line = serde_json_line(manifest);
            assert!(line.contains("float_roundtrip"), "{name}: {line:?}");
        }
    }

    /// The seed's and the capture's floats are exact only if serde_json
    /// reads every number correctly rounded (`float_roundtrip`); without it
    /// a share of seventeen-digit numbers comes back one unit in the last
    /// place off. Twenty thousand bit patterns from a fixed generator, each
    /// written as Python writes a float (the shortest text that reads back
    /// to it) and with seventeen significant digits, must read back to
    /// their own bits through `Value`, the way the seed reads them.
    #[test]
    fn serde_json_reads_every_float_correctly_rounded() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };
        let mut checked = 0;
        while checked < 20_000 {
            let x = f64::from_bits(next());
            if !x.is_finite() {
                continue;
            }
            for text in [format!("{x:?}"), format!("{x:.16e}")] {
                let back = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v.as_f64());
                assert_eq!(
                    back.map(f64::to_bits),
                    Some(x.to_bits()),
                    "{text} read back as {back:?}"
                );
            }
            checked += 1;
        }
    }

    #[test]
    fn the_built_steps_are_the_three_kinds() {
        let steps = built();
        for kind in [MathKind::Pca, MathKind::Kmeans, MathKind::Repness] {
            assert!(steps.get(kind).is_some(), "{}", kind.name());
        }
        assert!(steps.get(MathKind::RoutingWeights).is_none());
    }

    #[test]
    fn a_run_record_is_read_back_only_from_its_canonical_bytes() {
        let r = RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: "math_pca".into(),
            manifest_sha256: "a".repeat(64),
            code_digest: code_digest().into(),
            votes: VotesRef {
                schema: VOTES_SCHEMA.into(),
                t: 7,
                storage_agree: polis_pca_kmeans::votes::StorageConvention::CURRENT.agree,
                rows: 3,
                exact_duplicates: 0,
                sha256: "b".repeat(64),
            },
            previous: None,
            seed_sha256: Some("c".repeat(64)),
            upstream: None,
            folded_in: None,
        };
        let bytes = r.bytes();
        assert_eq!(RunRecord::parse(&bytes), Some(r));
        let mut spaced = b" ".to_vec();
        spaced.extend_from_slice(&bytes);
        assert_eq!(RunRecord::parse(&spaced), None);
    }

    fn test_votes_read(votes: Vec<Vote>) -> VotesRead {
        VotesRead {
            identity: VotesIdentity {
                t: 1_000,
                storage_agree: polis_pca_kmeans::votes::StorageConvention::CURRENT.agree,
                rows: votes.len() as u64,
                exact_duplicates: 0,
                sha256: "0".repeat(64),
            },
            votes,
        }
    }

    fn matrix_votes(include_t4: bool) -> Vec<Vote> {
        use VoteChoice::{Agree, Disagree, Pass};
        let rows: [[VoteChoice; 5]; 6] = [
            [Agree, Agree, Agree, Agree, Agree],
            [Agree, Agree, Agree, Agree, Pass],
            [Disagree, Disagree, Disagree, Disagree, Disagree],
            [Disagree, Disagree, Disagree, Disagree, Pass],
            [Agree, Agree, Disagree, Disagree, Agree],
            [Disagree, Disagree, Agree, Agree, Disagree],
        ];
        let cols = if include_t4 { 5 } else { 4 };
        let mut out = Vec::new();
        let mut created = 100;
        for col in 0..cols {
            for (row, choices) in rows.iter().enumerate() {
                created += 1;
                out.push(Vote {
                    pid: Pid(row as i32),
                    tid: Tid(col as i32),
                    choice: choices[col],
                    created,
                });
            }
        }
        out
    }

    fn reseed_pca_step(
        seed_cols: &[i32],
        votes: Vec<Vote>,
        pca_start: Vec<u8>,
    ) -> Result<PcaOutput, StepFailure> {
        let seed_doc = json!({
            "tids": seed_cols,
            "pca": {
                "center": vec![0.0; seed_cols.len()],
                "comps": [vec![1.0; seed_cols.len()], vec![1.0; seed_cols.len()]],
            },
            "in-conv": [0, 1, 2, 3, 4, 5],
        });
        let Ok(seed) = seed_from_document(&seed_doc) else {
            panic!("the test seed document must parse");
        };
        let bound = Bound {
            manifest_sha256: "a".repeat(64),
            skipped_updates: 0,
            moderated_out: BTreeSet::new(),
            python_in_conv: (0..6).map(Pid).collect(),
            reseed: Some(Reseed::Rebuilt),
            completes: false,
            from_empty: false,
            unseeded: false,
            gap_not_found: false,
            other_code: false,
            pca_start: Some(pca_start),
            votes: test_votes_read(votes),
            start: Start::Seed("b".repeat(64), Box::new(seed)),
            upstream: None,
            folded_in: None,
        };
        let step = MathStep::new(MathKind::Pca, ReadLimits::default());
        let out = step.compute(bound)?;
        match read_pca(&out.output) {
            Ok(parsed) => Ok(parsed),
            Err(e) => panic!("step output must parse as PcaOutput: {e}"),
        }
    }

    /// A PCA chain's first job seeded again after two updates passed over,
    /// from a document over `seed_cols`: what it stored, and the seed.
    fn completed_pca_step(
        seed_cols: &[i32],
        votes: Vec<Vote>,
    ) -> (Result<PcaOutput, StepFailure>, Seed) {
        let n = seed_cols.len();
        let seed_doc = json!({
            "tids": seed_cols,
            "pca": {
                "center": (0..n).map(|i| 0.125 * i as f64 - 0.25).collect::<Vec<_>>(),
                "comps": [
                    (0..n).map(|i| 0.5 - 0.0625 * i as f64).collect::<Vec<_>>(),
                    (0..n).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect::<Vec<_>>(),
                ],
            },
            "in-conv": [0, 1, 2, 3, 4, 5],
        });
        let Ok(seed) = seed_from_document(&seed_doc) else {
            panic!("the test seed document must parse");
        };
        let bound = Bound {
            manifest_sha256: "a".repeat(64),
            skipped_updates: 2,
            moderated_out: BTreeSet::new(),
            python_in_conv: (0..6).map(Pid).collect(),
            reseed: Some(Reseed::Parted),
            completes: true,
            from_empty: false,
            unseeded: false,
            gap_not_found: false,
            other_code: false,
            pca_start: None,
            votes: test_votes_read(votes),
            start: Start::Seed("b".repeat(64), Box::new(seed.clone())),
            upstream: None,
            folded_in: None,
        };
        let step = MathStep::new(MathKind::Pca, ReadLimits::default());
        let got = step.compute(bound).map(|out| match read_pca(&out.output) {
            Ok(parsed) => parsed,
            Err(e) => panic!("step output must parse as PcaOutput: {e}"),
        });
        (got, seed)
    }

    #[test]
    fn a_seed_completed_after_a_gap_stores_the_documents_pca_as_it_is() {
        let (got, seed) = completed_pca_step(&[2, 3, 0, 1], matrix_votes(false));
        let Ok(got) = got else {
            panic!("a completed seed must be stored");
        };
        // The document's centre and components, bit for bit: no iteration ran.
        assert_eq!(got.pca, seed.pca.pca);
        assert_eq!(comp_bits(&got.pca.comps), comp_bits(&seed.pca.pca.comps));
        // Over the fold's order: the document's columns, and every row.
        assert_eq!(got.order.cols, vec![Tid(2), Tid(3), Tid(0), Tid(1)]);
        assert_eq!(got.order.rows, (0..6).map(Pid).collect::<Vec<_>>());
    }

    /// A vote at or below T on a comment Python's update does not hold
    /// (committed after Python read): the seed is still stored, the
    /// document's values bit for bit for its comments, the new comment
    /// aligned by its id, and the next update's PCA from it is bit for bit
    /// the one from the document's own components.
    #[test]
    fn a_seed_completed_after_a_gap_aligns_a_comment_the_document_does_not_hold() {
        let (got, seed) = completed_pca_step(&[2, 3, 0, 1], matrix_votes(true));
        let Ok(got) = got else {
            panic!("a completed seed with a comment the document lacks must be stored");
        };
        let doc = &seed.pca.pca;
        assert_eq!(got.order.cols, vec![Tid(2), Tid(3), Tid(0), Tid(1), Tid(4)]);
        assert_eq!(got.pca.center[..4], doc.center[..]);
        assert_eq!(
            comp_bits(
                &got.pca
                    .comps
                    .iter()
                    .map(|c| c[..4].to_vec())
                    .collect::<Vec<_>>()
            ),
            comp_bits(&doc.comps)
        );
        assert!(got.pca.comps.iter().all(|c| c[4] == 1.0));
        // The new comment's centre is this matrix's column mean.
        let matrix = fold(&got.order, &matrix_votes(true), &BTreeSet::new());
        assert_eq!(got.pca.center[4], pca(&matrix, &[]).center[4]);
        // The next update: one more vote on a comment new to both.
        let mut next = matrix_votes(true);
        next.push(Vote {
            pid: Pid(0),
            tid: Tid(9),
            choice: VoteChoice::Agree,
            created: 1_000,
        });
        let next = fold(&got.order, &next, &BTreeSet::new());
        let from_stored = pca(&next, &got.pca.comps);
        let from_document = pca(&next, &doc.comps);
        assert_eq!(from_stored, from_document);
        assert_eq!(
            comp_bits(&from_stored.comps),
            comp_bits(&from_document.comps)
        );
        // A component of zeros stays zeros, so the next update starts cold
        // from it as from the document's.
        let zeros = PcaOutput {
            pca: Pca {
                center: doc.center.clone(),
                comps: vec![vec![0.0; 4], doc.comps[1].clone()],
            },
            order: seed.pca.order.clone(),
        };
        let wide = fold(&got.order, &matrix_votes(true), &BTreeSet::new());
        let Ok(aligned) = completed_pca(&wide, &zeros) else {
            panic!("aligned");
        };
        assert_eq!(aligned.comps[0], vec![0.0; 5]);
        assert_eq!(
            pca(&next, &aligned.comps).comps,
            pca(&next, &zeros.pca.comps).comps
        );
        // Nothing computed yet: stored as it is.
        let empty = PcaOutput {
            pca: Pca {
                center: vec![],
                comps: vec![],
            },
            order: seed.pca.order.clone(),
        };
        assert_eq!(completed_pca(&wide, &empty), Ok(empty.pca));
    }

    fn comp_bits(comps: &[Vec<f64>]) -> Vec<Vec<u64>> {
        comps
            .iter()
            .map(|c| c.iter().map(|x| x.to_bits()).collect())
            .collect()
    }

    #[test]
    fn reseed_aligns_pca_start_to_matrix_column_order_and_pads_new_comments() {
        let base_votes = matrix_votes(false);
        let from_order = Order {
            rows: (0..6).map(Pid).collect(),
            cols: vec![Tid(0), Tid(1), Tid(2), Tid(3)],
        };
        let from_matrix = fold(&from_order, &base_votes, &BTreeSet::new());
        let from_pca = pca(
            &from_matrix,
            &[vec![0.5, 0.5, 0.5, 0.5], vec![0.5, 0.5, -0.5, -0.5]],
        );
        let from = PcaOutput {
            pca: from_pca,
            order: from_matrix.into_order(),
        };
        let Ok(from_bytes) = write_pca(&from) else {
            panic!("from PcaOutput must serialize");
        };

        // Re-seed with the two halves of the columns swapped and a new comment (Tid 4).
        let reseed_votes = matrix_votes(true);
        let Ok(got) = reseed_pca_step(&[2, 3, 0, 1], reseed_votes.clone(), from_bytes) else {
            panic!("re-seeded PCA step must succeed");
        };
        assert_eq!(got.order.cols, vec![Tid(2), Tid(3), Tid(0), Tid(1), Tid(4)]);

        let target_order = Order {
            rows: (0..6).map(Pid).collect(),
            cols: vec![Tid(2), Tid(3), Tid(0), Tid(1)],
        };
        let expected_matrix = fold(&target_order, &reseed_votes, &BTreeSet::new());
        let aligned_starts: Vec<Vec<f64>> = from
            .pca
            .comps
            .iter()
            .map(|c| vec![c[2], c[3], c[0], c[1], 1.0])
            .collect();
        let expected = pca(&expected_matrix, &aligned_starts);

        let pc2_dot: f64 = got.pca.comps[1]
            .iter()
            .zip(&expected.comps[1])
            .map(|(a, b)| a * b)
            .sum();
        assert!(
            pc2_dot > 0.99,
            "PC2 sign flipped or diverged on re-seed: dot={pc2_dot}, got={:?}, expected={:?}",
            got.pca.comps[1],
            expected.comps[1]
        );
        assert_eq!(comp_bits(&got.pca.comps), comp_bits(&expected.comps));
    }

    #[test]
    fn reseed_pca_start_handles_omitted_columns_cold_starts_rank_one_and_malformed_bytes() {
        let reseed_votes = matrix_votes(true);
        let target_order = Order {
            rows: (0..6).map(Pid).collect(),
            cols: vec![Tid(2), Tid(3), Tid(0), Tid(1)],
        };
        let expected_matrix = fold(&target_order, &reseed_votes, &BTreeSet::new());

        // 1. Column in `from.order.cols` (Tid 99) absent from `matrix.cols()` is omitted;
        //    remaining columns align by Tid and new comment Tid 4 pads with 1.0.
        let with_extra = PcaOutput {
            pca: Pca {
                center: vec![0.0; 5],
                comps: vec![
                    vec![0.9, 0.5, 0.5, 0.5, 0.5],
                    vec![-0.9, 0.5, 0.5, -0.5, -0.5],
                ],
            },
            order: Order {
                rows: (0..6).map(Pid).collect(),
                cols: vec![Tid(99), Tid(0), Tid(1), Tid(2), Tid(3)],
            },
        };
        let Ok(extra_bytes) = write_pca(&with_extra) else {
            panic!("with_extra must serialize");
        };
        let Ok(got_extra) = reseed_pca_step(&[2, 3, 0, 1], reseed_votes.clone(), extra_bytes)
        else {
            panic!("omitted-column re-seed must succeed");
        };
        let expected_extra = pca(
            &expected_matrix,
            &[
                vec![0.5, 0.5, 0.5, 0.5, 1.0],
                vec![-0.5, -0.5, 0.5, 0.5, 1.0],
            ],
        );
        assert_eq!(
            comp_bits(&got_extra.pca.comps),
            comp_bits(&expected_extra.comps)
        );

        // 2. All-zero `pca_start` (empty matrix and zero-variance 1-column) stays cold,
        //    never promoted into a 1.0-padded warm start.
        let expected_cold = pca(&expected_matrix, &[]);
        for zero_from in [
            PcaOutput {
                pca: Pca {
                    center: vec![0.0],
                    comps: vec![vec![0.0], vec![0.0]],
                },
                order: Order::default(),
            },
            PcaOutput {
                pca: Pca {
                    center: vec![1.0],
                    comps: vec![vec![0.0]],
                },
                order: Order {
                    rows: vec![Pid(0)],
                    cols: vec![Tid(0)],
                },
            },
        ] {
            let Ok(zero_bytes) = write_pca(&zero_from) else {
                panic!("zero_from must serialize");
            };
            let Ok(got_cold) = reseed_pca_step(&[2, 3, 0, 1], reseed_votes.clone(), zero_bytes)
            else {
                panic!("all-zero pca_start re-seed must succeed");
            };
            assert_eq!(
                comp_bits(&got_cold.pca.comps),
                comp_bits(&expected_cold.comps)
            );
        }

        // 3. Single-component (rank-1) `from` aligns PC1 and leaves PC2 cold.
        let rank_one = PcaOutput {
            pca: Pca {
                center: vec![0.0; 4],
                comps: vec![vec![0.1, 0.2, 0.6, 0.8]],
            },
            order: Order {
                rows: vec![Pid(0)],
                cols: vec![Tid(0), Tid(1), Tid(2), Tid(3)],
            },
        };
        let Ok(rank_one_bytes) = write_pca(&rank_one) else {
            panic!("rank_one must serialize");
        };
        let Ok(got_rank_one) = reseed_pca_step(&[2, 3, 0, 1], reseed_votes.clone(), rank_one_bytes)
        else {
            panic!("rank-1 pca_start re-seed must succeed");
        };
        let expected_rank_one = pca(&expected_matrix, &[vec![0.6, 0.8, 0.1, 0.2, 1.0]]);
        assert_eq!(
            comp_bits(&got_rank_one.pca.comps),
            comp_bits(&expected_rank_one.comps)
        );

        // 4. Mixed all-zero PC1 and non-zero permuted PC2 preserves component slot indices.
        let mixed = PcaOutput {
            pca: Pca {
                center: vec![0.0; 4],
                comps: vec![vec![0.0; 4], vec![0.5, 0.5, -0.5, -0.5]],
            },
            order: Order {
                rows: (0..6).map(Pid).collect(),
                cols: vec![Tid(0), Tid(1), Tid(2), Tid(3)],
            },
        };
        let Ok(mixed_bytes) = write_pca(&mixed) else {
            panic!("mixed must serialize");
        };
        let Ok(got_mixed) = reseed_pca_step(&[2, 3, 0, 1], reseed_votes.clone(), mixed_bytes)
        else {
            panic!("mixed cold/warm pca_start re-seed must succeed");
        };
        let expected_mixed = pca(&expected_matrix, &[vec![], vec![-0.5, -0.5, 0.5, 0.5, 1.0]]);
        assert_eq!(
            comp_bits(&got_mixed.pca.comps),
            comp_bits(&expected_mixed.comps)
        );

        // 5. Already-aligned prefix order matches unaligned `pca(&matrix, &from.pca.comps)` to the bit.
        let prefix_from = PcaOutput {
            pca: Pca {
                center: vec![0.0; 4],
                comps: vec![vec![0.5, 0.5, 0.5, 0.5], vec![0.5, 0.5, -0.5, -0.5]],
            },
            order: Order {
                rows: (0..6).map(Pid).collect(),
                cols: vec![Tid(0), Tid(1), Tid(2), Tid(3)],
            },
        };
        let Ok(prefix_bytes) = write_pca(&prefix_from) else {
            panic!("prefix_from must serialize");
        };
        let Ok(got_prefix) = reseed_pca_step(&[0, 1, 2, 3], reseed_votes.clone(), prefix_bytes)
        else {
            panic!("prefix-order re-seed must succeed");
        };
        let prefix_matrix = fold(&prefix_from.order, &reseed_votes, &BTreeSet::new());
        let expected_prefix = pca(&prefix_matrix, &prefix_from.pca.comps);
        assert_eq!(
            comp_bits(&got_prefix.pca.comps),
            comp_bits(&expected_prefix.comps)
        );

        // 6. Short/corrupt `pca_start` vector (comp length != cols length) is rejected.
        let bad_bytes = serde_json::to_vec(&json!({
            "schema": "polis-math-state/1",
            "step": "pca",
            "rows": [0],
            "cols": [0, 1],
            "center": [0u64, 0u64],
            "comps": [[0x3ff0_0000_0000_0000u64]],
        }))
        .unwrap_or_default();
        assert_eq!(
            reseed_pca_step(&[2, 3, 0, 1], reseed_votes, bad_bytes),
            Err(permanent("math_pca_start_unreadable"))
        );
    }
}
