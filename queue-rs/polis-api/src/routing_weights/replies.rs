//! Keep a draw's outcome beside the response until it is built. In particular,
//! never count a cache hit, a handback or work that outlived a reply deadline.
use super::cache::PlanRef;
use super::start::StoredScores;
use crate::js::{Js, Obj};
use polis_routing_draw::Fallback;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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
}

impl Draw {
    const NAMES: [&'static str; 11] = [
        "paired",
        "no_pair",
        "stale_refresh",
        "invalid_digest_or_source",
        "lock_busy",
        "different_rule_or_label",
        "inactive_chain",
        "missing_counts",
        "inconsistent_counts",
        "missing_stage",
        "draw_refused",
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
        for (name, count) in Draw::NAMES.into_iter().zip(&self.draws) {
            body.set(name, Js::Num(count.load(Ordering::Relaxed) as f64));
        }
        Js::Obj(body)
    }
}

pub(crate) static POST: Counts = Counts::new();
pub(crate) static GET: Counts = Counts::new();

/// None for off, unlisted and legacy misses. Keep the reason for a listed
/// miss through admission without allocating or asking the cache twice.
pub(crate) type LivePlan = Result<PlanRef, Draw>;
