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

use super::cache::RoutingWeightsCache;
use super::load::Chain;
use polis_routing_draw::cache::{Lookup, MissReason, StatedUpdate};
use polis_routing_draw::{Drawn, Fallback, PlanDraw};
use std::sync::atomic::Ordering;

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
    /// The facts read with the plan: the math update its weights are for
    /// (`order_key`, the math engine's tick), the updates skipped, and the
    /// chain's state as of the read.
    pub(crate) fn update(&self) -> &StatedUpdate {
        &self.update
    }
}

/// Why nothing was drawn from stored weights. Closed, and it carries no
/// comment id; the caller draws today's way on every one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    /// No plan to draw from: not configured, none held, or the lock busy.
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
