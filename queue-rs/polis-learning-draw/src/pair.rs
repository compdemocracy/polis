//! Two-item form of the guarded arm. Never blocks or replaces a real reply.
//! This API consumes draws made independently by a caller using the same
//! candidate pool and weight generation. Optional second() handles the B draw.
use crate::{Active, Candidate, HISTORY, Mode, Refusal, Response, Variant};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Decision {
    Disabled,
    Protected,
    Coin,
    Same,
    Tie,
    FirstBetter,
    SecondBetter,
    MissingSecond,
    InvalidFirst,
    InvalidSecond,
    Refused(Refusal),
}

/// Conditional result only. No marginal probability can be derived
/// from the two contenders alone.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct Conditional {
    pub tid: i32,
    pub decision: Decision,
}

/// Only construct this via challenge(). A caller needs no second draw
/// if challenge() returns Err. Err carries the unchanged ordinary winner.
pub struct Challenge {
    first: i32,
    weight: f64,
    model: Variant,
}

pub fn challenge(
    mode: Mode,
    model: Variant,
    first: Candidate,
    coin: f64,
) -> Result<Challenge, Conditional> {
    let keep = |decision| {
        Err(Conditional {
            tid: first.tid,
            decision,
        })
    };
    if mode != Mode::Shadow {
        return keep(Decision::Disabled);
    }
    if first.protected {
        return keep(Decision::Protected);
    }
    if first.tid < 0 || first.base_weight <= 0. || !first.base_weight.is_finite() {
        return keep(Decision::InvalidFirst);
    }
    if !(0.0..1.0).contains(&coin) {
        return keep(Decision::Refused(Refusal::Unit));
    }
    if coin < 0.5 {
        return keep(Decision::Coin);
    }
    Ok(Challenge {
        first: first.tid,
        weight: first.base_weight,
        model,
    })
}

pub const MAX_POOL: usize = 40_000;

impl Challenge {
    /// Optional in-memory second draw. The caller supplies exactly the
    /// unique ordered eligible candidates used for A. It certifies eligibility
    /// and uniqueness. The protection flags and raw weights are from one generation.
    /// On failure pass None to finish, preserving A. Never retry.
    pub fn second(&self, pool: &[Candidate], unit: f64) -> Option<Candidate> {
        if !(0.0..1.0).contains(&unit) || !(1..=MAX_POOL).contains(&pool.len()) {
            return None;
        }
        let mut q = 0.;
        let mut found = false;
        for c in pool {
            if c.tid < 0 || c.base_weight < 0. || !c.base_weight.is_finite() {
                return None;
            }
            if c.tid == self.first {
                if found || c.protected || c.base_weight != self.weight {
                    return None;
                }
                found = true;
            }
            if !c.protected {
                q += c.base_weight;
            }
        }
        if !found || !q.is_finite() || q <= 0. {
            return None;
        }
        let target = unit * q;
        let mut mass = 0.;
        let mut last = None;
        for &b in pool {
            if !b.protected && b.base_weight > 0. {
                mass += b.base_weight;
                last = Some(b);
                if target < mass {
                    break;
                }
            }
        }
        last
    }

    /// B comes from the unprotected ordinary lottery, with replacement.
    /// The pair and history are consumed synchronously in shadow memory.
    /// All failures retain A. IDs remain local to the admitted conversation.
    pub fn finish(
        self,
        active: Option<Active<'_>>,
        history: &[Response],
        second: Option<Candidate>,
    ) -> Conditional {
        let keep = |decision| Conditional {
            tid: self.first,
            decision,
        };
        let Some(b) = second else {
            return keep(Decision::MissingSecond);
        };
        if b.protected || b.tid < 0 || b.base_weight <= 0. || !b.base_weight.is_finite() {
            return keep(Decision::InvalidSecond);
        }
        if b.tid == self.first {
            return keep(Decision::Same);
        }
        let Some(m) = active else {
            return keep(Decision::Refused(Refusal::MissingSnapshot));
        };
        if history.len() != HISTORY
            || history.iter().enumerate().any(|(i, h)| {
                h.tid < 0
                    || h.tid == b.tid
                    || h.tid == self.first
                    || history[..i].iter().any(|r| r.tid == h.tid)
            })
        {
            return keep(Decision::Refused(Refusal::History));
        }
        match m.utilities(self.model, history, &[self.first, b.tid]) {
            Err(r) => keep(Decision::Refused(r)),
            Ok(values) if values[1] > values[0] => Conditional {
                tid: b.tid,
                decision: Decision::SecondBetter,
            },
            Ok(values) if values[0] > values[1] => keep(Decision::FirstBetter),
            Ok(_) => keep(Decision::Tie),
        }
    }
}
