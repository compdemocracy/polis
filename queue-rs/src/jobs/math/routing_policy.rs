//! Pure typed Rust policy for `routing_weights` heads (`public.math_routing_heads`).
//!
//! All failure classification, retry backoff, oversized-source recheck,
//! operator rearm recognition, NULL-preserving source metadata comparison, and
//! build-rank/digest handover decisions live here in Rust rather than in SQL.
//! Changing models, retry schedules, or classification never requires DDL.

use uuid::Uuid;

/// Error code emitted when live `math_routing_source` changed before publish.
/// Attempt ends permanently with this code and its root is superseded in one
/// transaction so Rust immediately reconsiders the live update without charging
/// a failure or clearing an unrelated stop.
pub const SOURCE_SUPERSEDED: &str = "routing_source_superseded";

/// Durable `math_job_chains.state_reason` set by an operator's explicit
/// checked rearm transaction (`state = 'superseded'`). Rust treats this
/// exact reason as due once even when source metadata has not changed.
pub const OPERATOR_REARM_REASON: &str = "operator_rearmed";

/// The five recoverable lost-job error codes (matching `due::LOST_REASONS`):
/// none says anything about the input, so a stopped chain carrying one of
/// these remains recoverable on restart and on new updates.
pub const LOST_REASONS: [&str; 5] = [
    "math_context_unreadable",
    "math_reads_failed",
    "routing_reads_failed",
    "math_finish_failed",
    "math_step_not_started",
];

/// Default minimum age (seconds) before rechecking an `over_limit` capture
/// refusal when the source or limits changed.
pub const DEFAULT_OVER_LIMIT_RECHECK_SECS: u64 = 300;

/// Exact source metadata tuple from `math_main` / `math_routing_source`.
/// Preserves nullable `modified` and `vote_ts` without collapsing `None` to `0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceTuple {
    pub tick: i64,
    pub modified: Option<i64>,
    pub vote_ts: Option<i64>,
}

/// Pure Rust policy parameters (configured via environment, zero DDL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingHeadPolicy {
    /// Per-repeat backoff delays in seconds after a lost job on one update.
    /// `[0]` repeats immediately; `[60, 120]` waits 60 s before the 1st repeat
    /// and 120 s before the 2nd repeat (skipping document capture while waiting).
    pub transient_backoff_secs: Vec<u64>,
    /// Minimum age (seconds) before rechecking an `over_limit` refusal on a
    /// changed source generation.
    pub over_limit_recheck_secs: u64,
}

impl Default for RoutingHeadPolicy {
    fn default() -> Self {
        Self {
            transient_backoff_secs: vec![0],
            over_limit_recheck_secs: DEFAULT_OVER_LIMIT_RECHECK_SECS,
        }
    }
}

/// Classification of a committed job failure code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    /// Live source moved before publish: supersede root with zero failure charge.
    SourceSuperseded,
    /// Lost job (`lease_expired` or one of the 5 `LOST_REASONS`): stop chain
    /// without a permanent terminal block so bounded recovery can proceed.
    Lost { record_reason: bool },
    /// Permanent refusal or mismatch (e.g. `routing_plan_refused`): stop chain
    /// with `last_failure_reason` set; stays stopped across ticks, restarts,
    /// and new builds until explicit operator rearm.
    Permanent,
}

/// Single Rust classifier shared by immediate worker failure (`fail_routing`),
/// dead-chain sweep, and admission recovery after restart.
pub fn classify_failure(code: &str) -> FailureClass {
    if code == SOURCE_SUPERSEDED {
        return FailureClass::SourceSuperseded;
    }
    if code == "lease_expired" {
        return FailureClass::Lost {
            record_reason: false,
        };
    }
    if LOST_REASONS.contains(&code) {
        return FailureClass::Lost {
            record_reason: true,
        };
    }
    FailureClass::Permanent
}

/// Returns whether a chain's `last_failure_reason` represents a permanent stop
/// (not one of the five recoverable `LOST_REASONS`).
pub fn is_permanent_failure_reason(reason: Option<&str>) -> bool {
    reason.is_some_and(|r| !r.is_empty() && !LOST_REASONS.contains(&r))
}

/// Build-fence status comparing the head row's `(build_rank, build_digest)`
/// against this process's `(my_rank, my_digest)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildFenceStatus {
    /// Head row is absent or inherited (`build_rank == 0, build_digest == None`).
    Unclaimed,
    /// Exact same rank and code digest.
    SameBuild,
    /// Process rank is strictly lower than head's durable high-water mark.
    LowerRankFenced,
    /// Same rank with a different code digest: fail visibly!
    SameRankDigestConflict,
    /// Process rank is strictly higher than head's rank.
    HigherRank,
}

pub fn check_build_fence(
    head_rank: i64,
    head_digest: Option<&str>,
    my_rank: i64,
    my_digest: &str,
) -> BuildFenceStatus {
    if head_rank <= 0 {
        return BuildFenceStatus::Unclaimed;
    }
    if my_rank < head_rank {
        return BuildFenceStatus::LowerRankFenced;
    }
    if my_rank == head_rank {
        if head_digest == Some(my_digest) {
            BuildFenceStatus::SameBuild
        } else {
            BuildFenceStatus::SameRankDigestConflict
        }
    } else {
        BuildFenceStatus::HigherRank
    }
}

/// Whether a head is still in backoff after a lost job on the same update.
/// `prior_repeats` is the number of `;again:` entries already on the dead tail
/// (`0` = first retry after original loss). Returns `Some(remaining_secs)` when
/// capture must be skipped, `None` when eligible now.
pub fn lost_job_backoff_remaining(
    policy: &RoutingHeadPolicy,
    prior_repeats: usize,
    tail_age_secs: Option<f64>,
) -> Option<u64> {
    if policy.transient_backoff_secs.is_empty() {
        return None;
    }
    let idx = prior_repeats.min(policy.transient_backoff_secs.len() - 1);
    let required = policy.transient_backoff_secs[idx];
    if required == 0 {
        return None;
    }
    let elapsed = tail_age_secs.unwrap_or(0.0).max(0.0);
    if elapsed >= required as f64 {
        None
    } else {
        Some((required as f64 - elapsed).ceil() as u64)
    }
}

/// Encodes source metadata and limits digest into `math_job_chains.refused_source_id`
/// (within the 256-byte column cap, zero extra table columns).
pub fn encode_refusal_source_id(
    source: SourceTuple,
    limits_digest: &str,
    outcome_tag: &str,
) -> String {
    let mod_s = source
        .modified
        .map_or_else(|| "none".to_owned(), |v| v.to_string());
    let vt_s = source
        .vote_ts
        .map_or_else(|| "none".to_owned(), |v| v.to_string());
    let lim = &limits_digest[..limits_digest.len().min(16)];
    let s = format!(
        "tick:{};mod:{mod_s};vt:{vt_s};lim:{lim};kind:{outcome_tag}",
        source.tick
    );
    s.chars().take(256).collect()
}

/// Decodes a Rust-encoded `refused_source_id` if present.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedRefusal {
    pub source: SourceTuple,
    pub limits_prefix: String,
    pub kind: String,
}

pub fn decode_refusal_source_id(raw: &str) -> Option<DecodedRefusal> {
    let mut tick = None;
    let mut modified = None;
    let mut vote_ts = None;
    let mut lim = None;
    let mut kind = None;
    for part in raw.split(';') {
        if let Some(v) = part.strip_prefix("tick:") {
            tick = v.parse::<i64>().ok();
        } else if let Some(v) = part.strip_prefix("mod:") {
            modified = Some(if v == "none" {
                None
            } else {
                Some(v.parse::<i64>().ok()?)
            });
        } else if let Some(v) = part.strip_prefix("vt:") {
            vote_ts = Some(if v == "none" {
                None
            } else {
                Some(v.parse::<i64>().ok()?)
            });
        } else if let Some(v) = part.strip_prefix("lim:") {
            lim = Some(v.to_owned());
        } else if let Some(v) = part.strip_prefix("kind:") {
            kind = Some(v.to_owned());
        }
    }
    Some(DecodedRefusal {
        source: SourceTuple {
            tick: tick?,
            modified: modified?,
            vote_ts: vote_ts?,
        },
        limits_prefix: lim?,
        kind: kind?,
    })
}

/// Whether an `over_limit` capture refusal should be skipped before opening
/// `math_main.data` (`true` = skip capture, `false` = recheck now).
pub fn should_skip_over_limit_refusal(
    policy: &RoutingHeadPolicy,
    refused_source_id: Option<&str>,
    live: SourceTuple,
    limits_digest: &str,
    refusal_age_secs: Option<f64>,
) -> bool {
    let Some(raw) = refused_source_id else {
        return false;
    };
    let Some(dec) = decode_refusal_source_id(raw) else {
        return false;
    };
    if dec.kind != "over_limit" {
        return false;
    }
    let my_lim = &limits_digest[..limits_digest.len().min(16)];
    if dec.limits_prefix != my_lim {
        // Limits changed (e.g. operator raised byte cap): recheck immediately.
        return false;
    }
    if dec.source == live {
        // Identical source generation & identical limits: stay skipped without reading doc.
        return true;
    }
    // Changed source generation: allow bounded recheck once refusal_age_secs >= over_limit_recheck_secs.
    let elapsed = refusal_age_secs.unwrap_or(0.0).max(0.0);
    elapsed < policy.over_limit_recheck_secs as f64
}

/// Exact chain-transition action chosen by Rust before calling `routing_admit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmitAction {
    ContinueChain {
        root_job_id: Uuid,
        previous_job_id: Uuid,
        previous_tick: i64,
        previous_output_sha256: String,
        skipped_updates: i64,
    },
    NewRoot {
        end_active: Option<(Uuid, Uuid, &'static str, String)>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_classification_separates_superseded_lost_and_permanent() {
        assert_eq!(
            classify_failure(SOURCE_SUPERSEDED),
            FailureClass::SourceSuperseded
        );
        assert_eq!(
            classify_failure("lease_expired"),
            FailureClass::Lost {
                record_reason: false
            }
        );
        for code in LOST_REASONS {
            assert_eq!(
                classify_failure(code),
                FailureClass::Lost {
                    record_reason: true
                },
                "expected lost class for {code}"
            );
            assert!(!is_permanent_failure_reason(Some(code)));
        }
        assert_eq!(
            classify_failure("routing_plan_refused"),
            FailureClass::Permanent
        );
        assert!(is_permanent_failure_reason(Some("routing_plan_refused")));
        assert!(!is_permanent_failure_reason(None));
    }

    #[test]
    fn build_fence_rejects_lower_rank_and_same_rank_digest_conflict() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        assert_eq!(
            check_build_fence(0, None, 2_053_005, &a),
            BuildFenceStatus::Unclaimed
        );
        assert_eq!(
            check_build_fence(2_053_005, Some(&a), 2_053_005, &a),
            BuildFenceStatus::SameBuild
        );
        assert_eq!(
            check_build_fence(2_053_006, Some(&b), 2_053_005, &a),
            BuildFenceStatus::LowerRankFenced
        );
        assert_eq!(
            check_build_fence(2_053_005, Some(&a), 2_053_005, &b),
            BuildFenceStatus::SameRankDigestConflict
        );
        assert_eq!(
            check_build_fence(2_053_005, Some(&a), 2_053_006, &b),
            BuildFenceStatus::HigherRank
        );
    }

    #[test]
    fn backoff_and_over_limit_skip_before_capture_and_recover_on_shrink() {
        let policy = RoutingHeadPolicy {
            transient_backoff_secs: vec![60, 120],
            over_limit_recheck_secs: 300,
        };
        assert_eq!(lost_job_backoff_remaining(&policy, 0, Some(10.0)), Some(50));
        assert_eq!(lost_job_backoff_remaining(&policy, 0, Some(61.0)), None);
        assert_eq!(lost_job_backoff_remaining(&policy, 1, Some(80.0)), Some(40));
        assert_eq!(lost_job_backoff_remaining(&policy, 1, Some(121.0)), None);

        let lim = "f".repeat(64);
        let s1 = SourceTuple {
            tick: 10,
            modified: None,
            vote_ts: Some(1000),
        };
        let s1_zero_mod = SourceTuple {
            tick: 10,
            modified: Some(0),
            vote_ts: Some(1000),
        };
        assert_ne!(
            s1, s1_zero_mod,
            "None modified must never collapse to Some(0)"
        );
        let enc = encode_refusal_source_id(s1, &lim, "over_limit");
        assert!(should_skip_over_limit_refusal(
            &policy,
            Some(&enc),
            s1,
            &lim,
            Some(500.0)
        ));
        assert!(should_skip_over_limit_refusal(
            &policy,
            Some(&enc),
            s1_zero_mod,
            &lim,
            Some(10.0)
        ));
        assert!(!should_skip_over_limit_refusal(
            &policy,
            Some(&enc),
            s1_zero_mod,
            &lim,
            Some(305.0)
        ));
        let new_lim = "e".repeat(64);
        assert!(!should_skip_over_limit_refusal(
            &policy,
            Some(&enc),
            s1,
            &new_lim,
            Some(1.0)
        ));
    }
}
