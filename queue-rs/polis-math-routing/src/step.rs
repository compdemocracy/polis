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
//! transaction on the worker's connection and commits it; `Step::run` then
//! decodes the capture, builds the plan (`Plan::build`) and writes its stored
//! form with no connection, on the step's own thread.
//!
//! **What is stored.** The output is the plan's stored form
//! (`routing-plan-stored/1`), the bytes a program that only draws reads back;
//! a form that reader would refuse is not stored. The stored form has the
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
use crate::capture::{ROUTING_CAPTURE_SCHEMA, RoutingCapture};
use crate::decode;
use crate::due::split_again;
use crate::settings::rule_hex;
use polis_queue_adapter::jobs::math::store::{self, JobContext, Output};
use polis_queue_adapter::jobs::math::{MathKind, Read, Step, StepFailure};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::sha256_hex;
use polis_routing_draw::{StoredBody, StoredPlan};
use polis_routing_plan::{BuildRefusal, NeededFrame, ParamSet, Plan, RuleConfig, SourceLimits};
use postgres::{Client, IsolationLevel};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
}

fn permanent(code: &str) -> StepFailure {
    StepFailure::permanent(code)
}

/// The step. Its limits are the ones admission decoded the capture under.
pub struct RoutingStep {
    limits: SourceLimits,
    code_digest: String,
}

impl RoutingStep {
    pub fn new(limits: SourceLimits) -> Self {
        Self::with_code_digest(limits, CODE_DIGEST.to_owned())
    }

    pub fn with_code_digest(limits: SourceLimits, code_digest: String) -> Self {
        Self {
            limits,
            code_digest,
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
            || m.capture.schema != ROUTING_CAPTURE_SCHEMA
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
        if let Some(p) = &m.previous {
            let id =
                Uuid::parse_str(&p.job_id).map_err(|_| permanent("routing_manifest_unreadable"))?;
            let row = store::result(&mut tx, job.env(), id)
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
        tx.commit().map_err(failed)?;
        Ok(Bound {
            manifest: m,
            capture,
        })
    }

    /// The computation: no connection, no clock, no file.
    fn compute(&self, job: &JobContext, b: Bound) -> Result<Output, StepFailure> {
        let m = b.manifest;
        let (update, _) =
            split_again(job.source_id()).ok_or_else(|| permanent("routing_manifest_mismatch"))?;
        let capture = RoutingCapture::from_stored(&b.capture)
            .map_err(|_| permanent("routing_capture_unreadable"))?;
        if sha256_hex(&b.capture) != m.capture.sha256
            || capture.zid() != m.zid
            || capture.math_env() != m.math_env
            || capture.math_tick() != m.capture.math_tick
            || capture.t() != m.capture.t
        {
            return Err(permanent("routing_capture_mismatch"));
        }
        let rule = rule_of(&m.rule).ok_or_else(|| permanent("routing_rule_unreadable"))?;
        let frames = decode::frames(&capture, &rule, &self.limits).map_err(|refusal| {
            permanent(&format!(
                "routing_frames_{}",
                code_name(&decode::refusal_name(&refusal))
            ))
        })?;
        let plan = Plan::build(&frames, &rule)
            .map_err(|refusal| permanent(&format!("routing_plan_{}", build_refusal(refusal))))?;
        let output = plan.to_stored();
        // What a program that only draws will read, read here as it will: a
        // result it would refuse is never stored.
        let back = StoredPlan::read(&output)
            .map_err(|refusal| permanent(&format!("routing_stored_form_{}", refusal.name())))?;
        if back.rule_digest() != &rule.digest() || back.source() != plan.source() {
            return Err(permanent("routing_stored_form_differs"));
        }
        let mut facts = json!({
            "math_tick": m.capture.math_tick,
            "skipped_updates": m.skipped_updates,
        });
        match back.body() {
            StoredBody::StoredWeights { map, entries } => {
                facts["weights"] = json!(entries);
                facts["stored_map"] = json!(map.is_some());
            }
            StoredBody::Uniform => {}
            StoredBody::Floor(f) => {
                facts["weights"] = json!(f.scored().len());
                facts["unscored"] = json!(f.unscored().len());
                facts["excluded"] = json!(f.excluded().len());
            }
        }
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
            plan_source: plan.source().as_str().to_owned(),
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
