//! Acting on what is due for the three math chains: ending a chain, then
//! admitting the next job in ONE transaction, or storing a refused update.
//!
//! A PCA job's admitting transaction takes the capture itself (the capture's
//! one statement, J2's reader, run inside it), so the update the job is
//! bound to is the one committed when it was admitted: Python writing a newer
//! update afterwards changes nothing the job reads. It stores the capture's
//! bytes once by their SHA-256, the seed for a chain's first job, and the
//! admission manifest (`Manifest`: the capture's digest, `math_tick` and T;
//! the previous job's id and output digest, or the seed's digest; the
//! updates skipped in a surge, none since a chain is seeded again after one;
//! the storage convention), enqueues the job with
//! the manifest's digest as its input (`math-input:<sha256>`) and records
//! the chain link (J1's `store::admit_in_transaction`). The source id is
//! `tick:<math_tick>;capture:<sha256>`.
//!
//! A k-means or representativeness job is bound to the same update as the
//! upstream job it reads: its admitting transaction holds the upstream
//! chain's record `FOR SHARE` and refuses unless it is active, re-reads the
//! upstream result's output digest, reads the update's stored capture by
//! the digest the upstream job's source id names, and stores a manifest
//! naming the upstream job and its output digest. All three steps of one
//! update share its `math_tick` as order key and its source id.
//!
//! Two admitters of one update leave one job: 000051's unique keys roll the
//! second admitting transaction back whole, `pd_enqueue` with it, and it
//! returns the first one's job. An admission never lands in a chain that is
//! not active: the chain record is locked `FOR SHARE` by the admission.
//!
//! **The row order, and a new seed when it parts from Python's.** The
//! k-means starts from the order of its participants, which is the Python
//! engine's matrix row order; that order depends on the engine's process
//! history (a restart rebuilds the rows from the whole history in (tid, pid,
//! created) order), so it cannot be read from the votes. A chain's seed
//! takes its rows from the document's `in-conv` list, which the engine
//! writes in its row order (`polis_pca_kmeans::seed`). Each PCA admission
//! that continues a chain reads the chain's carried rows (the previous PCA
//! result's order) and compares them with the new capture's `in-conv` list
//! (`polis_pca_kmeans::carried_order_agrees`); before that it compares the
//! new capture's `in-conv` list with the previous PCA job's capture's
//! (`polis_pca_kmeans::in_conv_lost`): while Python runs the list only
//! grows, so a lost participant means Python rebuilt its state. When either
//! check fails, the same transaction supersedes the chain, its state reason
//! starting with [`RESEED`], the class and the tick, and admits a new
//! chain's first job from that capture's seed; the chains downstream follow
//! the new PCA chain as they do any new one. The admission reports it
//! (`Admitted::reseeded`) and binds the class in the new job's manifest
//! (`Manifest::reseed`); the PCA and k-means steps write it in their facts
//! (`"reseed"`), and the k-means chain started at the same update binds it
//! too, from the PCA result's facts. The new chain's first PCA job also
//! binds the superseded chain's newest PCA job and its output digest
//! (`Manifest::pca_start`, the result the order check just read): its power
//! iteration starts from that result's components, as Python's own restart
//! starts from the components of the document it restored (and, after a
//! parting, from its warm ones, which are the same), while the seed still
//! gives the rows and every other part of the state. A chain's very first
//! job binds none and starts from the seed's components.
//!
//! The class ([`Reseed`]): "rebuilt" when the list lost a participant, or
//! when it is exactly the order a rebuild from the whole history gives (the
//! participants in first appearance in the votes' read order, restricted to
//! the list; `math::votes::first_appearance_order`, read only here, only
//! for a re-seed whose list lost no one). Python's smoother, its groupings
//! of the k not chosen and its in-conversation set then started cold too,
//! so the new chain is exact from that update (its k-means seed takes the
//! cold smoother's count, `Seed::after_rebuild`). "parted" otherwise: the
//! orders parted with no rebuild (polls folded together, an update the
//! chain passed over, a vote committed late, a wrong guess of the unlisted
//! participants' places); Python's warm state was not reset, a pending
//! switch of k is lost with it, and with it the groupings of the k not
//! chosen and the smoother's count: the chosen k is not judged on any update
//! of that k-means chain (`alternatives_unseeded`, from the fact
//! `observe::RESEEDED_WARM`, which every k-means chain carries but one
//! begun cold at the first update of a source declared to compute it from
//! empty state: `kmeans_start::KmeansStart`).
//!
//! **An update passed over is a parting too.** One job is in flight per
//! chain, so when Python writes two updates while a job runs, the chain has
//! no job for the first of them. Python's k-means starts every update from
//! the base clusters and groups the update before left, with or without a
//! new vote (an update that only moderates a comment runs it too), so after
//! such an update its state is one the chain never held, and nothing later
//! brings the two back together: on the public biodiversity export one
//! update passed over left a few participants in another base cluster at
//! every later update. So a chain goes on only to the update right after its
//! newest job's. A PCA admission whose capture is further on supersedes the
//! chain as "parted" (`... N of python's updates since tick M passed over`)
//! and admits a new chain's first job from that capture's seed, exactly as
//! when the orders part; the k-means and representativeness chains follow
//! the new PCA chain. A k-means admission whose upstream result is further
//! on than the update after its own newest job's does the same for the
//! k-means chain alone, under its key, and binds the class itself. The
//! representativeness keeps nothing from one update to the next and goes on.
//!
//! **A seed after a gap is Python's finished result.** Python's document of
//! an update is the state its next update starts from; it cannot say what
//! Python computed for that update from a state the chain never held. So
//! the first job of a chain seeded again after updates passed over counts
//! them (`skipped_updates`, above 0 only on such a first job:
//! [`Manifest::completes_a_seed`]), binds no `pca_start`, and its step
//! stores the document's PCA (centre and components), base clusters and
//! grouping at Python's k as its result, intact: it computes nothing for
//! that update, and the chain's first computed update is the next one. A
//! k-means chain's first job at the first job of such a PCA chain counts
//! the same updates (from that result's facts), so it completes the same
//! update. One first admitted later under such a PCA chain (its PCA jobs
//! ran ahead) missed the gap and the PCA chain's updates since: it counts
//! them all, from the PCA root's own admission (`store::root_manifest`,
//! which stays while that chain does), and completes its own update's seed
//! the same way. The gap belongs to the root, however late the k-means
//! starts. What is not in a document is still missing (the groupings of the
//! k not chosen, the smoother's count, a pending switch of k), for the life
//! of the k-means chain: the comparison names it (`alternatives_unseeded`,
//! `math::compare`). A seed with no update passed over (a chain's very
//! first job, the orders parting at the next update) runs its update as
//! before.
//!
//! What no check here sees: a Python restart that loses no in-conversation
//! participant and leaves the order the chain carries (a quiet conversation
//! between two deploys). Python's smoother and its groupings of the k not
//! chosen then start cold while the chain's stay warm, and the update is
//! still marked `row_order: agrees` (which is about order, not
//! membership or warm state). Only a reload marker written by Python would
//! show it; that is a change to Python's writer, not made here. The
//! membership check also needs the previous PCA job's capture: when it is
//! no longer stored, only the order is compared.
//!
//! No vote is read here. The participation path stays clear: the capture
//! and every other read are plain `SELECT`s (`ACCESS SHARE`) on the worker's
//! own connection, each transaction bounded (statement 30 s, the capture's
//! statement 2 s, lock 5 s, idle 30 s) and committed before anything is
//! computed; the writes are on the queue's tables through its functions and
//! on 000051's tables, which no vote, comment or next-comment request reads.
//! `pd_enqueue` takes `FOR KEY SHARE` on the conversation's row, which does
//! not conflict with the `FOR NO KEY UPDATE` of the vote path's
//! `UPDATE conversations`.
use super::MathKind;
use super::due::{self, Due, End, MathSettings, Start, upstream_of};
use super::pace::Pace;
use super::steps;
use super::store::{self, Admit, AdmitRequest, ChainEnd, ChainKey, ChainState, RefusedInput};
use crate::math::canonical::canonical_json;
use crate::math::capture::{self, CAPTURE_SCHEMA, Capture, CaptureError};
use crate::math::votes::first_appearance_order;
use crate::math::{TIMED_OUT, described, of_the_database, of_the_document, sha256_hex, sql_state};
use anyhow::{Result, anyhow, bail, ensure};
use polis_pca_kmeans::state::read_pca;
use polis_pca_kmeans::votes::StorageConvention;
use polis_pca_kmeans::{Pid, carried_order_agrees, in_conv_lost, row_order_agrees};
use postgres::{Client, IsolationLevel};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The schema of a math step's admission manifest.
pub const MANIFEST_SCHEMA: &str = "polis-math.step-admission/1";
/// The schema of a seed: Python's stored PCA, base and group clusters.
pub const SEED_SCHEMA: &str = "polis-math.seed/1";
/// The schema of a refused update's manifest (its job never runs).
pub const REFUSAL_SCHEMA: &str = "polis-math.step-refusal/1";
/// The queue's priority lane of a math step.
pub const PRIORITY: i16 = 1;
/// The queue's attempt budget of a math step.
pub const MAX_ATTEMPTS: i32 = 3;
/// Rounds of an admission that lost a race and reads again.
const ROUNDS: usize = 8;

/// Consecutive try-lock skips on one conversation before the next admission
/// attempt waits up to `store::CONVERSATION_LOCK_WAIT_MS` for the lock.
pub const LOCK_SKIPS_BEFORE_WAIT: u32 = 3;

/// Per-conversation consecutive lock-skip counter for fair admission retry.
#[derive(Debug, Default, Clone)]
pub struct Contention {
    skips: BTreeMap<i32, u32>,
}

impl Contention {
    /// Whether the next admission attempt on `zid` should perform a bounded
    /// blocking wait instead of a non-blocking try-lock.
    pub fn should_wait(&self, zid: i32) -> bool {
        self.skips.get(&zid).copied().unwrap_or(0) >= LOCK_SKIPS_BEFORE_WAIT
    }

    /// Records a lock miss on `zid` and returns the new consecutive skip count.
    pub fn record_miss(&mut self, zid: i32) -> u32 {
        let n = self.skips.entry(zid).or_insert(0);
        *n = n.saturating_add(1);
        *n
    }

    /// Clears consecutive misses on `zid` once the lock is granted.
    pub fn record_grant(&mut self, zid: i32) {
        self.skips.remove(&zid);
    }

    /// Consecutive lock misses currently recorded for `zid`.
    pub fn consecutive_skips(&self, zid: i32) -> u32 {
        self.skips.get(&zid).copied().unwrap_or(0)
    }
}

/// Prefix of contention-skip messages so callers and tests can tell a held
/// conversation lock apart from chain movement without setting the
/// conversation aside.
pub const LOCK_HELD_PREFIX: &str = "the conversation's lock is held";

/// The code identity the queue records for an admission (its image column):
/// this package's version as a SHA-256. The steps report their own code
/// identity in their results.
pub fn code_digest() -> String {
    sha256_hex(concat!("polis-queue-adapter/", env!("CARGO_PKG_VERSION")).as_bytes())
}

/// The capture a job is bound to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRef {
    pub sha256: String,
    pub schema: String,
    pub math_tick: i64,
    /// T: the moment the update's votes run up to.
    pub t: i64,
}

/// A job a manifest names, with its output digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRef {
    pub root_job_id: String,
    pub job_id: String,
    /// `math_job_results.output_sha256`.
    pub output_sha256: String,
    pub math_tick: i64,
}

/// The seed a chain's first job starts from, stored by its digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedRef {
    pub sha256: String,
    pub schema: String,
}

/// What a math step's job is to read, bound at admission and stored by
/// content; the run reads exactly this. Its canonical bytes are the queue
/// run's input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema: String,
    pub kind: String,
    pub zid: i32,
    pub math_env: String,
    pub chain_key: String,
    pub capture: CaptureRef,
    /// k-means: the PCA job of the same update; representativeness: the
    /// k-means job. None for PCA.
    pub upstream: Option<JobRef>,
    /// The chain's previous job; none for a chain's first job.
    pub previous: Option<JobRef>,
    /// A chain's first job: the seed; none otherwise.
    pub seed: Option<SeedRef>,
    /// The updates passed over since the previous job (a surge).
    pub skipped_updates: i64,
    /// The storage convention's agree value the update was computed under,
    /// named through the convention module.
    pub storage_agree: i32,
    /// A chain's first job started because Python's state parted from the
    /// chain it replaces: the class. Absent otherwise (and in every manifest
    /// written before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reseed: Option<Reseed>,
    /// A PCA chain's first job seeded again: the superseded chain's newest
    /// PCA job, whose stored components start this job's power iteration
    /// (the seed still gives the rows and the rest). Absent otherwise (and
    /// in every manifest written before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pca_start: Option<JobRef>,
}

/// The class of a chain seeded again (see the module's notes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reseed {
    /// Python rebuilt its state: the new chain is exact from its update.
    Rebuilt,
    /// The orders parted with no rebuild: Python's warm state was kept.
    Parted,
}

impl Reseed {
    pub fn name(self) -> &'static str {
        match self {
            Reseed::Rebuilt => "rebuilt",
            Reseed::Parted => "parted",
        }
    }

    /// From its name, as a result's facts hold it.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "rebuilt" => Some(Reseed::Rebuilt),
            "parted" => Some(Reseed::Parted),
            _ => None,
        }
    }
}

impl Manifest {
    /// A PCA or k-means chain's first job seeded again after updates passed
    /// over (`skipped_updates` above 0 on a seed, which no other first job
    /// has): its step stores Python's document of its update as its result,
    /// intact, and computes nothing for it; the chain's first computed update
    /// is the next one (the module's notes).
    pub fn completes_a_seed(&self) -> bool {
        self.seed.is_some() && self.reseed.is_some() && self.skipped_updates > 0
    }

    /// The canonical bytes stored and named by the queue run's input digest.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        Ok(canonical_json(&serde_json::to_value(self)?))
    }

    /// A stored manifest, refused unless it is exactly the canonical bytes of
    /// a manifest of this schema.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let m: Self = serde_json::from_slice(bytes)?;
        ensure!(m.schema == MANIFEST_SCHEMA, "math_manifest_schema");
        ensure!(m.bytes()? == bytes, "math_manifest_not_canonical");
        ensure!(
            m.previous.is_some() != m.seed.is_some(),
            "math_manifest_previous_or_seed"
        );
        ensure!(
            m.reseed.is_none() || m.seed.is_some(),
            "math_manifest_reseed_without_seed"
        );
        ensure!(
            m.pca_start.is_none() || (m.reseed.is_some() && m.kind == MathKind::Pca.name()),
            "math_manifest_pca_start_without_reseed"
        );
        Ok(m)
    }
}

/// The seed of a chain's first job: the part of the capture holding
/// Python's stored PCA, base and group clusters, with the `tids` their
/// columns follow and `in-conv`, exactly as stored (the centres on the
/// served axis; the conversion to the engine's axis is the library's).
pub fn seed_bytes(capture: &Capture) -> Vec<u8> {
    let field = |k: &str| capture.field(k).cloned().unwrap_or(serde_json::Value::Null);
    canonical_json(&json!({
        "schema": SEED_SCHEMA,
        "zid": capture.zid(),
        "math_env": capture.math_env(),
        "math_tick": capture.math_tick(),
        "capture_sha256": capture.digest(),
        "axis": "served",
        "tids": field("tids"),
        "in-conv": field("in-conv"),
        "pca": field("pca"),
        "base-clusters": field("base-clusters"),
        "group-clusters": field("group-clusters"),
    }))
}

/// A job admitted (or found already admitted) for one update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admitted {
    pub kind: MathKind,
    pub zid: i32,
    pub chain_key: ChainKey,
    pub job_id: Uuid,
    pub root_job_id: Uuid,
    pub previous_job_id: Option<Uuid>,
    pub math_tick: i64,
    pub source_id: String,
    pub capture_digest: String,
    pub manifest_digest: String,
    pub skipped_updates: i64,
    /// False when another admitter had admitted the same update first.
    pub new: bool,
    /// Set when this admission superseded the chain it was to continue,
    /// because the chain's row order and Python's had parted, and started a
    /// new chain from this update's seed.
    pub reseeded: Option<Reseeded>,
}

/// A chain superseded at an admission because Python's state parted from
/// it: a PCA chain, or a k-means chain that would have passed over an
/// update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reseeded {
    pub superseded_root_job_id: Uuid,
    pub class: Reseed,
    /// The superseded chain's state reason: [`RESEED`], the class, the
    /// tick, and the participant lost or where the two orders first part.
    pub reason: String,
}

/// The start of the state reason of a chain superseded because Python's
/// state parted from it: `reseed (rebuilt) at tick N: ...` or
/// `reseed (parted) at tick N: ...` (after an update passed over,
/// `... N of python's updates since tick M passed over`).
pub const RESEED: &str = "reseed";

/// An update refused, stored on a chain record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub zid: i32,
    pub math_tick: i64,
    pub source_id: String,
    pub reason: String,
    pub root_job_id: Uuid,
}

impl Refused {
    /// Whether the statement that read it ran out of its time.
    pub fn timed_out(&self) -> bool {
        self.source_id.ends_with(&format!(";unread:{TIMED_OUT}"))
    }
}

/// What acting on one due chain did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Only chains were ended.
    Ended,
    Admitted(Admitted),
    Refused(Refused),
    /// A transient timeout, retried after the durable chain delay.
    Deferred(Refused),
    /// Nothing written: the stored state moved since the due query; the
    /// next due query reads it again.
    Skipped(String),
}

/// One due chain acted on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acted {
    pub kind: MathKind,
    pub zid: i32,
    pub ended: Vec<End>,
    pub outcome: Outcome,
}

/// Everything one pass did, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub acted: Vec<Acted>,
    /// Conversations the due query could not read, and chains whose action
    /// failed; the next pass reads them again.
    pub failed: Vec<(MathKind, i32, String)>,
    /// The database's own failure (a statement that ran out of its time, a
    /// lost connection, a shutdown, too many connections), by its SQLSTATE:
    /// the pass ended there, or went on over a due query that was read one
    /// conversation at a time. The loop waits longer before it asks again.
    pub database: Option<String>,
}

impl PassReport {
    pub fn admitted(&self) -> Vec<&Admitted> {
        self.acted
            .iter()
            .filter_map(|a| match &a.outcome {
                Outcome::Admitted(x) => Some(x),
                _ => None,
            })
            .collect()
    }

    /// The updates refused, with the kind of the chain each is recorded on.
    pub fn refused(&self) -> Vec<(MathKind, &Refused)> {
        self.acted
            .iter()
            .filter_map(|a| match &a.outcome {
                Outcome::Refused(x) => Some((a.kind, x)),
                _ => None,
            })
            .collect()
    }
}

/// One pass: the due query, then each due chain acted on, oldest waiting
/// update first. A conversation the due query could not read, and a chain
/// whose action fails, are reported (`PassReport::failed`) and the pass goes
/// on; a failure of the database itself ends it (`PassReport::database`).
pub fn pass(db: &mut Client, settings: &MathSettings) -> Result<PassReport> {
    pass_paced(db, settings, &mut Pace::none())
}

/// `pass`, waiting after each piece of database work (the due query, each
/// chain acted on, whether it succeeded or not) as `pace` says, with no
/// transaction open. It ends early when the wait says to stop, and once it has
/// used its database time (`Pace::pass_is_over`); what is left is due again at
/// the next due query. What fails is set aside for a while, so that the next
/// passes get past it.
pub fn pass_paced(db: &mut Client, settings: &MathSettings, pace: &mut Pace) -> Result<PassReport> {
    let mut contention = Contention::default();
    pass_paced_with_contention(db, settings, pace, &mut contention)
}

/// `pass_paced`, carrying consecutive lock-skip counts across passes in
/// `contention` and excluding bounded advisory-lock wait time from database
/// pacing so lock contention never triggers a multiplied sleep.
pub fn pass_paced_with_contention(
    db: &mut Client,
    settings: &MathSettings,
    pace: &mut Pace,
    contention: &mut Contention,
) -> Result<PassReport> {
    let _phase = super::phase::enter(super::phase::Phase::Capture);
    pace.begin_pass();
    let read = due::due_paced(db, settings, pace)?;
    let mut report = PassReport {
        acted: vec![],
        failed: read.failed,
        database: read.slow,
    };
    for d in read.due {
        if pace.pass_is_over() {
            break;
        }
        let about = due::about(d.view.kind, d.view.zid);
        let started = Instant::now();
        let acted = act_with_contention(db, settings, &d, contention);
        let lock_wait = acted.as_ref().map_or(Duration::ZERO, |(_, w)| *w);
        let db_spent = started.elapsed().saturating_sub(lock_wait);
        let go_on = pace.after(db_spent);
        match acted {
            Ok((acted, _)) => {
                pace.is_well(&about);
                let slow = matches!(&acted.outcome, Outcome::Deferred(_));
                report.acted.push(acted);
                if slow {
                    // The next document would most likely time out too. The
                    // chain records when this one may be tried again.
                    report.database = Some(format!("SQLSTATE {TIMED_OUT}"));
                    break;
                }
            }
            Err(e) => {
                let why = described(&e);
                pace.set_aside(about, why.clone());
                if let Some(theirs) = of_the_database(&e) {
                    report.database = Some(theirs);
                    break;
                }
                report.failed.push((d.view.kind, d.view.zid, why));
            }
        }
        if !go_on {
            break;
        }
    }
    Ok(report)
}

const MOVED: &str = "the chain moved since the due query";

/// Acts on one due chain: ends what the rule ends, then admits (or
/// refuses) what it starts.
pub fn act(db: &mut Client, settings: &MathSettings, due: &Due) -> Result<Acted> {
    let mut contention = Contention::default();
    Ok(act_with_contention(db, settings, due, &mut contention)?.0)
}

/// Like [`act`], tracking lock contention across attempts and returning the
/// time spent waiting on the conversation advisory lock separately so callers
/// do not multiply lock waits into database pace sleeps.
pub fn act_with_contention(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    contention: &mut Contention,
) -> Result<(Acted, Duration)> {
    act_with_hooks(db, settings, due, contention, &mut || {})
}

/// Like [`act_with_contention`], invoking `after_capture` after any capture
/// read and immediately before taking the conversation lock (for race tests).
pub fn act_with_hooks(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    contention: &mut Contention,
    after_capture: &mut dyn FnMut(),
) -> Result<(Acted, Duration)> {
    let view = &due.view;
    let acted = |ended: Vec<End>, outcome| Acted {
        kind: view.kind,
        zid: view.zid,
        ended,
        outcome,
    };
    let mut ended = vec![];
    for end in &due.ends {
        let done = end_chain(db, &settings.env, end)?;
        match end {
            End::Replaced { .. } => {}
            _ if !done => {
                return Ok((acted(ended, Outcome::Skipped(MOVED.into())), Duration::ZERO));
            }
            _ => {}
        }
        if done {
            ended.push(end.clone());
        }
    }
    let Some(start) = &due.start else {
        return Ok((acted(ended, Outcome::Ended), Duration::ZERO));
    };
    let mut lock_wait = Duration::ZERO;
    let outcome = match upstream_of(view.kind) {
        None => admit_pca(
            db,
            settings,
            due,
            start,
            contention,
            &mut lock_wait,
            after_capture,
        )?,
        Some(_) => admit_downstream(
            db,
            settings,
            due,
            start,
            contention,
            &mut lock_wait,
            after_capture,
        )?,
    };
    Ok((acted(ended, outcome), lock_wait))
}

fn acquire_conv_lock(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    zid: i32,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Option<Outcome>> {
    let started = Instant::now();
    let granted = if contention.should_wait(zid) {
        store::lock_conversation_wait(tx, env, zid, store::CONVERSATION_LOCK_WAIT_MS)?
    } else {
        store::try_lock_conversation(tx, env, zid)?
    };
    *lock_wait = lock_wait.saturating_add(started.elapsed());
    if granted {
        contention.record_grant(zid);
        Ok(None)
    } else {
        let n = contention.record_miss(zid);
        Ok(Some(Outcome::Skipped(format!(
            "{LOCK_HELD_PREFIX} (skip {n})"
        ))))
    }
}

/// Ends a chain as the due query saw it. A stop or a supersede changes the
/// record only if the chain is still active and its newest job is still the
/// one read (for a stop, that job still dead, cancelled, gone, or succeeded
/// with its result gone); a chain of
/// a replaced upstream only if it is still active. The chain's queued jobs
/// are cancelled by the math worker's ended-chain sweep; the claim never
/// starts a job of a chain that is not active.
pub fn end_chain(db: &mut Client, env: &str, end: &End) -> Result<bool> {
    let (root, tail, state, reason, extra) = match end {
        End::Replaced {
            root_job_id,
            reason,
        } => return store::end_chain(db, env, *root_job_id, ChainEnd::Superseded, reason),
        End::Stop {
            root_job_id,
            tail_job_id,
            reason,
        } => (
            root_job_id,
            tail_job_id,
            "stopped",
            reason,
            " AND NOT EXISTS (SELECT 1 FROM public.polis_queue_jobs q WHERE q.env = $1 \
               AND q.job_id = $4 AND q.state NOT IN ('dead','cancelled') \
               AND NOT (q.state = 'succeeded' AND NOT EXISTS (SELECT 1 \
                 FROM public.math_job_results r WHERE r.env = $1 AND r.job_id = $4)))",
        ),
        End::Supersede {
            root_job_id,
            tail_job_id,
            reason,
        } => (root_job_id, tail_job_id, "superseded", reason, ""),
    };
    let reason: String = reason.chars().take(256).collect();
    let n = db.execute(
        &format!(
            "UPDATE public.math_job_chains SET state = $3, state_reason = $5, \
             updated_at = clock_timestamp() \
             WHERE env = $1 AND root_job_id = $2 AND state = 'active' \
             AND EXISTS (SELECT 1 FROM public.math_job_admissions a \
               WHERE a.env = $1 AND a.root_job_id = $2 AND a.job_id = $4) \
             AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
               WHERE b.env = $1 AND b.root_job_id = $2 AND b.previous_job_id = $4){extra}"
        ),
        &[&env, root, &state, tail, &reason],
    )?;
    Ok(n == 1)
}

/// Whether the rule still starts the same job when the captured tick
/// replaces the due query's (Python may have written in between: the
/// captured tick is the job's).
pub fn still_due(due: &Due, captured_tick: i64) -> bool {
    let mut view = due.view.clone();
    view.math_tick = Some(captured_tick);
    view.strays.clear();
    if let Some(chain) = view.chain.as_mut() {
        for end in &due.ends {
            match end {
                End::Stop { .. } => chain.state = ChainState::Stopped,
                End::Supersede { .. } => chain.state = ChainState::Superseded,
                End::Replaced { .. } => {}
            }
        }
    }
    match due::decide(&view) {
        due::Decision::Act {
            start: Some(start), ..
        } => Some(&start) == due.start.as_ref(),
        _ => false,
    }
}

fn bounded(db: &mut Client) -> Result<postgres::Transaction<'_>> {
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(store::BOUNDS)?;
    Ok(tx)
}

#[allow(clippy::too_many_arguments)]
fn admitted(
    view: &due::View,
    a: store::Admitted,
    math_tick: i64,
    source_id: String,
    capture_digest: String,
    body: &[u8],
    skipped_updates: i64,
    reseeded: Option<Reseeded>,
) -> Outcome {
    Outcome::Admitted(Admitted {
        kind: view.kind,
        zid: view.zid,
        chain_key: view.chain_key.clone(),
        job_id: a.job_id,
        root_job_id: a.root_job_id,
        previous_job_id: a.previous_job_id,
        math_tick,
        source_id,
        capture_digest,
        manifest_digest: sha256_hex(body),
        skipped_updates,
        new: a.new,
        reseeded,
    })
}

/// What the admitting transaction reads of the chain's carried row order.
enum Carried {
    /// The previous PCA job's stored output's rows.
    Rows(Vec<polis_pca_kmeans::Pid>),
    /// The output is not a stored PCA form: there is no order to compare,
    /// and the job's own read refuses it (`math_previous_unreadable`),
    /// which stops the chain with that reason.
    Unreadable,
    /// The result is not the one the due query read: the chain moved.
    Moved,
}

/// The row order the chain carries: the previous PCA job's stored output's
/// rows, read in the admitting transaction.
fn carried_rows(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    previous: &due::Previous,
) -> Result<Carried> {
    let Some(row) = tx.query_opt(
        "SELECT output, output_sha256 FROM public.math_job_results WHERE env=$1 AND job_id=$2",
        &[&env, &previous.job_id],
    )?
    else {
        return Ok(Carried::Moved);
    };
    let (output, digest): (Vec<u8>, String) = (row.try_get(0)?, row.try_get(1)?);
    if digest != previous.output_sha256 || sha256_hex(&output) != digest {
        return Ok(Carried::Moved);
    }
    Ok(match read_pca(&output) {
        Ok(pca) => Carried::Rows(pca.order.rows),
        Err(_) => Carried::Unreadable,
    })
}

/// The `in-conv` list of the capture the previous PCA job was admitted
/// with, read in the admitting transaction; none when that capture is no
/// longer stored or not readable (then only the order is compared).
fn previous_in_conv(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    zid: i32,
    previous: &due::Previous,
) -> Result<Option<Vec<Pid>>> {
    let Some(row) = tx.query_opt(
        "SELECT source_id FROM public.math_job_admissions WHERE env=$1 AND job_id=$2",
        &[&env, &previous.job_id],
    )?
    else {
        return Ok(None);
    };
    let source_id: String = row.try_get(0)?;
    let Some(digest) = due::capture_of(&source_id) else {
        return Ok(None);
    };
    let Some(stored) = store::input(tx, env, zid, digest)? else {
        return Ok(None);
    };
    Ok(Capture::from_stored(&stored)
        .ok()
        .map(|c| c.in_conv_order().to_vec()))
}

fn previous_ref(start: &Start) -> Option<(JobRef, Uuid)> {
    match start {
        Start::Root => None,
        Start::After(p) => Some((
            JobRef {
                root_job_id: p.root_job_id.to_string(),
                job_id: p.job_id.to_string(),
                output_sha256: p.output_sha256.clone(),
                math_tick: p.tick,
            },
            p.job_id,
        )),
    }
}

/// Why a chain whose newest job is `p` cannot go on to the update `tick`:
/// Python wrote updates in between that the chain has no job for. None when
/// `tick` is the update right after `p`'s.
/// What a chain's first job's own admission says of a gap behind it, read
/// back by [`root_gap`]: one of three things, and only the first is a root
/// with no gap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RootGap {
    /// Found: the root completed no seed after updates passed over.
    None,
    /// Found: the root completed a seed after `skipped` updates passed over,
    /// with its class, at its update `tick`.
    Gap {
        reseed: Option<Reseed>,
        skipped: i64,
        tick: i64,
    },
    /// Not found within the read's bound (`store::ROOT_FRAMES_READ`), or
    /// not there, or not readable. Never read as a root with no gap: a
    /// k-means chain that cannot read its PCA root's gap leaves k, the groups
    /// and their centres unjudged as after a gap (`observe::GAP_NOT_FOUND`).
    NotFound,
}

/// [`RootGap`] of the chain `chain_key` whose first job is `root`, from
/// that job's own admission manifest (`store::root_manifest`, bounded).
pub fn root_gap(
    c: &mut impl postgres::GenericClient,
    env: &str,
    zid: i32,
    chain_key: &str,
    root: Uuid,
) -> Result<RootGap> {
    let manifest = store::root_manifest(c, env, zid, chain_key, root)?
        .and_then(|bytes| Manifest::parse(&bytes).ok());
    Ok(match manifest {
        None => RootGap::NotFound,
        Some(m) if m.completes_a_seed() => RootGap::Gap {
            reseed: m.reseed,
            skipped: m.skipped_updates,
            tick: m.capture.math_tick,
        },
        Some(_) => RootGap::None,
    })
}

fn passed_over(tick: i64, p: &due::Previous) -> Option<String> {
    let n = tick - p.tick - 1;
    (n > 0).then(|| format!("{n} of python's updates since tick {} passed over", p.tick))
}

/// The state reason of a chain superseded for a new seed (see [`RESEED`]).
fn reseed_reason(class: Reseed, tick: i64, why: &str) -> String {
    format!("{RESEED} ({}) at tick {tick}: {why}", class.name())
        .chars()
        .take(256)
        .collect()
}

/// Supersedes, in the admitting transaction, the active chain whose newest
/// job is `p`, so that the same transaction can admit a new chain's first
/// job. False when the chain is no longer active or `p` is no longer its
/// newest job: it moved, and nothing was written.
fn supersede_for_a_new_seed(
    tx: &mut postgres::Transaction<'_>,
    env: &str,
    p: &due::Previous,
    reason: &str,
) -> Result<bool> {
    let n = tx.execute(
        "UPDATE public.math_job_chains SET state = 'superseded', state_reason = $3, \
         updated_at = clock_timestamp() \
         WHERE env = $1 AND root_job_id = $2 AND state = 'active' \
         AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
           WHERE b.env = $1 AND b.root_job_id = $2 AND b.previous_job_id = $4)",
        &[&env, &p.root_job_id, &reason, &p.job_id],
    )?;
    Ok(n == 1)
}

/// Admits a PCA job: reads the capture outside the conversation lock under its
/// own short timeout, then takes the conversation lock as the first standalone
/// statement of the admitting transaction and revalidates source, predecessor,
/// and bound results before writing.
#[allow(clippy::too_many_arguments)]
fn admit_pca(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    start: &Start,
    contention: &mut Contention,
    lock_wait: &mut Duration,
    after_capture: &mut dyn FnMut(),
) -> Result<Outcome> {
    let view = &due.view;
    let code = code_digest();
    for round in 0..ROUNDS {
        // Read math_main outside the conversation lock so slow document reads
        // never hold up other work and lock timeouts never look like capture
        // refusals.
        let read = {
            let mut cap_tx = bounded(db)?;
            cap_tx
                .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s'")?;
            capture::read_capture_in(
                &mut cap_tx,
                view.zid,
                &settings.math_env,
                settings.max_capture_bytes,
            )
        };
        let capture = match read {
            Ok(c) => c,
            Err(CaptureError::Absent) => return Ok(Outcome::Skipped("no math_main row".into())),
            Err(CaptureError::Uncommitted { .. }) => {
                return Ok(Outcome::Skipped("uncommitted math".into()));
            }
            Err(CaptureError::TooLarge {
                bytes,
                limit,
                math_tick,
            }) => {
                if !still_due(due, math_tick) {
                    return Ok(Outcome::Skipped(no_newer(math_tick)));
                }
                return refuse(
                    db,
                    settings,
                    due,
                    start,
                    math_tick,
                    &format!("tick:{math_tick};too-large:{bytes}"),
                    &format!("capture_too_large: {bytes} bytes, limit {limit}"),
                    OnActive::Record,
                    contention,
                    lock_wait,
                );
            }
            Err(CaptureError::Shape { field, math_tick }) => {
                // The refusal names the update the capture read, and is made
                // only while that update is still due for this chain.
                let Some(tick) = math_tick else {
                    bail!("math_capture_shape_without_tick: {field}");
                };
                if !still_due(due, tick) {
                    return Ok(Outcome::Skipped(no_newer(tick)));
                }
                return refuse(
                    db,
                    settings,
                    due,
                    start,
                    tick,
                    &format!("tick:{tick};shape:{field}"),
                    &format!("capture_shape: {field}"),
                    OnActive::Record,
                    contention,
                    lock_wait,
                );
            }
            Err(CaptureError::Database(e)) if of_the_document(&e) => {
                return refuse_unread(
                    db,
                    settings,
                    due,
                    start,
                    "capture_unreadable",
                    &e,
                    contention,
                    lock_wait,
                );
            }
            Err(CaptureError::Database(e)) => {
                return Err(anyhow::Error::new(e).context("math_capture_database"));
            }
        };
        if round == 0 {
            after_capture();
        }
        let tick = capture.math_tick();
        if !still_due(due, tick) {
            return Ok(Outcome::Skipped(no_newer(tick)));
        }

        // Admitting transaction: standalone conversation lock FIRST, then all
        // revalidation reads and writes.
        let mut tx = bounded(db)?;
        if let Some(skip) =
            acquire_conv_lock(&mut tx, &settings.env, view.zid, contention, lock_wait)?
        {
            drop(tx);
            return Ok(skip);
        }
        // Revalidate source row under the lock: if math_main vanished or moved
        // backwards (tick reset) below our captured tick, let the next due read
        // decide afresh.
        let current_tick: Option<i64> = tx
            .query_opt(
                "SELECT math_tick FROM public.math_main WHERE zid = $1 AND math_env = $2",
                &[&view.zid, &settings.math_env],
            )?
            .map(|r| r.try_get(0))
            .transpose()?;
        let Some(live_tick) = current_tick else {
            tx.rollback()?;
            return Ok(Outcome::Skipped("no math_main row".into()));
        };
        if live_tick < tick {
            tx.rollback()?;
            return Ok(Outcome::Skipped(no_newer(live_tick)));
        }

        // The chain continues only while Python's row order can still be
        // the chain's; else it is superseded here and a new chain starts
        // from this update's seed, in the same transaction.
        let mut start = start.clone();
        let mut reseeded = None;
        let mut pca_start = None;
        // Updates passed over just before a new seed: the seed then completes
        // its update instead of running it again (the module's notes).
        let mut passed = 0;
        let mut bound_results: Vec<(Uuid, String)> = Vec::new();
        if let Start::After(p) = &start {
            let rows = match carried_rows(&mut tx, &settings.env, p)? {
                Carried::Rows(rows) => Some(rows),
                Carried::Unreadable => None,
                Carried::Moved => {
                    tx.rollback()?;
                    return Ok(Outcome::Skipped(MOVED.into()));
                }
            };
            let listed = capture.in_conv_order();
            // First membership (a loss is a rebuild), then order.
            let lost = match &rows {
                Some(_) => previous_in_conv(&mut tx, &settings.env, view.zid, p)?
                    .and_then(|before| in_conv_lost(&before, listed)),
                None => None,
            };
            let parting = match (lost, &rows) {
                (Some(gone), _) => Some((
                    Reseed::Rebuilt,
                    format!("python's in-conv lost participant {}", gone.0),
                )),
                (None, Some(rows)) => match carried_order_agrees(rows, listed) {
                    Ok(()) => None,
                    Err(why) => {
                        let read = first_appearance_order(&mut tx, view.zid, capture.t());
                        let read = match read {
                            Err(e) if of_the_document(&e) => {
                                drop(tx);
                                let reason = "row_order_unreadable";
                                return refuse_unread(
                                    db, settings, due, &start, reason, &e, contention, lock_wait,
                                );
                            }
                            read => read?,
                        };
                        let class = if row_order_agrees(&read, listed) {
                            Reseed::Rebuilt
                        } else {
                            Reseed::Parted
                        };
                        Some((class, why))
                    }
                },
                (None, None) => None,
            };
            // The orders can still be one while the states are not: an
            // update passed over is a parting too (the module's notes).
            let parting = match (parting, &rows) {
                (None, Some(_)) => passed_over(tick, p).map(|why| (Reseed::Parted, why)),
                (parting, _) => parting,
            };
            bound_results.push((p.job_id, p.output_sha256.clone()));
            if let Some((class, why)) = parting {
                let reason = reseed_reason(class, tick, &why);
                if !supersede_for_a_new_seed(&mut tx, &settings.env, p, &reason)? {
                    tx.rollback()?;
                    return Ok(Outcome::Skipped(MOVED.into()));
                }
                reseeded = Some(Reseeded {
                    superseded_root_job_id: p.root_job_id,
                    class,
                    reason,
                });
                // After a gap the seed is Python's finished result and no
                // iteration runs: nothing is bound. Else the result
                // `carried_rows` read and checked against its digest: the new
                // chain's PCA iteration starts from it.
                passed = (tick - p.tick - 1).max(0);
                if passed == 0 {
                    pca_start = previous_ref(&start).map(|(r, _)| r);
                }
                start = Start::Root;
            }
        }
        if !store::verify_bound_results(&mut tx, &settings.env, &bound_results)? {
            tx.rollback()?;
            return Ok(Outcome::Skipped(
                "a result this admission is bound to is gone".into(),
            ));
        }
        let start = &start;
        let stored = capture.canonical_bytes();
        let capture_digest = sha256_hex(&stored);
        let previous = previous_ref(start);
        let seed = previous.is_none().then(|| seed_bytes(&capture));
        let skipped = match start {
            Start::Root => passed,
            Start::After(p) => (tick - p.tick - 1).max(0),
        };
        let manifest = Manifest {
            schema: MANIFEST_SCHEMA.into(),
            kind: MathKind::Pca.name().into(),
            zid: view.zid,
            math_env: settings.math_env.clone(),
            chain_key: view.chain_key.as_str().into(),
            capture: CaptureRef {
                sha256: capture_digest.clone(),
                schema: CAPTURE_SCHEMA.into(),
                math_tick: tick,
                t: capture.t(),
            },
            upstream: None,
            previous: previous.as_ref().map(|(r, _)| r.clone()),
            seed: seed.as_ref().map(|s| SeedRef {
                sha256: sha256_hex(s),
                schema: SEED_SCHEMA.into(),
            }),
            skipped_updates: skipped,
            storage_agree: StorageConvention::CURRENT.agree,
            reseed: reseeded.as_ref().map(|r| r.class),
            pca_start,
        };
        let body = manifest.bytes()?;
        let source_id = capture.source_id();
        let mut inputs: Vec<&[u8]> = vec![&stored];
        if let Some(s) = &seed {
            inputs.push(s);
        }
        let req = AdmitRequest {
            zid: view.zid,
            kind: MathKind::Pca,
            chain_key: &view.chain_key,
            source_id: &source_id,
            order_key: tick,
            code_digest: &code,
            priority: PRIORITY,
            max_attempts: MAX_ATTEMPTS,
            manifest: &body,
            expected_previous: previous.as_ref().map(|(_, id)| *id),
            inputs: &inputs,
            refused: None,
        };
        match store::admit_in_transaction(&mut tx, &settings.env, &req) {
            Ok(Admit::Admitted(a)) => {
                tx.commit()?;
                return Ok(admitted(
                    view,
                    a,
                    tick,
                    source_id,
                    capture_digest,
                    &body,
                    skipped,
                    reseeded,
                ));
            }
            Ok(Admit::Stale(_)) => {
                tx.rollback()?;
                return Ok(Outcome::Skipped(MOVED.into()));
            }
            Err(e) if store::is_admission_retry(&e) => {
                drop(tx);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    bail!("math_admission_contended")
}

/// Refuses an update whose document (or whose votes' order) the database
/// could not read: the statement ran out of its time, or the bytes are not
/// what it reads (`of_the_document`). It is stored as every refusal is, with
/// the reason and the SQLSTATE, so the update is not read again at the next
/// pass; the next update Python writes is tried.
///
/// A statement that failed gave no tick, so the refusal names the one the due
/// query read. When Python wrote a newer update in between, that newer one is
/// above the tick recorded, so it is still due and is tried once on its own.
#[allow(clippy::too_many_arguments)]
fn refuse_unread(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    start: &Start,
    reason: &str,
    e: &postgres::Error,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Outcome> {
    let Some(tick) = due.view.math_tick else {
        bail!("math_refusal_without_tick: {reason}");
    };
    let code = sql_state(e).unwrap_or("none");
    let reason = if code == TIMED_OUT {
        let previous = due
            .view
            .chain
            .as_ref()
            .filter(|c| c.pending_capture_retry())
            .and_then(|c| due::retry_attempt(c.refused_reason.as_deref()))
            .unwrap_or(0);
        format!(
            "capture_retry: SQLSTATE {code}; attempt:{}",
            previous.saturating_add(1)
        )
    } else {
        format!("{reason}: SQLSTATE {code}")
    };
    refuse(
        db,
        settings,
        due,
        start,
        tick,
        &format!("tick:{tick};unread:{code}"),
        &reason,
        OnActive::Record,
        contention,
        lock_wait,
    )
}

fn no_newer(tick: i64) -> String {
    format!("the captured math_tick {tick} is not due for this chain")
}

/// Admits a k-means or representativeness job under the conversation lock,
/// revalidating upstream chain activity, newest upstream result, all bound
/// result digests (including a representativeness upstream's `folded_in` PCA
/// result), and a continuation's intervening skip count before writing.
#[allow(clippy::too_many_arguments)]
fn admit_downstream(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    start: &Start,
    contention: &mut Contention,
    lock_wait: &mut Duration,
    after_capture: &mut dyn FnMut(),
) -> Result<Outcome> {
    let view = &due.view;
    let up = view
        .upstream
        .as_ref()
        .ok_or_else(|| anyhow!("math_downstream_without_upstream"))?;
    let Some(capture_digest) = due::capture_of(&up.source_id) else {
        return Ok(Outcome::Skipped(
            "the upstream job's source id names no capture".into(),
        ));
    };
    let env = settings.env.as_str();
    let code = code_digest();
    after_capture();
    for _ in 0..ROUNDS {
        let mut tx = bounded(db)?;
        if let Some(skip) = acquire_conv_lock(&mut tx, env, view.zid, contention, lock_wait)? {
            drop(tx);
            return Ok(skip);
        }
        // The upstream chain is held as it is until this transaction ends,
        // and the job is admitted only while it is active.
        let up_chain: Option<(String, String)> = tx
            .query_opt(
                "SELECT state, chain_key FROM public.math_job_chains \
                 WHERE env=$1 AND root_job_id=$2 FOR SHARE",
                &[&env, &up.root_job_id],
            )?
            .map(|r| -> Result<_, postgres::Error> { Ok((r.try_get(0)?, r.try_get(1)?)) })
            .transpose()?;
        let Some((up_state, up_chain_key)) = up_chain else {
            tx.rollback()?;
            return Ok(Outcome::Skipped("the upstream chain is not active".into()));
        };
        if up_state != ChainState::Active.name() {
            tx.rollback()?;
            return Ok(Outcome::Skipped("the upstream chain is not active".into()));
        }
        // Check (b): the bound upstream is still the newest result of the
        // active upstream root.
        let newest_up: Option<Uuid> = tx
            .query_opt(
                "SELECT job_id FROM public.math_job_results \
                 WHERE env=$1 AND chain_key=$2 AND root_job_id=$3 \
                 ORDER BY order_key DESC, job_id LIMIT 1",
                &[&env, &up_chain_key, &up.root_job_id],
            )?
            .map(|r| r.try_get(0))
            .transpose()?;
        if newest_up != Some(up.job_id) {
            tx.rollback()?;
            return Ok(Outcome::Skipped(
                "its upstream is no longer the newest".into(),
            ));
        }
        // The upstream result, its run-record digest, any reseed class and
        // the updates its job passed over.
        // Output digest, reseed class, run-record digest, updates passed over.
        type Upstream = (String, Option<String>, Option<String>, Option<String>);
        let read: Option<Upstream> = tx
            .query_opt(
                "SELECT output_sha256, facts->>'reseed', input_digest, \
                 facts->>'skipped_updates' \
                 FROM public.math_job_results WHERE env=$1 AND job_id=$2",
                &[&env, &up.job_id],
            )?
            .map(|r| -> Result<_, postgres::Error> {
                Ok((r.try_get(0)?, r.try_get(1)?, r.try_get(2)?, r.try_get(3)?))
            })
            .transpose()?;
        let (output, upstream_reseed, up_input_digest, up_passed) = match read {
            Some((o, r, d, s)) => (
                Some(o),
                r.as_deref().and_then(Reseed::parse),
                d,
                s.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0).max(0),
            ),
            None => (None, None, None, 0),
        };
        if output.as_deref() != Some(up.output_sha256.as_str()) {
            tx.rollback()?;
            return Ok(Outcome::Skipped(
                "the upstream result is not the one read".into(),
            ));
        }
        let Some(stored) = store::input(&mut tx, env, view.zid, capture_digest)? else {
            // Never a silent skip: the chain records it and stops, and is
            // not due again before the next update.
            drop(tx);
            return refuse(
                db,
                settings,
                due,
                start,
                up.order_key,
                &up.source_id,
                CAPTURE_NOT_STORED,
                OnActive::Stop,
                contention,
                lock_wait,
            );
        };
        let capture = Capture::from_stored(&stored).map_err(|e| anyhow!("{e}"))?;
        ensure!(
            capture.source_id() == up.source_id && capture.math_tick() == up.order_key,
            "math_upstream_capture_mismatch"
        );
        let tick = up.order_key;
        // Check (a): every bound result (upstream, previous, and for
        // representativeness the folded_in PCA result named by the upstream
        // k-means run record) is still stored with its exact digest.
        let mut bound_results = vec![(up.job_id, up.output_sha256.clone())];
        if let Start::After(p) = start {
            bound_results.push((p.job_id, p.output_sha256.clone()));
        }
        if view.kind == MathKind::Repness
            && let Some(rec_digest) = up_input_digest.as_deref()
        {
            let Some(rec_bytes) = store::input(&mut tx, env, view.zid, rec_digest)? else {
                tx.rollback()?;
                return Ok(Outcome::Skipped(
                    "a result this admission is bound to is gone".into(),
                ));
            };
            if let Some(rec) = steps::RunRecord::parse(&rec_bytes)
                && let Some(folded) = rec.folded_in
            {
                let Ok(folded_id) = Uuid::parse_str(&folded.job_id) else {
                    tx.rollback()?;
                    return Ok(Outcome::Skipped(
                        "a result this admission is bound to is gone".into(),
                    ));
                };
                bound_results.push((folded_id, folded.output_sha256));
            }
        }
        if !store::verify_bound_results(&mut tx, env, &bound_results)? {
            tx.rollback()?;
            return Ok(Outcome::Skipped(
                "a result this admission is bound to is gone".into(),
            ));
        }
        // Check (c): for a continuation, the count of upstream results strictly
        // between previous and upstream still matches `skipped_updates`.
        let skipped = match start {
            Start::Root => 0,
            Start::After(p) => {
                let between: i64 = tx
                    .query_one(
                        "SELECT count(*) FROM public.math_job_results \
                         WHERE env=$1 AND chain_key=$2 AND root_job_id=$3 \
                           AND order_key > $4 AND order_key < $5",
                        &[&env, &up_chain_key, &up.root_job_id, &p.tick, &up.order_key],
                    )?
                    .try_get(0)?;
                if between != up.between {
                    tx.rollback()?;
                    return Ok(Outcome::Skipped("its skipped updates changed".into()));
                }
                up.between
            }
        };
        // A k-means chain goes on only to the update right after its newest
        // job's: its state is the one Python's k-means left there. Else it
        // is superseded here and a new chain starts from this update's
        // seed, in the same transaction, as a PCA chain does.
        let mut start = start.clone();
        let mut reseeded = None;
        let mut passed = 0;
        if view.kind == MathKind::Kmeans
            && let Start::After(p) = &start
            && let Some(why) = passed_over(tick, p)
        {
            let class = Reseed::Parted;
            let reason = reseed_reason(class, tick, &why);
            if !supersede_for_a_new_seed(&mut tx, env, p, &reason)? {
                tx.rollback()?;
                return Ok(Outcome::Skipped(MOVED.into()));
            }
            reseeded = Some(Reseeded {
                superseded_root_job_id: p.root_job_id,
                class,
                reason,
            });
            passed = (tick - p.tick - 1).max(0);
            start = Start::Root;
        }
        let start = &start;
        // A k-means chain first admitted after its PCA chain's first update
        // (its PCA jobs ran ahead): when that PCA chain was seeded again after
        // updates passed over, the gap is this chain's too, however late it
        // starts. It missed those updates and the PCA chain's own since its
        // first, so it counts them and completes this update's seed. Read
        // from the PCA root's own admission, which stays while that chain
        // does (`root_gap`). Not found within the read's bound, the manifest
        // cannot say so (it has no field for it, and another build reads it):
        // it is admitted as here, and its step reads the root's gap again and
        // stores the fact `gap_not_found` (`steps`), never no gap.
        let root_gap = match (view.kind, start) {
            (MathKind::Kmeans, Start::Root)
                if reseeded.is_none()
                    && upstream_reseed.is_none()
                    && up.job_id != up.root_job_id =>
            {
                match root_gap(&mut tx, env, view.zid, &up_chain_key, up.root_job_id)? {
                    RootGap::Gap {
                        reseed,
                        skipped,
                        tick: at,
                    } => Some((reseed, skipped + (tick - at).max(0))),
                    RootGap::None | RootGap::NotFound => None,
                }
            }
            _ => None,
        };
        // A k-means chain's first job counts the updates passed over just
        // before its seed: its own, or, at the first job of a PCA chain seeded
        // again after a gap, that job's (so both complete the same update),
        // or, later under such a PCA chain, the gap and the updates since.
        let skipped = match (view.kind, start) {
            (MathKind::Kmeans, Start::Root) if reseeded.is_some() => passed,
            (MathKind::Kmeans, Start::Root) if upstream_reseed.is_some() => up_passed,
            (MathKind::Kmeans, Start::Root) if root_gap.is_some() => root_gap.map_or(0, |(_, n)| n),
            (_, Start::Root) => 0,
            (_, Start::After(_)) => skipped,
        };
        let previous = previous_ref(start);
        let seed = previous.is_none().then(|| seed_bytes(&capture));
        let manifest = Manifest {
            schema: MANIFEST_SCHEMA.into(),
            kind: view.kind.name().into(),
            zid: view.zid,
            math_env: settings.math_env.clone(),
            chain_key: view.chain_key.as_str().into(),
            capture: CaptureRef {
                sha256: capture_digest.into(),
                schema: CAPTURE_SCHEMA.into(),
                math_tick: tick,
                t: capture.t(),
            },
            upstream: Some(JobRef {
                root_job_id: up.root_job_id.to_string(),
                job_id: up.job_id.to_string(),
                output_sha256: up.output_sha256.clone(),
                math_tick: up.order_key,
            }),
            previous: previous.as_ref().map(|(r, _)| r.clone()),
            seed: seed.as_ref().map(|s| SeedRef {
                sha256: sha256_hex(s),
                schema: SEED_SCHEMA.into(),
            }),
            skipped_updates: skipped,
            storage_agree: StorageConvention::CURRENT.agree,
            // A k-means chain's first job at the update a PCA chain was
            // seeded again starts as that PCA chain did; one seeded again
            // here, with its own class.
            reseed: match (view.kind, start) {
                (MathKind::Kmeans, Start::Root) => reseeded
                    .as_ref()
                    .map(|r| r.class)
                    .or(upstream_reseed)
                    .or(root_gap.and_then(|(class, _)| class)),
                _ => None,
            },
            pca_start: None,
        };
        let body = manifest.bytes()?;
        let inputs: Vec<&[u8]> = seed.iter().map(Vec::as_slice).collect();
        let req = AdmitRequest {
            zid: view.zid,
            kind: view.kind,
            chain_key: &view.chain_key,
            source_id: &up.source_id,
            order_key: tick,
            code_digest: &code,
            priority: PRIORITY,
            max_attempts: MAX_ATTEMPTS,
            manifest: &body,
            expected_previous: previous.as_ref().map(|(_, id)| *id),
            inputs: &inputs,
            refused: None,
        };
        match store::admit_in_transaction(&mut tx, env, &req) {
            Ok(Admit::Admitted(a)) => {
                tx.commit()?;
                return Ok(admitted(
                    view,
                    a,
                    tick,
                    up.source_id.clone(),
                    capture_digest.into(),
                    &body,
                    skipped,
                    reseeded,
                ));
            }
            Ok(Admit::Stale(_)) => {
                tx.rollback()?;
                return Ok(Outcome::Skipped(MOVED.into()));
            }
            Err(e) if store::is_admission_retry(&e) => {
                drop(tx);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    bail!("math_admission_contended")
}

/// The reason a downstream chain stops when the capture of the update it
/// is to read is no longer stored.
pub const CAPTURE_NOT_STORED: &str = "capture not stored";

/// What a refusal does to the active chain it would have continued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnActive {
    /// Records the refused update on it; it continues from its newest job
    /// at the next update (a capture too large, malformed or unread).
    Record,
    /// Records the refused update on it and stops it with the reason (a
    /// capture no longer stored: nothing can continue from it).
    Stop,
}

/// Stores a refused update: on the active chain's record when the job
/// would have continued it (and stops that chain for `OnActive::Stop`); on
/// the ended chain's record when that chain is due again only because the
/// tick moved on (`due::refusal_home`); else as a new chain's root stopped
/// from the start with the refusal on its record (its job is never claimed;
/// the ended-chain sweep cancels it), made under a transaction-scoped
/// advisory lock on the chain key, so two admitters refusing the same update
/// leave one such chain. The next due query reads it, so the same update is
/// not read again.
#[allow(clippy::too_many_arguments)]
fn refuse(
    db: &mut Client,
    settings: &MathSettings,
    due: &Due,
    start: &Start,
    tick: i64,
    source_id: &str,
    reason: &str,
    on_active: OnActive,
    contention: &mut Contention,
    lock_wait: &mut Duration,
) -> Result<Outcome> {
    let view = &due.view;
    let source_id: String = source_id.chars().take(256).collect();
    let reason: String = reason.chars().take(256).collect();
    let old_reason = view
        .chain
        .as_ref()
        .filter(|c| c.pending_capture_retry())
        .and_then(|c| c.refused_reason.as_deref());
    let retry_wait = due::retry_attempt(old_reason).map(due::retry_seconds);
    let refused = |root_job_id| {
        let record = Refused {
            zid: view.zid,
            math_tick: tick,
            source_id: source_id.clone(),
            reason: reason.clone(),
            root_job_id,
        };
        if due::retry_attempt(Some(&reason)).is_some() {
            Outcome::Deferred(record)
        } else {
            Outcome::Refused(record)
        }
    };
    if let Start::After(p) = start {
        let mut tx = bounded(db)?;
        if let Some(skip) =
            acquire_conv_lock(&mut tx, &settings.env, view.zid, contention, lock_wait)?
        {
            drop(tx);
            return Ok(skip);
        }
        let stop = match on_active {
            OnActive::Record => "",
            OnActive::Stop => ", state = 'stopped', state_reason = $5",
        };
        let n = tx.execute(
            &format!(
                "UPDATE public.math_job_chains SET refused_order_key = $3, refused_source_id = $4, \
                 refused_reason = $5, updated_at = clock_timestamp(){stop} \
                 WHERE env = $1 AND root_job_id = $2 AND state = 'active' \
                 AND (refused_order_key IS NULL OR refused_order_key < $3 OR \
                   (refused_reason = $7 AND $8::int IS NOT NULL \
                    AND updated_at <= clock_timestamp() - make_interval(secs => $8::int))) \
                 AND NOT EXISTS (SELECT 1 FROM public.math_job_admissions b \
                   WHERE b.env = $1 AND b.root_job_id = $2 AND b.previous_job_id = $6)"
            ),
            &[
                &settings.env,
                &p.root_job_id,
                &tick,
                &source_id,
                &reason,
                &p.job_id,
                &old_reason,
                &retry_wait,
            ],
        )?;
        if n == 1 {
            tx.commit()?;
            return Ok(refused(p.root_job_id));
        }
        tx.rollback()?;
        return Ok(Outcome::Skipped(MOVED.into()));
    }
    if let Some((root, state)) = due::refusal_home(due, tick) {
        let mut tx = bounded(db)?;
        if let Some(skip) =
            acquire_conv_lock(&mut tx, &settings.env, view.zid, contention, lock_wait)?
        {
            drop(tx);
            return Ok(skip);
        }
        let n = tx.execute(
            "UPDATE public.math_job_chains SET refused_order_key = $3, refused_source_id = $4, \
             refused_reason = $5, updated_at = clock_timestamp() \
             WHERE env = $1 AND root_job_id = $2 AND state = $6 \
             AND (refused_order_key IS NULL OR refused_order_key < $3 OR \
               (refused_reason = $10 AND $11::int IS NOT NULL \
                AND updated_at <= clock_timestamp() - make_interval(secs => $11::int))) \
             AND NOT EXISTS (SELECT 1 FROM public.math_job_chains a \
               WHERE a.env = $1 AND a.zid = $7 AND a.kind = $8 \
               AND a.chain_key = $9 AND a.state = 'active')",
            &[
                &settings.env,
                &root,
                &tick,
                &source_id,
                &reason,
                &state.name(),
                &view.zid,
                &view.kind.name(),
                &view.chain_key.as_str(),
                &old_reason,
                &retry_wait,
            ],
        )?;
        if n == 1 {
            tx.commit()?;
            return Ok(refused(root));
        }
        tx.rollback()?;
        return Ok(Outcome::Skipped(MOVED.into()));
    }
    let body = canonical_json(&json!({
        "schema": REFUSAL_SCHEMA,
        "kind": view.kind.name(),
        "zid": view.zid,
        "math_env": settings.math_env,
        "chain_key": view.chain_key.as_str(),
        "refused": {"math_tick": tick, "source_id": source_id, "reason": reason},
    }));
    let code = code_digest();
    let req = AdmitRequest {
        zid: view.zid,
        kind: view.kind,
        chain_key: &view.chain_key,
        source_id: &source_id,
        order_key: tick,
        code_digest: &code,
        priority: PRIORITY,
        max_attempts: MAX_ATTEMPTS,
        manifest: &body,
        expected_previous: None,
        inputs: &[],
        refused: Some(RefusedInput {
            order_key: tick,
            source_id: &source_id,
            reason: &reason,
        }),
    };
    let lock = format!(
        "polis-math.refusal|{}|{}",
        settings.env,
        view.chain_key.as_str()
    );
    for _ in 0..ROUNDS {
        let mut tx = bounded(db)?;
        if let Some(skip) =
            acquire_conv_lock(&mut tx, &settings.env, view.zid, contention, lock_wait)?
        {
            drop(tx);
            return Ok(skip);
        }
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&lock],
        )?;
        // Under the lock, compare against the newest chain (same ordering as
        // `due::ended_sql`), so an older chain's historical refusal for the
        // same tick cannot block a new refusal while a concurrent admitter's
        // newly committed chain or updated refusal still deduplicates.
        let expected = (
            view.chain.as_ref().map(|c| c.root_job_id),
            view.chain.as_ref().and_then(|c| c.refused_order_key),
            view.chain.as_ref().and_then(|c| c.refused_reason.clone()),
        );
        let row = tx.query_one(
            "SELECT EXISTS (SELECT 1 FROM public.math_job_chains WHERE env = $1 AND zid = $2 \
               AND kind = $3 AND chain_key = $4 AND state = 'active'), \
               n.root_job_id, n.refused_order_key, n.refused_reason \
             FROM (SELECT 1) _ \
             LEFT JOIN LATERAL ( \
               SELECT root_job_id, refused_order_key, refused_reason \
               FROM public.math_job_chains \
               WHERE env = $1 AND zid = $2 AND kind = $3 AND chain_key = $4 \
               ORDER BY created_at DESC, root_job_id DESC LIMIT 1 \
             ) n ON true",
            &[
                &settings.env,
                &view.zid,
                &view.kind.name(),
                &view.chain_key.as_str(),
            ],
        )?;
        let active: bool = row.try_get(0)?;
        let newest: (Option<Uuid>, Option<i64>, Option<String>) =
            (row.try_get(1)?, row.try_get(2)?, row.try_get(3)?);
        if active || newest != expected {
            tx.rollback()?;
            return Ok(Outcome::Skipped(
                "another admitter recorded this update first".into(),
            ));
        }
        match store::admit_in_transaction(&mut tx, &settings.env, &req) {
            Ok(Admit::Admitted(a)) => {
                tx.commit()?;
                return Ok(refused(a.root_job_id));
            }
            Ok(Admit::Stale(_)) => {
                tx.rollback()?;
                return Ok(Outcome::Skipped(
                    "a chain became active since the due query".into(),
                ));
            }
            Err(e) if store::is_admission_retry(&e) => {
                drop(tx);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    bail!("math_admission_contended")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn manifest(seed: bool) -> Manifest {
        let r = JobRef {
            root_job_id: Uuid::from_u128(1).to_string(),
            job_id: Uuid::from_u128(2).to_string(),
            output_sha256: "ab".repeat(32),
            math_tick: 4,
        };
        Manifest {
            schema: MANIFEST_SCHEMA.into(),
            kind: "math_pca".into(),
            zid: 1,
            math_env: "prod".into(),
            chain_key: "cd".repeat(32),
            capture: CaptureRef {
                sha256: "ef".repeat(32),
                schema: CAPTURE_SCHEMA.into(),
                math_tick: 5,
                t: 1005,
            },
            upstream: None,
            previous: (!seed).then_some(r),
            seed: seed.then(|| SeedRef {
                sha256: "01".repeat(32),
                schema: SEED_SCHEMA.into(),
            }),
            skipped_updates: 0,
            storage_agree: StorageConvention::CURRENT.agree,
            reseed: None,
            pca_start: None,
        }
    }

    #[test]
    fn a_manifest_reads_back_only_from_its_canonical_bytes() {
        for seed in [true, false] {
            let m = manifest(seed);
            let bytes = m.bytes().unwrap();
            assert_eq!(Manifest::parse(&bytes).unwrap(), m);
            let mut v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(Manifest::parse(v.to_string().replace(':', ": ").as_bytes()).is_err());
            v["extra"] = json!(1);
            assert!(Manifest::parse(&canonical_json(&v)).is_err());
        }
        // Exactly one of previous and seed.
        let mut both = manifest(true);
        both.previous = manifest(false).previous;
        assert!(Manifest::parse(&both.bytes().unwrap()).is_err());
        // A re-seed's class: on a chain's first job only, named in lower
        // case; absent, the bytes are those of a manifest written before it.
        let mut first = manifest(true);
        first.reseed = Some(Reseed::Rebuilt);
        let bytes = first.bytes().unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains(r#""reseed":"rebuilt""#));
        assert_eq!(Manifest::parse(&bytes).unwrap(), first);
        assert!(!String::from_utf8_lossy(&manifest(true).bytes().unwrap()).contains("reseed"));
        let mut later = manifest(false);
        later.reseed = Some(Reseed::Parted);
        assert!(Manifest::parse(&later.bytes().unwrap()).is_err());
        assert_eq!(Reseed::parse("parted"), Some(Reseed::Parted));
        assert_eq!(Reseed::parse("other"), None);
    }

    #[test]
    fn a_pca_start_is_bound_only_with_a_reseed_on_a_pca_job() {
        let start = manifest(false).previous;
        // Absent, the bytes are those of a manifest written before it.
        assert!(!String::from_utf8_lossy(&manifest(true).bytes().unwrap()).contains("pca_start"));
        let mut first = manifest(true);
        first.reseed = Some(Reseed::Rebuilt);
        first.pca_start = start.clone();
        let bytes = first.bytes().unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains(r#""pca_start":{"#));
        assert_eq!(Manifest::parse(&bytes).unwrap(), first);
        // Without a re-seed's class, or on another kind: refused.
        let mut plain = manifest(true);
        plain.pca_start = start.clone();
        assert!(Manifest::parse(&plain.bytes().unwrap()).is_err());
        let mut kmeans = first.clone();
        kmeans.kind = MathKind::Kmeans.name().into();
        assert!(Manifest::parse(&kmeans.bytes().unwrap()).is_err());
    }

    /// A seed completed after updates passed over is told by fields every
    /// manifest has (a seed, a class, `skipped_updates` above 0), so its bytes
    /// hold no key a manifest written before it lacks; a seed with no update
    /// passed over, or a job that continues, never completes one.
    #[test]
    fn a_completed_seed_is_told_by_the_fields_every_manifest_has() {
        let mut m = manifest(true);
        m.reseed = Some(Reseed::Parted);
        m.skipped_updates = 2;
        assert!(m.completes_a_seed());
        let bytes = m.bytes().unwrap();
        assert_eq!(Manifest::parse(&bytes).unwrap(), m);
        let keys: Vec<String> =
            serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes)
                .unwrap()
                .keys()
                .cloned()
                .collect();
        assert_eq!(
            keys,
            [
                "capture",
                "chain_key",
                "kind",
                "math_env",
                "previous",
                "reseed",
                "schema",
                "seed",
                "skipped_updates",
                "storage_agree",
                "upstream",
                "zid"
            ]
        );
        m.kind = MathKind::Kmeans.name().into();
        assert!(m.completes_a_seed());
        let mut no_gap = m.clone();
        no_gap.skipped_updates = 0;
        assert!(!no_gap.completes_a_seed());
        let mut no_class = m.clone();
        no_class.reseed = None;
        assert!(!no_class.completes_a_seed());
        let mut later = manifest(false);
        later.skipped_updates = 2;
        assert!(!later.completes_a_seed());
    }

    #[test]
    fn the_admission_code_identity_is_a_digest() {
        let c = code_digest();
        assert_eq!(c.len(), 64);
        assert!(store::check_code_digest(&c).is_ok());
    }
}
