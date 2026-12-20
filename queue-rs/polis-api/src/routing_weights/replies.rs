//! Keep a draw's outcome beside the response until it is built. In particular,
//! never count a cache hit, a handback or work that outlived a reply deadline.
use super::cache::{PlanRef, RoutingWeightsCache};
use super::start::StoredScores;
use crate::js::{Js, Obj};
use polis_routing_draw::Fallback;
use polis_routing_draw::cache::{CachedPlan, Lookup, MissReason};
use polis_routing_draw::chain::ChainState;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Draw {
    Paired,
    NoPair,
    Stale,
    Invalid,
    Busy,
    DifferentRuleOrLabel,
    Inactive,
    MissingCounts,
    InconsistentCounts,
    MissingStage,
    Refused,
    Stored,
    NoPlan,
    MathUpdateMoved,
}

impl Draw {
    const NAMES: [(Self, &'static str); 14] = [
        (Self::Paired, "paired"),
        (Self::NoPair, "no_pair"),
        (Self::Stale, "stale_refresh"),
        (Self::Invalid, "invalid_digest_or_source"),
        (Self::Busy, "lock_busy"),
        (Self::DifferentRuleOrLabel, "different_rule_or_label"),
        (Self::Inactive, "inactive_chain"),
        (Self::MissingCounts, "missing_counts"),
        (Self::InconsistentCounts, "inconsistent_counts"),
        (Self::MissingStage, "missing_stage"),
        (Self::Refused, "draw_refused"),
        (Self::Stored, "stored"),
        (Self::NoPlan, "no_plan"),
        (Self::MathUpdateMoved, "math_update_moved"),
    ];

    pub(crate) fn outcome(pick: Result<i32, Fallback>, counts: Option<(i64, i64)>) -> Self {
        match pick {
            Ok(_) => Self::Paired,
            Err(Fallback::MissingStage) => match counts {
                None => Self::MissingCounts,
                Some((remaining, total)) if remaining < 0 || remaining > total => {
                    Self::InconsistentCounts
                }
                Some(_) => Self::MissingStage,
            },
            Err(_) => Self::Refused,
        }
    }
}

#[derive(Default)]
pub(crate) struct Counts {
    draws: [AtomicU64; Draw::NAMES.len()],
    reason: OnceLock<&'static str>,
}

impl Counts {
    const fn new() -> Self {
        Self {
            draws: [const { AtomicU64::new(0) }; Draw::NAMES.len()],
            reason: OnceLock::new(),
        }
    }

    pub(crate) fn refused(&self, reason: &'static str) {
        let _ = self.reason.set(reason);
    }

    pub(crate) fn refusal(&self) -> Option<Js> {
        let mut body = Obj::new();
        body.set("reason", Js::Str((*self.reason.get()?).into()));
        Some(Js::Obj(body))
    }

    pub(crate) fn record(&self, draw: Option<Draw>) {
        if let Some(draw) = draw {
            self.draws[draw as usize].fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn health(&self, scores: &StoredScores) -> Js {
        let mut body = Obj::new();
        body.set("rule_sha256", Js::Str(scores.rule_sha256()));
        if let Some(stats) = scores.pair_stats() {
            body.set(
                "diagnostic_failures",
                Js::Num(stats.diagnostic_failures.load(Ordering::Relaxed) as f64),
            );
            body.set(
                "different_rule_or_label_reads",
                Js::Num(stats.different_rule_or_label.load(Ordering::Relaxed) as f64),
            );
        }
        for (name, value) in scores.counts() {
            body.set(name, Js::Num(value as f64));
        }
        let stored = scores.is_stored_weights();
        for (draw, name) in Draw::NAMES {
            let include = match draw {
                Draw::Paired
                | Draw::NoPair
                | Draw::MissingCounts
                | Draw::InconsistentCounts
                | Draw::MissingStage => !stored,
                Draw::Stored | Draw::NoPlan | Draw::MathUpdateMoved => stored,
                _ => true,
            };
            if include {
                let count = self.draws[draw as usize].load(Ordering::Relaxed);
                body.set(name, Js::Num(count as f64));
            }
        }
        Js::Obj(body)
    }
}

pub(crate) static POST: Counts = Counts::new();
pub(crate) static GET: Counts = Counts::new();

/// None for off, unlisted and legacy misses. Keep the reason for a listed
/// miss through admission without allocating or asking the cache twice.
pub(crate) type LivePlan = Result<PlanRef, Draw>;

/// The vote may commit after the loader has stopped serving the plan
/// admission saw. Only stored-weights/1 checks again at the draw.
#[derive(Clone)]
pub(crate) enum PostPlan {
    Stored {
        held: PlanRef,
        cache: Arc<RoutingWeightsCache>,
    },
    Other(PlanRef),
}

impl PostPlan {
    pub(crate) fn for_draw(&self, update: Option<(i64, i64)>) -> Result<&CachedPlan, Draw> {
        let (held, cache) = match self {
            Self::Other(held) => return Ok(held.plan()),
            Self::Stored { held, cache } => (held, cache),
        };
        let expected = held.math_update().ok_or(Draw::Invalid)?;
        if update != Some(expected) {
            return Err(Draw::MathUpdateMoved);
        }
        if cache.is_stale() {
            return Err(Draw::Stale);
        }
        match cache.lookup(held.key()) {
            // A new job may have published identical bytes for this update.
            Lookup::Hit(now) if now.update().chain_state != ChainState::Active => {
                Err(Draw::Inactive)
            }
            Lookup::Hit(now) if now.math_update() != update => Err(Draw::MathUpdateMoved),
            Lookup::Hit(now) if now.update().output_sha256 != held.update().output_sha256 => {
                Err(Draw::Stale)
            }
            Lookup::Hit(_) => Ok(held.plan()),
            Lookup::Miss(MissReason::LockBusy) => Err(Draw::Busy),
            Lookup::Miss(MissReason::LockPoisoned) => Err(Draw::Invalid),
            Lookup::Miss(_) => Err(Draw::NoPlan),
        }
    }
}
