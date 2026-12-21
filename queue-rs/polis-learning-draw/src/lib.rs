//! Offline shadow lotteries for a bounded, preloaded candidate set.
//! No socket, filesystem, database, lock, RNG or clock dependency in selection.
//! The caller keeps its original draw regardless of any outcome here.
#![forbid(unsafe_code)]
pub mod importance;
mod model;
pub mod pair;
pub use model::{Expected, MAX_AGE_MS, MAX_BYTES, Snapshot, Variant};

pub const HISTORY: usize = 5;
pub const LIMIT: usize = 64;
pub const PROBES: usize = 32;
pub const TIE: f64 = 1e-12;

#[derive(Clone, Copy)]
pub enum Answer {
    Agree,
    Disagree,
    Pass,
}
#[derive(Clone, Copy)]
pub struct Response {
    pub tid: i32,
    pub answer: Answer,
}
#[derive(Clone, Copy)]
pub struct Candidate {
    pub tid: i32,
    pub base_weight: f64,
    /// Protect metadata, low counts, and unknowns. See protected().
    pub protected: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Off,
    Shadow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    Uniform,
    Base,
    Guarded,
    GuardedText,
    /// Keep the original probability for every protected item and share
    /// the remaining mass among the best positive-weight alternatives.
    /// Unlike Guarded, this may give an established comment no exposure.
    ProtectedMax,
    HalfLearning,
    TenthLearning,
    TenthText,
    Learning,
    TextLearning,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Refusal {
    Off,
    Unit,
    Size,
    Candidate,
    Weight,
    History,
    MissingSnapshot,
    Generation,
    Variant,
    UnscopedStatement,
    Numerics,
}

/// Only an independently supplied active generation can authorize observation.
#[derive(Clone, Copy)]
pub struct Active<'a> {
    pub snapshot: &'a Snapshot,
    pub expected: &'a Expected,
    pub now_ms: i64,
}

pub struct ShadowInput<'a> {
    pub mode: Mode,
    pub active: Option<Active<'a>>,
    pub history: &'a [Response],
    pub candidates: &'a [Candidate],
}

/// No participant key, individual position, exports, or automatic logging.
pub struct Plan {
    tids: [i32; LIMIT],
    probabilities: [f64; LIMIT],
    utility: Option<[f64; LIMIT]>,
    len: usize,
}
pub struct ShadowPick {
    pub tid: i32,
    pub probability: f64,
    pub index: usize,
}
impl Plan {
    pub fn probabilities(&self) -> &[f64] {
        &self.probabilities[..self.len]
    }
    pub fn utilities(&self) -> Option<&[f64]> {
        self.utility.as_ref().map(|x| &x[..self.len])
    }
    /// Half-open cumulative intervals in the supplied order. Roundoff at
    /// the top can only select the final positive-mass candidate.
    pub fn draw(&self, unit: f64) -> Result<ShadowPick, Refusal> {
        if !(0.0..1.0).contains(&unit) {
            return Err(Refusal::Unit);
        }
        let mut total = 0.0;
        let mut last = None;
        for (index, &p) in self.probabilities().iter().enumerate() {
            if p > 0.0 {
                last = Some(ShadowPick {
                    tid: self.tids[index],
                    probability: p,
                    index,
                });
                total += p;
                if unit < total {
                    break;
                }
            }
        }
        last.ok_or(Refusal::Numerics)
    }
}

impl ShadowInput<'_> {
    /// Immutable snapshot, caller-retained eligibility. A refusal describes
    /// why no comparison is available. It must never fail an ordinary offer.
    pub fn plan(&self, arm: Arm) -> Result<Plan, Refusal> {
        if self.mode != Mode::Shadow {
            return Err(Refusal::Off);
        }
        let n = self.candidates.len();
        if !(1..=LIMIT).contains(&n) {
            return Err(Refusal::Size);
        }
        if self.history.len() != HISTORY {
            return Err(Refusal::History);
        }
        for (i, h) in self.history.iter().enumerate() {
            if h.tid < 0 || self.history[..i].iter().any(|o| o.tid == h.tid) {
                return Err(Refusal::History);
            }
        }
        let mut total = 0.0;
        let mut tids = [0; LIMIT];
        for (i, c) in self.candidates.iter().enumerate() {
            if c.tid < 0
                || tids[..i].contains(&c.tid)
                || self.history.iter().any(|o| o.tid == c.tid)
            {
                return Err(Refusal::Candidate);
            }
            tids[i] = c.tid;
            if !c.base_weight.is_finite() || c.base_weight < 0.0 {
                return Err(Refusal::Weight);
            }
            total += c.base_weight;
        }
        if total <= 0.0 || !total.is_finite() {
            return Err(Refusal::Weight);
        }
        let mut plan = Plan {
            tids,
            probabilities: [0.; LIMIT],
            utility: None,
            len: n,
        };
        let p = &mut plan.probabilities[..n];
        if arm == Arm::Uniform {
            p.fill(1. / n as f64);
            return Ok(plan);
        }
        if matches!(
            arm,
            Arm::Base
                | Arm::Guarded
                | Arm::GuardedText
                | Arm::ProtectedMax
                | Arm::HalfLearning
                | Arm::TenthLearning
                | Arm::TenthText
        ) {
            for (dst, c) in p.iter_mut().zip(self.candidates) {
                *dst = c.base_weight / total;
                if c.base_weight > 0. && *dst == 0. {
                    return Err(Refusal::Weight);
                }
            }
            if arm == Arm::Base {
                return Ok(plan);
            }
        }
        let active = self.active.ok_or(Refusal::MissingSnapshot)?;
        let variant = if matches!(arm, Arm::TextLearning | Arm::GuardedText | Arm::TenthText) {
            Variant::Text
        } else {
            Variant::Votes
        };
        let values = active.utilities(variant, self.history, &tids[..n])?;
        if matches!(arm, Arm::Guarded | Arm::GuardedText | Arm::ProtectedMax) {
            if arm == Arm::ProtectedMax {
                protected_max(p, &values[..n], self.candidates)?;
            } else {
                protect(p, &values[..n], self.candidates)?;
            }
            plan.utility = Some(values);
            return Ok(plan);
        }
        let best = values[..n]
            .iter()
            .copied()
            .fold(f64::NEG_INFINITY, f64::max);
        let winners = values[..n].iter().filter(|&&v| v >= best - TIE).count();
        if winners == 0 {
            return Err(Refusal::Numerics);
        }
        let alpha = match arm {
            Arm::HalfLearning => 0.5,
            Arm::TenthLearning | Arm::TenthText => 0.1,
            _ => 1.0,
        };
        for (mass, &score) in p.iter_mut().zip(&values) {
            let bonus = if score >= best - TIE {
                alpha / winners as f64
            } else {
                0.
            };
            let mixed = (1. - alpha) * *mass + bonus;
            if *mass > 0. && mixed == 0. {
                return Err(Refusal::Weight);
            }
            *mass = mixed;
        }
        plan.utility = Some(values);
        Ok(plan)
    }
}

pub fn protected(count: Option<u32>, metadata: Option<bool>) -> bool {
    !matches!((count, metadata), (Some(20..), Some(false)))
}

// The eligible set for this maximum excludes zero-mass items even in a tie.
// The model has already checked every score for finiteness. Use the same
// tolerance as Learning, and sum free mass directly to avoid cancellation
// when almost everything is protected.
fn protected_max(p: &mut [f64], scores: &[f64], c: &[Candidate]) -> Result<(), Refusal> {
    let free = p
        .iter()
        .zip(scores)
        .zip(c)
        .filter(|((mass, _), item)| !item.protected && **mass > 0.);
    let mut q = 0.;
    let mut best = f64::NEG_INFINITY;
    for ((&mass, &score), _) in free.clone() {
        q += mass;
        best = best.max(score);
    }
    if q == 0. {
        return Ok(());
    }
    let threshold = best - TIE;
    let count = free.filter(|((_, score), _)| **score >= threshold).count();
    let share = q / count as f64;
    if !share.is_finite() || share <= 0. {
        return Err(Refusal::Numerics);
    }
    for ((mass, &score), item) in p.iter_mut().zip(scores).zip(c) {
        if !item.protected && *mass > 0. {
            *mass = if score >= threshold { share } else { 0. };
        }
    }
    Ok(())
}

// Preserve every protected probability exactly. On the unprotected remainder,
// use 1/2 base and 1/2 better of two independent base draws, allowing repeats.
// Equal utility splits the two-draw contribution evenly.
fn protect(p: &mut [f64], scores: &[f64], c: &[Candidate]) -> Result<(), Refusal> {
    let mut masses = [0.0; LIMIT];
    for ((dst, &base), candidate) in masses.iter_mut().zip(p.iter()).zip(c) {
        if !candidate.protected {
            *dst = base;
        }
    }
    let q = masses[..c.len()].iter().sum::<f64>();
    if q == 0. {
        return Ok(());
    }
    for (i, v) in p.iter_mut().enumerate() {
        if c[i].protected || *v == 0. {
            continue;
        }
        let mut less = 0.;
        let mut equal = 0.;
        for (&score, &mass) in scores.iter().zip(&masses) {
            if score < scores[i] {
                less += mass;
            } else if score == scores[i] {
                equal += mass;
            }
        }
        let g = *v * (0.5 + 0.5 * (2. * less + equal) / q);
        if !g.is_finite() || g <= 0. {
            return Err(Refusal::Numerics);
        }
        *v = g;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod test_data;

impl ShadowInput<'_> {
    /// Compare known, unprotected comments while reserving the ordinary
    /// probability of every other eligible item. An unrepresented history
    /// response still declines the entire comparison. No invented utility
    /// is exposed for a comment with no row. Callers retain the base draw.
    pub fn reserve(&self, arm: Arm) -> Result<Plan, Refusal> {
        self.reserve_inner(arm, None)
    }
    fn reserve_inner(
        &self,
        arm: Arm,
        options: Option<(&importance::Profile, importance::Weighting)>,
    ) -> Result<Plan, Refusal> {
        let mut base = self.plan(Arm::Base)?;
        if !matches!(arm, Arm::Guarded | Arm::ProtectedMax) {
            return Err(Refusal::Variant);
        }
        let active = self.active.ok_or(Refusal::MissingSnapshot)?;
        let mut ids = [0; LIMIT];
        let mut selected = [self.candidates[0]; LIMIT];
        let mut n = 0;
        for (i, c) in self.candidates.iter().enumerate() {
            selected[i] = *c;
            if !c.protected && active.snapshot.contains(c.tid) {
                ids[n] = c.tid;
                n += 1;
            } else {
                selected[i].protected = true;
            }
        }
        // Validate the generation and the entire history even for n == 0.
        let mut weights = None;
        if let Some((profile, mode)) = options {
            if active.expected != &profile.expected {
                return Err(Refusal::Generation);
            }
            if profile.supported() {
                if mode.target() {
                    weights = Some(&profile.probe_weights);
                }
                if mode.candidate() {
                    profile.lift(&mut base.probabilities[..base.len], &selected[..base.len])?;
                }
            }
        }
        let values = active.weighted_utilities(Variant::Votes, self.history, &ids[..n], weights)?;
        let mut next = values.into_iter();
        let mut aligned = [0.; LIMIT];
        for (c, value) in selected[..base.len].iter().zip(&mut aligned) {
            if !c.protected {
                *value = next.next().ok_or(Refusal::Numerics)?;
            }
        }
        let p = &mut base.probabilities[..base.len];
        let scores = &aligned[..base.len];
        let c = &selected[..base.len];
        if arm == Arm::Guarded {
            protect(p, scores, c)?
        } else {
            protected_max(p, scores, c)?
        }
        Ok(base)
    }
}
