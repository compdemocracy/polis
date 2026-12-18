//! Paired tickets under `divisive-gic/1`. The caller supplies one capture.
//! Its optional map holds signed component rows aligned to fitted comments.

use crate::basic_math::{exp, geomean, ln, one_minus_exp_neg};
use crate::corrected::{group_share, sorted_sum};
use crate::importance_nearby::nearby_effect;
use crate::{
    CommentId, ComponentFrame, Counts, CurrentGroupFrame, DivisiveGicParams, DivisiveGicSettings,
    EarlyTerm, EveryoneFrame, GroupId, LatestCountFrame, MetaComments, NearbyCombine,
    NeighbourLists, Refusal, TicketPair, UsualRate, UsualRates,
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
    /// All fitted columns, including those outside the visible set.
    pub components: Option<&'a ComponentFrame>,
    pub marks: &'a [(GroupId, CommentId, f64)],
    pub neighbours: Option<&'a NeighbourLists>,
}

impl DivisiveGicInputs<'_> {
    /// Build the optional map through the same input type re-exported by
    /// the plan crate, so a capture needs no direct equation dependency.
    pub fn component_frame(
        source: crate::SourceId,
        participants: u64,
        ids: Vec<CommentId>,
        rows: Vec<Vec<f64>>,
    ) -> Result<Option<ComponentFrame>, DivisiveGicRefusal> {
        ComponentFrame::new(source, participants, ids, rows)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DivisiveGicRefusal {
    Input(Refusal),
    VisibleOrder,
    HiddenComment,
    PooledSource,
    ComponentSource,
    ComponentWidth,
    InvalidLoading,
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
    if inputs
        .components
        .is_some_and(|map| map.source() != frame.source())
    {
        return Err(DivisiveGicRefusal::ComponentSource);
    }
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
    // Only spread uses the pooled split. Even an absent map supplies a
    // definite X (zero) for every comment under extremity.
    let extremity = match v.early_term() {
        EarlyTerm::Spread => None,
        EarlyTerm::Extremity { n, r } => Some(
            inputs
                .components
                .map(|map| scaled_lengths(map, n, r))
                .unwrap_or_default(),
        ),
    };
    let mut out = Vec::with_capacity(inputs.visible.len());
    for &id in inputs.visible {
        let total = match &latest {
            Some(counts) => counts.get(id).unwrap_or_default(),
            None => inputs.pooled.map(|p| p.get(id)).unwrap_or_default(),
        };
        let (early, later) = if total.seen() == 0 {
            (v.w, v.w)
        } else {
            let x = extremity
                .as_ref()
                .map(|values| values.get(&id).copied().unwrap_or_default());
            let (pass, x, y) = terms(v, frame, id, total, x);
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

/// Sum squares in component order within columns, then in fitted column
/// order across the map. Only positive lengths enter the RMS denominator.
fn scaled_lengths(map: &ComponentFrame, n: u32, r: f64) -> BTreeMap<CommentId, f64> {
    let Some(rows) = map.rows().get(..n as usize) else {
        return BTreeMap::new();
    };
    if map.participants() <= u64::from(n)
        || map.ids().len() < rows.len()
        || rows.iter().any(|row| row.iter().all(|&x| x == 0.0))
    {
        return BTreeMap::new();
    }
    // Keep accumulation in fitted order even though lookup is by id.
    // A common rescaling cancels in d/(d + rR). Only retry with it if
    // extreme finite loadings overflow or underflow the mean square.
    let lengths = |scale: f64| {
        let mut total = 0.0;
        let mut values = BTreeMap::new();
        for (j, &id) in map.ids().iter().enumerate() {
            let column = || rows.iter().filter_map(|row| row.get(j)).copied();
            let square: f64 = column().map(|x| (x / scale).powi(2)).sum();
            let d = if square < f64::MIN_POSITIVE {
                // A nonzero column can have squares that round to zero.
                if column().all(|x| x == 0.0) {
                    continue;
                }
                column().fold(0.0_f64, |d, x| d.hypot(x / scale))
            } else {
                square.sqrt()
            };
            total += square;
            values.insert(id, d);
        }
        let mean = total / values.len() as f64;
        (values, mean)
    };
    let (mut values, mut mean) = lengths(1.0);
    if !mean.is_normal() {
        let largest = rows.iter().flatten().map(|x| x.abs()).fold(0.0, f64::max);
        (values, mean) = lengths(largest);
    }
    let rms = mean.sqrt();
    for d in values.values_mut() {
        let denominator = *d + r * rms;
        *d = if *d == 0.0 {
            0.0
        } else if denominator.is_infinite() {
            let relative = *d / rms;
            relative / (relative + r)
        } else {
            *d / denominator
        };
    }
    values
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
    extremity: Option<f64>,
) -> (f64, f64, f64) {
    let penalty = |r: f64| v.p + (1.0 - v.p) * r;
    let n = frame.group_count();
    if n < 2 {
        return (
            penalty(pass_share(total, v.a)),
            extremity.unwrap_or_else(|| split(total)),
            0.5,
        );
    }
    let mut shares = Vec::with_capacity(n);
    let mut contrasts = Vec::with_capacity(if extremity.is_some() { 0 } else { n });
    let mut agree = Vec::with_capacity(n);
    let mut disagree = Vec::with_capacity(n);
    for (_, cell) in frame.cells_for(id) {
        let c = cell.unwrap_or_default();
        shares.push(pass_share(c, v.a));
        let a = f64::from(c.agreed());
        let d = f64::from(c.disagreed());
        if extremity.is_none() && a + d > 0.0 {
            // 2q − 1. Swapping the two directions negates this exactly.
            contrasts.push((a - d) / (a + d + 2.0 * v.a));
        }
        // The deterministic logarithm takes arguments >= 1.
        let log_share = |side| -ln(group_share(side, c.seen(), v.a).recip());
        agree.push(log_share(c.agreed()));
        disagree.push(log_share(c.disagreed()));
    }
    let x = if let Some(x) = extremity {
        x
    } else if contrasts.len() < 2 {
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
            let t1 = one_minus_exp_neg(own / v.alpha);
            // The original text (no early field) counted the comment
            // itself even without a map of neighbours. Preserve that
            // calculation only for the original settings.
            let t2 = if v.early.is_some() && inputs.neighbours.is_none_or(NeighbourLists::is_empty)
            {
                0.0
            } else {
                let (mut near, mut observations) = (own, seen(id));
                if let Some(lists) = inputs.neighbours {
                    for (j, weight) in lists.row(id).take(usize::from(v.k)) {
                        near += weight * mark(j);
                        observations += weight * seen(j);
                    }
                }
                nearby_effect(
                    v.form,
                    near,
                    observations,
                    (r > 0.0).then_some(r),
                    v.kappa,
                    v.e,
                    v.c,
                )
            };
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
