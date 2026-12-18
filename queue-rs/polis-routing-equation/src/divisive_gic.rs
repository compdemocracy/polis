//! Paired tickets under `divisive-gic/1`. The caller supplies one capture.
//! Only aggregate counts and diluted marks enter the equation.

use crate::basic_math::{exp, geomean, ln, one_minus_exp_neg};
use crate::corrected::{group_share, sorted_sum};
use crate::importance_nearby::nearby_effect;
use crate::{
    CommentId, Counts, CurrentGroupFrame, DivisiveGicParams, DivisiveGicSettings, EveryoneFrame,
    GroupId, LatestCountFrame, MetaComments, NearbyCombine, NeighbourLists, Refusal, TicketPair,
    UsualRate, UsualRates,
};
use std::borrow::Cow;
use std::collections::BTreeMap;

/// Visible ids must be strictly increasing. Only when there are no groups
/// does the rule read pooled counts, from the same capture through the same
/// vote cutoff. With no history available, leave `pooled` absent.
///
/// Each mark row is (group, comment, sum of diluted marks). Include only
/// visible comments and assigned participants, one row per occupied cell.
/// Neighbours must be ranked after filtering to the visible comments.
#[derive(Clone, Copy)]
pub struct DivisiveGicInputs<'a> {
    pub visible: &'a [CommentId],
    pub metadata: &'a MetaComments,
    pub groups: &'a CurrentGroupFrame,
    pub pooled: Option<&'a EveryoneFrame>,
    pub marks: &'a [(GroupId, CommentId, f64)],
    pub neighbours: Option<&'a NeighbourLists>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DivisiveGicRefusal {
    Input(Refusal),
    VisibleOrder,
    HiddenComment,
    PooledSource,
    InvalidMark,
    InvalidTickets,
}

impl From<Refusal> for DivisiveGicRefusal {
    fn from(value: Refusal) -> Self {
        Self::Input(value)
    }
}

/// One pair per visible comment in ascending id order. A comment arriving
/// later enters at `params.w()` in both columns.
pub fn divisive_gic_1(
    params: &DivisiveGicParams,
    inputs: &DivisiveGicInputs<'_>,
) -> Result<Vec<(CommentId, TicketPair)>, DivisiveGicRefusal> {
    score(&params.settings(), inputs)
}

/// Also accepts the bounded replay controls, including Count and self only.
/// No replay control can construct a platform parameter set through this path.
pub fn replay_divisive_gic_1(
    settings: &DivisiveGicSettings,
    inputs: &DivisiveGicInputs<'_>,
) -> Result<Vec<(CommentId, TicketPair)>, DivisiveGicRefusal> {
    settings.validate_replay().map_err(Refusal::Param)?;
    score(settings, inputs)
}

fn score(
    v: &DivisiveGicSettings,
    inputs: &DivisiveGicInputs<'_>,
) -> Result<Vec<(CommentId, TicketPair)>, DivisiveGicRefusal> {
    let frame = inputs.groups;
    if inputs.visible.windows(2).any(|w| w.first() >= w.get(1)) {
        return Err(DivisiveGicRefusal::VisibleOrder);
    }
    if inputs
        .metadata
        .ids()
        .any(|id| inputs.visible.binary_search(&id).is_err())
        || inputs
            .neighbours
            .is_some_and(|n| !n.all_visible(inputs.visible))
    {
        return Err(DivisiveGicRefusal::HiddenComment);
    }
    let latest = if frame.group_count() == 0 {
        if inputs.pooled.is_some_and(|p| p.source() != frame.source()) {
            return Err(DivisiveGicRefusal::PooledSource);
        }
        None
    } else {
        Some(LatestCountFrame::from_groups(frame)?)
    };
    let fixed: Vec<_>;
    let rates = match v.usual_rate {
        UsualRate::Current => UsualRates::FromMarks,
        UsualRate::Fixed(rate) => {
            fixed = frame.groups().map(|(g, _)| (g, rate)).collect();
            UsualRates::Given(&fixed)
        }
    };
    let importance = Importance::new(v, inputs, rates)?;
    let mut out = Vec::with_capacity(inputs.visible.len());
    for &id in inputs.visible {
        let total = match &latest {
            Some(counts) => counts.get(id).unwrap_or_default(),
            None => inputs.pooled.map(|p| p.get(id)).unwrap_or_default(),
        };
        let (early, later) = if total.seen() == 0 {
            (v.w, v.w)
        } else {
            let (pass, x, y) = terms(v, frame, id, total);
            (pass * (v.o + x), pass * (v.o + y))
        };
        let lift = importance.multiplier(v, inputs, id);
        let early = if inputs.metadata.contains(id) {
            v.m
        } else {
            early * lift
        };
        let pair =
            TicketPair::new(early, later * lift).ok_or(DivisiveGicRefusal::InvalidTickets)?;
        out.push((id, pair));
    }
    Ok(out)
}

fn pass_share(c: Counts, a: f64) -> f64 {
    if c.seen() == 0 {
        return 1.0;
    }
    let sides = f64::from(c.agreed()) + f64::from(c.disagreed());
    (sides + a) / (c.seen() as f64 + 2.0 * a)
}

fn split(c: Counts) -> f64 {
    let a = f64::from(c.agreed());
    let d = f64::from(c.disagreed());
    if a + d == 0.0 {
        0.0
    } else {
        4.0 * a * d / ((a + d) * (a + d))
    }
}

fn terms(
    v: &DivisiveGicSettings,
    frame: &CurrentGroupFrame,
    id: CommentId,
    total: Counts,
) -> (f64, f64, f64) {
    let penalty = |r: f64| v.p + (1.0 - v.p) * r;
    let n = frame.group_count();
    if n < 2 {
        return (penalty(pass_share(total, v.a)), split(total), 0.5);
    }
    let mut shares = Vec::with_capacity(n);
    let mut contrasts = Vec::with_capacity(n);
    let mut agree = Vec::with_capacity(n);
    let mut disagree = Vec::with_capacity(n);
    for (_, cell) in frame.cells_for(id) {
        let c = cell.unwrap_or_default();
        shares.push(pass_share(c, v.a));
        let a = f64::from(c.agreed());
        let d = f64::from(c.disagreed());
        if a + d > 0.0 {
            // 2q − 1. Swapping the two directions negates this exactly.
            contrasts.push((a - d) / (a + d + 2.0 * v.a));
        }
        // The deterministic logarithm takes arguments >= 1.
        let log_share = |side| -ln(group_share(side, c.seen(), v.a).recip());
        agree.push(log_share(c.agreed()));
        disagree.push(log_share(c.disagreed()));
    }
    let x = if contrasts.len() < 2 {
        split(total)
    } else {
        let count = contrasts.len() as f64;
        // Sum the two signs separately so reversing them exchanges the sums.
        contrasts.sort_by(f64::total_cmp);
        let negative: f64 = contrasts.iter().take_while(|x| **x < 0.0).sum();
        let positive: f64 = contrasts.iter().rev().take_while(|x| **x > 0.0).sum();
        let mean = (positive + negative) / count;
        for x in &mut contrasts {
            *x = (*x - mean) * (*x - mean);
        }
        (sorted_sum(contrasts) / count).sqrt()
    };
    let geometric = |logs| exp(sorted_sum(logs) / n as f64);
    let y = geometric(agree).max(geometric(disagree));
    (penalty(sorted_sum(shares) / n as f64), x, y)
}

struct Importance<'a> {
    marks: BTreeMap<(GroupId, CommentId), f64>,
    rates: Cow<'a, [(GroupId, f64)]>,
}

impl<'a> Importance<'a> {
    fn new(
        v: &DivisiveGicSettings,
        inputs: &DivisiveGicInputs<'_>,
        usual_rates: UsualRates<'a>,
    ) -> Result<Self, DivisiveGicRefusal> {
        let frame = inputs.groups;
        let mut marks = BTreeMap::new();
        for &(group, comment, m) in inputs.marks {
            if inputs.visible.binary_search(&comment).is_err() {
                return Err(DivisiveGicRefusal::HiddenComment);
            }
            if frame.members(group).is_none() {
                return Err(Refusal::UnknownGroup { group, comment }.into());
            }
            let seen = frame.cell(group, comment).unwrap_or_default().seen();
            if !(m.is_finite() && m >= 0.0 && m <= seen as f64) {
                return Err(DivisiveGicRefusal::InvalidMark);
            }
            if marks.insert((group, comment), m).is_some() {
                return Err(Refusal::DuplicateCell { group, comment }.into());
            }
        }
        let mut rates = Cow::Owned(Vec::new());
        if frame.group_count() >= 2
            && v.s > 0.0
            && v.b + v.l > 0.0
            && marks.values().any(|m| *m > 0.0)
        {
            match usual_rates {
                UsualRates::Given(given) => rates = Cow::Borrowed(given),
                UsualRates::FromMarks => {
                    let rates = rates.to_mut();
                    for (g, _) in frame.groups() {
                        let mut sum = 0.0;
                        let mut seen = 0u64;
                        for &id in inputs.visible {
                            sum += marks.get(&(g, id)).copied().unwrap_or_default();
                            seen = seen
                                .checked_add(frame.cell(g, id).unwrap_or_default().seen())
                                .ok_or(Refusal::CountOverflow)?;
                        }
                        rates.push((g, if seen == 0 { 0.0 } else { sum / seen as f64 }));
                    }
                }
            }
        }
        Ok(Self { marks, rates })
    }

    fn multiplier(
        &self,
        v: &DivisiveGicSettings,
        inputs: &DivisiveGicInputs<'_>,
        id: CommentId,
    ) -> f64 {
        if self.rates.is_empty() {
            return 1.0;
        }
        let mut contributions = Vec::with_capacity(self.rates.len());
        for &(g, r) in self.rates.iter() {
            let mark = |j| self.marks.get(&(g, j)).copied().unwrap_or_default();
            let seen = |j| inputs.groups.cell(g, j).unwrap_or_default().seen() as f64;
            let own = mark(id);
            let (mut near, mut observations) = (own, seen(id));
            if let Some(lists) = inputs.neighbours {
                for (j, weight) in lists.row(id).take(usize::from(v.k)) {
                    near += weight * mark(j);
                    observations += weight * seen(j);
                }
            }
            let t1 = one_minus_exp_neg(own / v.alpha);
            let t2 = nearby_effect(
                v.form,
                near,
                observations,
                (r > 0.0).then_some(r),
                v.kappa,
                v.e,
                v.c,
            );
            contributions.push(v.b * t1 + v.l * t2);
        }
        contributions.sort_by(f64::total_cmp);
        match v.combine {
            NearbyCombine::Geomean => {
                for f in &mut contributions {
                    *f = 1.0 + v.s * *f;
                }
                geomean(&contributions)
            }
            NearbyCombine::NoisyOr => {
                let tiers = v.b + v.l;
                let miss: f64 = contributions.iter().map(|f| 1.0 - f / tiers).product();
                1.0 + v.s * tiers * (1.0 - miss)
            }
        }
    }
}
