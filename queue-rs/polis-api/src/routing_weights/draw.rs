//! One draw over a held plan.
//!
//! For a conversation and a rule, the candidate comments a request's query
//! returned and the request's own unit (the random number today's draw
//! uses), the answer is the comment the stored weights pick, with the facts
//! read with them, or a named miss. A miss of any kind means one thing: the
//! caller draws today's way, on the same candidates and the same unit.
//!
//! - **Memory only.** The plan is looked up in the cache (`try_lock`; a held
//!   lock is a miss) and the draw runs after the lock is released, over this
//!   request's own reference to the plan. Nothing here waits, reads, starts a
//!   read, sends anything or keeps time: a plan held is drawn from, however
//!   long ago it was read, and how far it trails is a fact in the answer.
//! - **A comment with no stored score** is the stored plan's rule to decide
//!   (`StoredPlan::draw`), not this module's. `stored-weights/1` counts it as
//!   1, as today's draw does; the floor counts it as 1 when the plan lists
//!   the comment as unscored, and refuses the draw (`needs_baseline`) when
//!   the comment is newer than the plan.
//! - **What it costs.** Work in proportion to the candidates (n log n), at
//!   most the plan's own bound of them; a longer list is a miss before any
//!   copy. The caller decides where it runs.

use super::cache::{PlanRef, RoutingWeightsCache};
#[cfg(test)]
use super::load::Chain;
#[cfg(test)]
use polis_routing_draw::cache::Lookup;
use polis_routing_draw::cache::{MissReason, StatedUpdate};
use polis_routing_draw::{Drawn, Fallback, PlanDraw, StoredPair};
use std::sync::atomic::Ordering;

/// Both replies count visible comments in (remaining, total) order.
/// Passes count too. Neither muting nor a request's exclusions change stage.
pub(crate) fn paired_tid(
    plan: &StoredPair,
    ids: &[i32],
    unit: f64,
    counts: Option<(i64, i64)>,
) -> Result<i32, Fallback> {
    let stage = counts
        .filter(|&(remaining, total)| remaining >= 0 && remaining <= total)
        .and_then(|(remaining, total)| total.checked_sub(remaining));
    plan.draw(ids, unit, stage).map(|draw| draw.tid())
}

/// A comment drawn from stored weights, and what they say they are.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeldDraw {
    draw: PlanDraw,
    update: StatedUpdate,
}

impl HeldDraw {
    /// The comment picked: one of the candidates given.
    pub(crate) fn tid(&self) -> i32 {
        self.draw.tid()
    }
    /// The receipt: the comment, the chance it had, and what drew it.
    pub(crate) fn drawn(&self) -> &Drawn {
        self.draw.drawn()
    }
    /// The facts read with the plan: its reset-safe `order_key`, Python's
    /// `math_tick`, the updates skipped, and the chain's state as of the read.
    pub(crate) fn update(&self) -> &StatedUpdate {
        &self.update
    }
}

/// Why nothing was drawn from stored weights. Closed, and it carries no
/// comment id; the caller draws today's way on every one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No plan to draw from: not configured, none held, or the lock busy.
    #[cfg_attr(not(test), allow(dead_code))]
    Lookup(MissReason),
    /// The plan held refused these candidates or this unit.
    Refused(Fallback),
}

impl Miss {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Lookup(reason) => reason.name(),
            Self::Refused(reason) => reason.name(),
        }
    }
}

/// Draws one of `candidates` (the request's, in its query's order) with
/// `unit` from the plan held for `chain`.
#[cfg(test)]
pub(crate) fn draw(
    cache: &RoutingWeightsCache,
    chain: &Chain,
    candidates: &[i32],
    unit: f64,
) -> Result<HeldDraw, Miss> {
    let held = match cache.lookup(&chain.key()) {
        Lookup::Hit(held) => held,
        Lookup::Miss(reason) => return Err(Miss::Lookup(reason)),
    };
    draw_held(cache, &held, candidates, unit)
}

/// Draws one of `candidates` with `unit` from an already-checked `PlanRef`.
pub(crate) fn draw_held(
    cache: &RoutingWeightsCache,
    held: &PlanRef,
    candidates: &[i32],
    unit: f64,
) -> Result<HeldDraw, Miss> {
    match held.plan().draw(candidates, unit) {
        Ok(draw) => Ok(HeldDraw {
            draw,
            update: held.update().clone(),
        }),
        Err(reason) => {
            cache.counts().refused.fetch_add(1, Ordering::Relaxed);
            Err(Miss::Refused(reason))
        }
    }
}
