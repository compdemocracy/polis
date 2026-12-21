//! The routing weights step: one job's computation, on the math worker.
//!
//! **Reads only what admission bound.** From the job's admission manifest
//! alone: the update's stored capture, by its digest, and the chain's
//! previous result, by its job id and output digest (none for a chain's first
//! job). Never `math_main`: the Python engine may have written any number of
//! updates since, and the result is of the admitted one. Each row is checked
//! against the digest the manifest names.
//!
//! **Read, release, compute.** `Step::read` takes those rows in one read-only
//! transaction, including the pinned embedding batch when present. Only
//! after commit does `Step::run` build frames, rank neighbours and score.
//!
//! **What is stored.** The output is the plan's stored form
//! (`routing-plan-stored/1` or the paired `routing-plan-stored/2`),
//! the bytes a program that only draws reads back. The step refuses any
//! output that fails that read. The stored form has the
//! rule, its digest and the source id its draws name; everything else the
//! job was made from is in the run record (`RunRecord`,
//! `polis-math.routing-run/1`, canonical JSON), stored as the result's input:
//! the capture with its tick and T, the previous job and its output digest,
//! the updates skipped, the code identity. Nothing in either names the job,
//! the time or the machine, so the same inputs give the same bytes.
//!
//! **What previous is for.** The rules built today each read one update, so
//! the previous output decides none of their weights; it is read, checked and
//! named because it is a declared input of the job: a chain whose previous
//! result is gone or is not the one admitted stops instead of going on.
use crate::CODE_DIGEST;
use crate::admission::ADMISSION_SCHEMA;
use crate::capture::{self, PAIR_SCHEMA, ROUTING_CAPTURE_SCHEMA, RoutingCapture};
use crate::due::split_again;
use crate::settings::{ScoreSettings, rule_hex};
use crate::{decode, embeddings};
use polis_pca_kmeans::votes::StorageConvention;
use polis_queue_adapter::jobs::math::store::{self, JobContext, Output};
use polis_queue_adapter::jobs::math::{MathKind, Read, Step, StepFailure};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::sha256_hex;
use polis_queue_adapter::shadow;
use polis_routing_draw::{StoredBody, StoredPlan, StoredWeight, StoredWeights};
use polis_routing_plan::{
    BuildRefusal, CommentId, DivisiveGicParams, NearbyLimits, NeededFrame, NeighbourLists,
    PairPlan, ParamSet, Plan, RuleConfig, SourceLimits,
};
use postgres::{Client, IsolationLevel, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The schema of a routing weights run's record (the result's stored input).
pub const RUN_SCHEMA: &str = "polis-math.routing-run/1";

/// The rule a job was admitted for: its canonical text and that text's
/// SHA-256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleRef {
    pub text: String,
    pub sha256: String,
}

/// The previous job of the chain, as the admission bound it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviousRef {
    pub job_id: String,
    pub output_sha256: String,
    pub math_tick: i64,
    pub order_key: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestCapture {
    sha256: String,
    schema: String,
    math_tick: i64,
    t: i64,
}

/// The admission manifest (`crate::admission` writes it), read exactly.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    kind: String,
    zid: i32,
    math_env: String,
    chain_key: String,
    order_key: i64,
    rule: RuleRef,
    capture: ManifestCapture,
    /// Always null on a job that runs: a refused update's root never does.
    refused: Option<Value>,
    previous: Option<PreviousRef>,
    skipped_updates: i64,
    every_updates: u32,
    /// The build that admitted the job; the one that ran it is the result's.
    code_digest: String,
    storage_agree: i32,
}

/// The update a run read, as its record names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureRef {
    /// The stored capture's digest and schema.
    pub sha256: String,
    pub schema: String,
    /// The job's source id as the update it names: the tick and the
    /// capture's digest, without the builds that did it again after a lost
    /// job, so the same update gives the same record.
    pub source_id: String,
    pub math_tick: i64,
    /// T: the update's `last_vote_timestamp`.
    pub t: i64,
}

/// What a run read and how it was made: the stored input of its result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRecord {
    pub schema: String,
    pub kind: String,
    pub zid: i32,
    pub math_env: String,
    pub chain_key: String,
    pub manifest_sha256: String,
    pub capture: CaptureRef,
    /// The source id the plan's receipts name (the plan crate's id of the
    /// same read).
    pub plan_source: String,
    pub rule: RuleRef,
    pub previous: Option<PreviousRef>,
    /// The Python updates between the previous job's tick and this one's.
    pub skipped_updates: i64,
    /// k when the job was admitted.
    pub every_updates: u32,
    /// The storage convention the update was computed under, as admission
    /// named it.
    pub storage_agree: i32,
    /// The code identity of the build that ran the job.
    pub code_digest: String,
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

/// Everything one job read, handed to its computation.
struct Bound {
    manifest: Manifest,
    capture: Vec<u8>,
    pair: Option<(DivisiveGicParams, embeddings::Pending)>,
}

// Read just the identity and the fields needed for COPY. The complete
// canonical decoder, including all count and mark work, runs after release.
#[derive(Deserialize)]
struct PinnedRead {
    schema: String,
    zid: i32,
    math_env: String,
    math_tick: i64,
    last_vote_timestamp: i64,
    rule_sha256: String,
    aggregates: Visibility,
    embedding: embeddings::EmbeddingInput,
}

#[derive(Deserialize)]
struct Visibility {
    visible: Vec<CommentId>,
}

struct Scored {
    output: Vec<u8>,
    source: String,
    facts: Value,
}

fn lost_read() -> StepFailure {
    StepFailure::retry(capture::EMBEDDING_FAILURE)
}

fn permanent(code: &str) -> StepFailure {
    StepFailure::permanent(code)
}

/// The step. Its limits are the ones admission decoded the capture under.
pub struct RoutingStep {
    limits: SourceLimits,
    code_digest: String,
    settings: Option<ScoreSettings>,
    /// Tests can change a valid output before the worker reads it back.
    #[cfg(any(test, feature = "jobs-integration"))]
    pub change_stored_weights: Option<fn(&mut [u8])>,
}

impl RoutingStep {
    /// Use the same validated settings as admission, including the list
    /// of conversations approved to read from the shadow.
    pub fn configured(settings: &ScoreSettings) -> Self {
        Self {
            settings: Some(settings.clone()),
            ..Self::new(settings.source_limits)
        }
    }

    pub fn new(limits: SourceLimits) -> Self {
        Self::with_code_digest(limits, CODE_DIGEST.to_owned())
    }

    pub fn with_code_digest(limits: SourceLimits, code_digest: String) -> Self {
        Self {
            limits,
            code_digest,
            settings: None,
            #[cfg(any(test, feature = "jobs-integration"))]
            change_stored_weights: None,
        }
    }

    fn bind(&self, db: &mut Client, job: &JobContext) -> Result<Bound, StepFailure> {
        let m: Manifest = serde_json::from_slice(job.manifest())
            .map_err(|_| permanent("routing_manifest_unreadable"))?;
        if m.schema != ADMISSION_SCHEMA
            || m.kind != job.kind().name()
            || job.kind() != crate::KIND
            || m.zid != job.zid()
            || m.chain_key != job.chain_key().as_str()
            || m.refused.is_some()
            || !matches!(
                m.capture.schema.as_str(),
                ROUTING_CAPTURE_SCHEMA | PAIR_SCHEMA
            )
            || m.order_key != job.order_key()
            || m.order_key < m.capture.math_tick
            || split_again(job.source_id()).map(|(update, _)| update)
                != Some(
                    format!("tick:{};capture:{}", m.capture.math_tick, m.capture.sha256).as_str(),
                )
            || m.previous.as_ref().map(|p| p.job_id.clone())
                != job.previous_job_id().map(|id| id.to_string())
        {
            return Err(permanent("routing_manifest_mismatch"));
        }
        if m.capture.schema == PAIR_SCHEMA {
            let settings = self
                .settings
                .as_ref()
                .ok_or_else(|| permanent("routing_rule_unconfigured"))?;
            let params = configured_pair(settings, job.env(), &m)?;
            let deadline = Instant::now() + Duration::from_secs(5);
            db.set_deadline(Some(deadline));
            let result = read_pair(db, job, m, params, settings, deadline);
            db.set_deadline(None);
            return result;
        }
        let failed = |_| StepFailure::retry("routing_reads_failed");
        let mut tx = db
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .read_only(true)
            .start()
            .map_err(failed)?;
        let capture = store::input(&mut tx, job.env(), job.zid(), &m.capture.sha256)
            .map_err(|_| StepFailure::retry("routing_reads_failed"))?
            .ok_or_else(|| permanent("routing_capture_missing"))?;
        check_previous(&mut tx, job, &m)?;
        tx.commit().map_err(failed)?;
        Ok(Bound {
            manifest: m,
            capture,
            pair: None,
        })
    }

    /// The computation: no connection, no clock, no file.
    fn compute(&self, job: &JobContext, b: Bound) -> Result<Output, StepFailure> {
        let m = b.manifest;
        let (update, _) =
            split_again(job.source_id()).ok_or_else(|| permanent("routing_manifest_mismatch"))?;
        let Scored {
            output,
            source,
            mut facts,
        } = match b.pair {
            Some((params, pending)) => {
                let frames = decode::pair_frames(&b.capture, &params, &self.limits)
                    .map_err(|_| permanent("routing_capture_unreadable"))?;
                if frames.groups.source().as_str() != m.capture.sha256 {
                    return Err(permanent("routing_capture_mismatch"));
                }
                let neighbours = build_lists(pending, params.k())?;
                score_pair(frames, &params, neighbours.as_ref())?
            }
            None => self.single(&m, &b.capture)?,
        };
        facts["math_tick"] = json!(m.capture.math_tick);
        facts["skipped_updates"] = json!(m.skipped_updates);
        let record = RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: m.kind,
            zid: m.zid,
            math_env: m.math_env,
            chain_key: m.chain_key,
            manifest_sha256: sha256_hex(job.manifest()),
            capture: CaptureRef {
                sha256: m.capture.sha256,
                schema: m.capture.schema,
                source_id: update.to_owned(),
                math_tick: m.capture.math_tick,
                t: m.capture.t,
            },
            plan_source: source,
            rule: m.rule,
            previous: m.previous,
            skipped_updates: m.skipped_updates,
            every_updates: m.every_updates,
            storage_agree: m.storage_agree,
            code_digest: self.code_digest.clone(),
        };
        Ok(Output {
            output,
            input: Some(record.bytes()),
            facts,
            code_digest: self.code_digest.clone(),
        })
    }

    fn single(&self, m: &Manifest, bytes: &[u8]) -> Result<Scored, StepFailure> {
        let capture = RoutingCapture::from_stored(bytes)
            .map_err(|_| permanent("routing_capture_unreadable"))?;
        if sha256_hex(bytes) != m.capture.sha256
            || capture.zid() != m.zid
            || capture.math_env() != m.math_env
            || capture.math_tick() != m.capture.math_tick
            || capture.t() != m.capture.t
        {
            return Err(permanent("routing_capture_mismatch"));
        }
        let rule = rule_of(&m.rule).ok_or_else(|| permanent("routing_rule_unreadable"))?;
        self.score_single(&capture, &rule)
    }

    fn score_single(
        &self,
        capture: &RoutingCapture,
        rule: &RuleConfig,
    ) -> Result<Scored, StepFailure> {
        let frames = decode::frames(capture, rule, &self.limits).map_err(|refusal| {
            permanent(&format!(
                "routing_frames_{}",
                code_name(&decode::refusal_name(&refusal))
            ))
        })?;
        let plan = Plan::build(&frames, rule)
            .map_err(|refusal| permanent(&format!("routing_plan_{}", build_refusal(refusal))))?;
        let output = plan.to_stored();
        #[cfg(any(test, feature = "jobs-integration"))]
        let output = {
            let mut bytes = output;
            if *rule == RuleConfig::StoredWeights1
                && let Some(change) = self.change_stored_weights
            {
                change(&mut bytes);
            }
            bytes
        };
        // What a program that only draws will read, read here as it will: a
        // result it would refuse is never stored.
        let back = StoredPlan::read(&output)
            .map_err(|refusal| permanent(&format!("routing_stored_form_{}", refusal.name())))?;
        if back.rule_digest() != &rule.digest() || back.source() != plan.source() {
            return Err(permanent("routing_stored_form_differs"));
        }
        let mut facts = json!({});
        match back.body() {
            StoredBody::StoredWeights { map, entries } => {
                if back.source() != frames.source()
                    || map.as_ref().is_some_and(|m| m.source() != back.source())
                    || !matches_priorities(capture, map.as_ref(), *entries)
                {
                    return Err(permanent("routing_stored_weights_mismatch"));
                }
                facts["weights"] = json!(entries);
                facts["stored_map"] = json!(map.is_some());
                facts["last_vote_timestamp"] = json!(capture.t());
            }
            StoredBody::Uniform => {}
            StoredBody::Floor(f) => {
                facts["weights"] = json!(f.scored().len());
                facts["unscored"] = json!(f.unscored().len());
                facts["excluded"] = json!(f.excluded().len());
            }
        }
        Ok(Scored {
            output,
            source: plan.source().as_str().to_owned(),
            facts,
        })
    }
}

// Compare with the capture itself, independently of the plan builder. The
// stored reader has checked that ids are unique and counted every entry.
// A missing math key becomes JSON null in the capture, distinct from {}.
fn matches_priorities(
    capture: &RoutingCapture,
    map: Option<&StoredWeights>,
    entries: usize,
) -> bool {
    match (capture.field("comment-priorities"), map) {
        (Some(Value::Null), None) => entries == 0,
        (Some(Value::Object(values)), Some(map)) => {
            values.len() == entries
                && map.entries().all(|(id, weight)| {
                    match (values.get(&id.get().to_string()), weight) {
                        (Some(Value::Null), StoredWeight::Null)
                        | (Some(Value::Bool(false)), StoredWeight::False) => true,
                        (Some(Value::Number(n)), StoredWeight::Number(x)) => {
                            n.as_f64().map(f64::to_bits) == Some(x.to_bits())
                        }
                        _ => false,
                    }
                })
        }
        _ => false,
    }
}

fn configured_pair(
    settings: &ScoreSettings,
    env: &str,
    m: &Manifest,
) -> Result<DivisiveGicParams, StepFailure> {
    if env != settings.env
        || m.math_env != settings.math_env
        || !settings.conversations.contains(&m.zid)
        || m.capture.math_tick < 0
        || m.storage_agree != StorageConvention::CURRENT.agree
        || sha256_hex(m.rule.text.as_bytes()) != m.rule.sha256
    {
        return Err(permanent("routing_manifest_mismatch"));
    }
    settings
        .pairs
        .iter()
        .copied()
        .find(|p| {
            p.to_plain() == m.rule.text && settings.pair_key(m.zid, p).as_str() == m.chain_key
        })
        .ok_or_else(|| permanent("routing_rule_unconfigured"))
}

fn check_previous(
    tx: &mut Transaction<'_>,
    job: &JobContext,
    m: &Manifest,
) -> Result<(), StepFailure> {
    if let Some(p) = &m.previous {
        let id =
            Uuid::parse_str(&p.job_id).map_err(|_| permanent("routing_manifest_unreadable"))?;
        let row = store::result(tx, job.env(), id)
            .map_err(|_| StepFailure::retry("routing_reads_failed"))?
            .ok_or_else(|| permanent("routing_previous_missing"))?;
        let prev_tick = row.facts.get("math_tick").and_then(Value::as_i64);
        if row.output_sha256 != p.output_sha256
            || sha256_hex(&row.output) != p.output_sha256
            || row.order_key != p.order_key
            || row.order_key >= job.order_key()
            || prev_tick != Some(p.math_tick)
            || row.root_job_id != job.root_job_id()
        {
            return Err(permanent("routing_previous_mismatch"));
        }
    }
    Ok(())
}

fn pinned_read(bytes: &[u8], m: &Manifest) -> Result<PinnedRead, StepFailure> {
    if sha256_hex(bytes) != m.capture.sha256 {
        return Err(permanent("routing_capture_mismatch"));
    }
    let pin: PinnedRead =
        serde_json::from_slice(bytes).map_err(|_| permanent("routing_capture_unreadable"))?;
    if pin.schema != PAIR_SCHEMA
        || pin.zid != m.zid
        || pin.math_env != m.math_env
        || pin.math_tick != m.capture.math_tick
        || pin.last_vote_timestamp != m.capture.t
        || pin.rule_sha256 != m.rule.sha256
    {
        return Err(permanent("routing_capture_mismatch"));
    }
    Ok(pin)
}

fn read_pair(
    db: &mut Client,
    job: &JobContext,
    m: Manifest,
    params: DivisiveGicParams,
    settings: &ScoreSettings,
    deadline: Instant,
) -> Result<Bound, StepFailure> {
    let failed = |_| lost_read();
    let mut tx = db
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
        .map_err(failed)?;
    tx.batch_execute(
        "SET LOCAL ROLE polis_math_worker;
        SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s';
        SET LOCAL idle_in_transaction_session_timeout='2s';
        SET LOCAL max_parallel_workers_per_gather=0",
    )
    .map_err(failed)?;
    let max = settings
        .max_capture_bytes
        .min(capture::source_limits(settings.source_limits).max_bytes as i32);
    let capture: Vec<u8> = tx
        .query_opt(
            "SELECT body FROM public.math_job_inputs
             WHERE env=$1 AND zid=$2 AND digest=$3 AND octet_length(body) <= $4",
            &[&job.env(), &job.zid(), &m.capture.sha256, &max],
        )
        .map_err(failed)?
        .ok_or_else(|| permanent("routing_capture_missing"))?
        .try_get(0)
        .map_err(failed)?;
    let pin = pinned_read(&capture, &m)?;
    check_previous(&mut tx, job, &m)?;
    let scope = shadow::graph::scope(m.zid);
    let request = embeddings::Request {
        zid: m.zid,
        approved: settings
            .approved_shadow(m.zid)
            .map(|env| (env, scope.as_str())),
        visible: &pin.aggregates.visible,
        k: params.k(),
        limits: capture::EMBEDDING_LIMITS,
    };
    let cutoff =
        (deadline - Duration::from_millis(250)).min(Instant::now() + capture::EMBEDDING_DEADLINE);
    let pending = request.read(&mut tx, cutoff, &pin.embedding, None);
    // The reader clears its own deadline when restoring the worker role.
    // Bound commit and rollback too, even on an interrupted COPY.
    tx.set_deadline(Some(deadline));
    let pending = pending.map_err(|_| lost_read())?;
    tx.commit().map_err(failed)?;
    Ok(Bound {
        manifest: m,
        capture,
        pair: Some((params, pending)),
    })
}

fn build_lists(
    pending: embeddings::Pending,
    k: u16,
) -> Result<Option<NeighbourLists>, StepFailure> {
    let Some(verified) = pending.build().map_err(|_| lost_read())? else {
        return Ok(None);
    };
    let lists = verified.lists();
    // The verified lists and the equation's copy coexist briefly, after
    // the binary stream, decoded vectors and ranking scratch are gone.
    let limits = capture::EMBEDDING_LIMITS;
    if lists.charged_bytes() as u64 > limits.working_bytes / 2 {
        return Err(lost_read());
    }
    NeighbourLists::new(
        lists.ids.clone(),
        lists.offsets.clone(),
        lists.targets.clone(),
        lists.weights.clone(),
        NearbyLimits {
            max_nodes: limits.rows,
            max_k: k,
            max_markers: 0,
            max_marks: 0,
        },
    )
    .map(Some)
    .map_err(|_| lost_read())
}

fn score_pair(
    frames: decode::PairFrames,
    params: &DivisiveGicParams,
    neighbours: Option<&NeighbourLists>,
) -> Result<Scored, StepFailure> {
    frames
        .with_inputs(neighbours, |inputs| {
            let source = inputs.groups.source();
            let plan = PairPlan::from_counts(params, inputs)
                .map_err(|e| permanent(&format!("routing_plan_{}", build_refusal(e))))?;
            let output = plan.to_stored();
            let back = PairPlan::read(&output, source, params)
                .map_err(|e| permanent(&format!("routing_stored_form_{}", e.name())))?;
            if back != plan {
                return Err(permanent("routing_stored_form_differs"));
            }
            Ok(Scored {
                output,
                source: source.as_str().to_owned(),
                facts: json!({"plan_source":source.as_str(), "weights":back.pair().scores().len()}),
            })
        })
        .map_err(|_| permanent("routing_components"))?
}

/// The rule a manifest names: its canonical text, with the count policy its
/// version fixes, whose digest is the one named beside it.
fn rule_of(named: &RuleRef) -> Option<RuleConfig> {
    let set = ParamSet::from_plain(&named.text).ok()?;
    let policy = set.rule().count_policy().map(|p| p.name());
    let rule = RuleConfig::parse(&named.text, policy).ok()?;
    (rule_hex(&rule) == named.sha256).then_some(rule)
}

/// A stored name as part of a failure code: lowercase letters, digits and
/// underscores.
fn code_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn build_refusal(refusal: BuildRefusal) -> &'static str {
    match refusal {
        BuildRefusal::Unsupported => "unsupported",
        BuildRefusal::InvalidConfig => "invalid_config",
        BuildRefusal::MissingFrame { frame } => match frame {
            NeededFrame::StoredWeights => "missing_stored_weights",
            NeededFrame::Extremity => "missing_extremity",
            NeededFrame::Groups => "missing_groups",
            NeededFrame::Meta => "missing_meta",
        },
        BuildRefusal::ExcludeMetaTooLarge => "exclude_meta_too_large",
        BuildRefusal::WeightsRefused => "weights_refused",
        BuildRefusal::BaseMismatch => "base_mismatch",
    }
}

impl Step for RoutingStep {
    fn kind(&self) -> MathKind {
        crate::KIND
    }

    fn read(&self, db: &mut Client, job: &JobContext) -> Result<Read, StepFailure> {
        self.bind(db, job).map(Read::of)
    }

    fn run(&self, job: &JobContext, read: Read) -> Result<Output, StepFailure> {
        let bound = read
            .take::<Bound>()
            .ok_or_else(|| permanent("routing_step_read_missing"))?;
        self.compute(job, bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capture::{Components, Coverage, PairCapture},
        embeddings::{Absence, EmbeddingInput},
        settings,
    };
    use polis_routing_draw::{Column, DivisiveGicSettings, params::EarlyTerm};

    fn captured(priorities: Value, modified: Option<i64>) -> RoutingCapture {
        captured_at(0, 90, priorities, modified)
    }

    fn captured_at(tick: i64, t: i64, priorities: Value, modified: Option<i64>) -> RoutingCapture {
        let projection = json!({
            "tids": [3, 7, 12], "meta-tids": [7],
            "pca": {"comment-extremity": null},
            "base-clusters": null, "group-clusters": null,
            "group-votes": {"0": {"n-members": 3, "votes": {
                "3": {"A": 2, "D": 0, "S": 2},
                "7": {"A": 0, "D": 1, "S": 2},
                "12": {"A": 0, "D": 0, "S": 0}
            }}},
            "comment-priorities": priorities
        });
        RoutingCapture::from_row(5, "example", tick, t, modified, &projection.to_string())
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn copy(capture: &RoutingCapture) -> Scored {
        RoutingStep::new(SourceLimits::default())
            .score_single(capture, &RuleConfig::StoredWeights1)
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    #[test]
    fn stored_weights_publish_the_captured_last_vote_timestamp() {
        for capture in [
            captured_at(0, 90, Value::Null, None),
            captured_at(5, 1_700_000_000_123, json!({"3": 1.5}), Some(105)),
        ] {
            let facts = copy(&capture).facts;
            assert_eq!(facts["last_vote_timestamp"].as_i64(), Some(capture.t()));
        }
    }

    #[test]
    fn tick_zero_keeps_a_missing_map_distinct_from_an_empty_map() {
        let absent = captured(Value::Null, None);
        let empty = captured(json!({}), Some(0));
        for (capture, other, present) in [(&absent, &empty, false), (&empty, &absent, true)] {
            let scored = copy(capture);
            let plan = StoredPlan::read(&scored.output).unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!(plan.stored_weights().is_some(), present);
            assert_eq!(scored.facts["stored_map"], present);
            assert_eq!(scored.facts["weights"], 0);
            assert!(!matches_priorities(other, plan.stored_weights(), 0));
        }
    }

    #[test]
    fn metadata_and_a_new_comment_with_zero_counts_keep_their_captured_priorities() {
        let priorities = json!({"3": 0.1, "7": 2.25, "12": -0.0, "15": false, "20": null});
        let capture = captured(priorities.clone(), Some(100));
        let scored = copy(&capture);
        let plan = StoredPlan::read(&scored.output).unwrap_or_else(|e| panic!("{e:?}"));
        let Some(map) = plan.stored_weights() else {
            panic!("missing map")
        };
        assert_eq!(map.entries().count(), 5);
        assert_eq!(map.get(CommentId::new(7)), Some(StoredWeight::Number(2.25)));
        let Some(StoredWeight::Number(new)) = map.get(CommentId::new(12)) else {
            panic!("missing new comment")
        };
        assert_eq!(new.to_bits(), (-0.0_f64).to_bits());
        assert_eq!(map.get(CommentId::new(15)), Some(StoredWeight::False));
        assert_eq!(map.get(CommentId::new(20)), Some(StoredWeight::Null));
        let matches = |p| matches_priorities(&captured(p, Some(100)), Some(map), 5);
        for (id, value) in [
            ("12", json!(0.0)),
            ("15", Value::Null),
            ("20", json!(false)),
        ] {
            let mut changed = priorities.clone();
            changed[id] = value;
            assert!(!matches(changed));
        }
        let Value::Object(mut changed) = priorities else {
            panic!("expected an object")
        };
        changed.remove("20");
        assert!(!matches(Value::Object(changed.clone())));
        changed.insert("21".into(), Value::Null);
        assert!(!matches(Value::Object(changed.clone())));
        changed.insert("20".into(), Value::Null);
        assert!(!matches(Value::Object(changed)));
    }

    #[test]
    fn a_same_tick_replacement_can_add_a_priority_for_a_new_comment() {
        let original = captured(json!({"3": 1.5, "7": 0.25}), Some(100));
        let replacement = captured(json!({"3": 1.5, "7": 0.25, "12": 2.0}), Some(100));
        let first = copy(&original);
        let second = copy(&replacement);
        assert_ne!(first.source, second.source);
        let before = StoredPlan::read(&first.output).unwrap_or_else(|e| panic!("{e:?}"));
        let after = StoredPlan::read(&second.output).unwrap_or_else(|e| panic!("{e:?}"));
        let new_comment = |plan: &StoredPlan| {
            plan.stored_weights()
                .and_then(|m| m.get(CommentId::new(12)))
        };
        assert_eq!(new_comment(&before), None);
        assert_eq!(new_comment(&after), Some(StoredWeight::Number(2.0)));
    }

    #[test]
    fn a_readable_output_one_bit_away_refuses_the_step() {
        let mut step = RoutingStep::new(SourceLimits::default());
        step.change_stored_weights = Some(|bytes| {
            // The only entry ends in a big-endian double.
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            assert!(StoredPlan::read(bytes).is_ok());
        });
        let capture = captured(json!({"3": 1.5}), Some(100));
        assert_eq!(
            step.score_single(&capture, &RuleConfig::StoredWeights1)
                .err(),
            Some(StepFailure::permanent("routing_stored_weights_mismatch"))
        );
    }

    fn example(params: DivisiveGicParams) -> PairCapture {
        PairCapture {
            schema: PAIR_SCHEMA.into(),
            zid: 7,
            math_tick: 42,
            math_env: "example".into(),
            last_vote_timestamp: 90,
            modified: 100,
            rule_sha256: sha256_hex(params.to_plain().as_bytes()),
            source_policy: params.settings().source_policy,
            model: params.settings().model,
            visibility: Coverage::Present,
            groups: Coverage::Empty,
            aggregates: serde_json::from_value(json!({
                "base-clusters":{"id":[],"members":[]},
                "group-clusters":[],"group-votes":{},
                "visible":[7,19],"metadata":[],"history":"complete","missing-flags":false,
                "marks":[],"pooled":{"participants":3,"votes":{"7":{"A":1,"D":1,"S":3}}}
            }))
            .unwrap_or_else(|e| panic!("{e}")),
            components: Components::Empty,
            embedding: EmbeddingInput::Absent(Absence::NotNeeded),
        }
    }

    #[test]
    fn only_the_configured_full_rule_and_bound_capture_can_request_a_batch() -> anyhow::Result<()> {
        let params = DivisiveGicParams::default();
        let c = example(params);
        let bytes = c.bytes(4096)?;
        let parse = |line: &str| {
            ScoreSettings::from_env("test", |key| match key {
                settings::ENV_RULES => Some(line.to_owned()),
                settings::ENV_CONVERSATIONS => Some(c.zid.to_string()),
                settings::ENV_MATH_ENV => Some(c.math_env.clone()),
                _ => None,
            })
        };
        let plain = params.to_plain();
        let settings = parse(&plain)?;
        let mut m: Manifest = serde_json::from_value(json!({
            "schema":ADMISSION_SCHEMA,"kind":crate::KIND.name(),"zid":c.zid,
            "math_env":c.math_env,"chain_key":settings.pair_key(c.zid,&params).as_str(),
            "order_key":42,"rule":{"text":params.to_plain(),"sha256":c.rule_sha256},
            "capture":{"math_tick":42,"t":90,"sha256":sha256_hex(&bytes),"schema":PAIR_SCHEMA},
            "refused":null,"previous":null,"skipped_updates":0,"every_updates":1,
            "code_digest":CODE_DIGEST,"storage_agree":StorageConvention::CURRENT.agree
        }))?;
        assert_eq!(configured_pair(&settings, "test", &m), Ok(params));
        // Both spellings must bind to the same manifest and publish identical bytes.
        let output = |s: &ScoreSettings| -> anyhow::Result<_> {
            let pair = configured_pair(s, "test", &m).unwrap_or_else(|e| panic!("{e:?}"));
            let frames = decode::pair_frames(&bytes, &pair, &s.source_limits)?;
            Ok(score_pair(frames, &pair, None)
                .unwrap_or_else(|e| panic!("{e:?}"))
                .output)
        };
        let explicit = parse(&format!("{plain}\tbase-counts:lag-0"))?;
        assert_eq!(output(&settings)?, output(&explicit)?);
        assert!(configured_pair(&settings, "other", &m).is_err());
        assert!(pinned_read(&bytes, &m).is_ok());
        assert!(pinned_read(&bytes[1..], &m).is_err());
        m.capture.t += 1;
        assert!(pinned_read(&bytes, &m).is_err());
        m.capture.t -= 1;
        m.capture.math_tick += 1;
        assert!(pinned_read(&bytes, &m).is_err());
        m.capture.math_tick -= 1;
        m.chain_key = "a".repeat(64);
        assert!(configured_pair(&settings, "test", &m).is_err());
        m.chain_key = settings.pair_key(c.zid, &params).as_str().into();
        for text in [
            DivisiveGicParams::NAME.to_owned(),
            format!("{} ", params.to_plain()),
        ] {
            m.rule = RuleRef {
                sha256: sha256_hex(text.as_bytes()),
                text,
            };
            assert!(configured_pair(&settings, "test", &m).is_err());
        }
        Ok(())
    }

    #[test]
    fn pooled_split_and_pass_use_the_full_capture_source_even_without_a_map() -> anyhow::Result<()>
    {
        // P = 1/4 + (3/4)(3/5) = 7/10. X = 1 for spread and zero
        // with no fit. Y = 1/2. The other comment enters at w = 1.
        for (early, first) in [
            (EarlyTerm::Spread, 1.05),
            (EarlyTerm::Extremity { n: 2, r: 1.0 }, 0.35),
        ] {
            let params = DivisiveGicParams::new(DivisiveGicSettings {
                early,
                ..DivisiveGicParams::default().settings()
            })
            .unwrap_or_else(|e| panic!("{e:?}"));
            let bytes = example(params).bytes(4096)?;
            let frames = decode::pair_frames(&bytes, &params, &SourceLimits::default())?;
            let source = frames.groups.source().clone();
            let scored = score_pair(frames, &params, None).unwrap_or_else(|e| panic!("{e:?}"));
            assert_eq!(scored.source, sha256_hex(&bytes));
            assert_eq!(scored.facts["plan_source"], scored.source);
            let read = PairPlan::read(&scored.output, &source, &params)
                .unwrap_or_else(|e| panic!("{e:?}"));
            for (stage, column, w) in [(7, Column::Early, first), (8, Column::Later, 0.7)] {
                let draw = read
                    .draw(&[7, 19], 0.0, Some(stage))
                    .unwrap_or_else(|e| panic!("{e:?}"));
                assert_eq!(draw.column(), column);
                assert!((draw.probability() - w / (1.0 + w)).abs() < 1e-12);
            }
        }
        Ok(())
    }

    #[test]
    fn grouped_marks_and_signed_components_survive_storage() -> anyhow::Result<()> {
        let params = DivisiveGicParams::new(DivisiveGicSettings {
            early: EarlyTerm::Extremity { n: 2, r: 1.0 },
            ..DivisiveGicParams::default().settings()
        })
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let mut c = example(params);
        c.groups = Coverage::Present;
        c.aggregates = serde_json::from_value(json!({
            "base-clusters":{"id":[3,4],"members":[[0,0],[0,0]]},
            "group-clusters":[{"id":7,"members":[3]},{"id":8,"members":[4]}],
            "group-votes":{
                "7":{"n-members":2,"votes":{"0":{"A":2,"D":0,"S":2},"1":{"A":2,"D":0,"S":2}}},
                "8":{"n-members":2,"votes":{"0":{"A":0,"D":2,"S":2},"1":{"A":2,"D":0,"S":2}}}
            },
            "visible":[0,1,2],"metadata":[2],"history":"complete","missing-flags":false,
            "marks":[[7,0,0.1],[8,1,3.0]],"pooled":null
        }))?;
        // The hidden first column contributes to RMS. The second mark
        // exceeds its cell's two responses and must not lift comment 1.
        c.components = serde_json::from_value(json!({"available":{
            "tids":[3,0,1],"rows":[[0.0,-0.5,1.0],[-1.0,0.0,0.0]]
        }}))?;
        c.embedding = EmbeddingInput::Absent(Absence::NoSet);
        let bytes = c.bytes(4096)?;
        let frames = decode::pair_frames(&bytes, &params, &SourceLimits::default())?;
        let source = frames.groups.source().clone();
        let scored = score_pair(frames, &params, None).unwrap_or_else(|e| panic!("{e:?}"));
        let read =
            PairPlan::read(&scored.output, &source, &params).unwrap_or_else(|e| panic!("{e:?}"));
        let [(_, a), (_, b), (_, meta)] = read.pair().scores() else {
            panic!("three visible comments")
        };
        let pass = 13.0 / 16.0;
        let lift = (1.0 + 0.15 * (1.0 - (-0.2_f64).exp())).sqrt();
        let rms = 3.0_f64.sqrt();
        assert!((a.early() - pass * (0.5 + 1.0 / (1.0 + rms)) * lift).abs() < 1e-12);
        assert!((b.early() - pass * (0.5 + 2.0 / (2.0 + rms))).abs() < 1e-12);
        assert!((a.later() - pass * (0.5 + 3.0_f64.sqrt() / 4.0) * lift).abs() < 1e-12);
        assert!((b.later() - pass * 1.25).abs() < 1e-12);
        assert_eq!((meta.early(), meta.later()), (49.0, 1.0));
        Ok(())
    }

    #[test]
    fn a_rule_is_read_from_its_text_and_held_to_its_digest() {
        for rule in [RuleConfig::StoredWeights1, RuleConfig::Uniform1] {
            let named = RuleRef {
                text: rule.to_plain(),
                sha256: rule_hex(&rule),
            };
            assert_eq!(rule_of(&named), Some(rule));
            let other = RuleRef {
                sha256: "0".repeat(64),
                ..named
            };
            assert_eq!(rule_of(&other), None);
        }
    }

    #[test]
    fn a_run_record_reads_back_only_from_its_own_bytes() {
        let record = RunRecord {
            schema: RUN_SCHEMA.into(),
            kind: "routing_weights".into(),
            zid: 5,
            math_env: "prod".into(),
            chain_key: "a".repeat(64),
            manifest_sha256: "b".repeat(64),
            capture: CaptureRef {
                sha256: "c".repeat(64),
                schema: ROUTING_CAPTURE_SCHEMA.into(),
                source_id: format!("tick:7;capture:{}", "c".repeat(64)),
                math_tick: 7,
                t: 1_700_000_000_123,
            },
            plan_source: "plan-source/1:x".into(),
            rule: RuleRef {
                text: RuleConfig::Uniform1.to_plain(),
                sha256: rule_hex(&RuleConfig::Uniform1),
            },
            previous: None,
            skipped_updates: 2,
            every_updates: 1,
            storage_agree: 0,
            code_digest: CODE_DIGEST.into(),
        };
        let bytes = record.bytes();
        assert_eq!(RunRecord::parse(&bytes), Some(record));
        let text = String::from_utf8(bytes).unwrap_or_default();
        assert_eq!(RunRecord::parse(text.replace(',', ", ").as_bytes()), None);
        assert_eq!(
            RunRecord::parse(text.replace("routing-run/1", "routing-run/2").as_bytes()),
            None
        );
    }

    /// Every failure code the step can give fits the queue's closed form.
    #[test]
    fn a_refusal_is_a_short_plain_code() {
        assert_eq!(
            code_name("duplicate_comment:pca.comment-extremity"),
            "duplicate_comment_pca_comment_extremity"
        );
    }
}
