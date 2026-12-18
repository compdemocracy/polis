//! `importance-nearby/1`: a comment marked important lifts itself and the
//! comments near it in meaning, opinion group by opinion group, and the
//! groups' lifts combine by a group-informed geometric mean.
//!
//! A term, not a rule: it gives a multiplier `m_j >= 1` for every comment
//! the base rule scored, and the caller composes it outside the power, as the
//! other importance terms are composed. Nothing calls it yet.
//!
//! For opinion groups g (G of them, the groups of the frame the base rule
//! read) and a scored comment j, in this order of arithmetic:
//!
//! ```text
//! a_i  = 1 if V_i >= D * U_i, else V_i / (D * U_i)    one marker's mark (D = votes_per_mark)
//! A_gl = sum of a_i over markers i in g who marked l    (markers in canonical order)
//! S_gl = the group's votes seen on l                     (agreed + disagreed + passed counts)
//! R_g  = sum_l A_gl / sum_l S_gl                         (undefined when either sum is 0)
//!        or the rate the caller gives (`UsualRates`)    (undefined when given as 0)
//! N(j) = j with weight 1, then j's listed neighbours in rank order with their
//!        edge weights; a comment with no list is its own neighbourhood
//! E_gj = sum over N(j) of K * A_gl,   St_gj = sum over N(j) of K * S_gl
//! t1   = 1 - exp(-A_gj / own_scale)                       tier 1: any importance at all
//! rate:  x = ((E + kappa R) / (St + kappa)) / R,  t2 = 1 - exp(-(x - 1) / excess_scale) where x > 1
//! count: c = E - R St,                            t2 = 1 - exp(-c / count_scale)        where c > 0
//!        t2 = 0 otherwise, and wherever R_g is undefined  tier 2: more than the group's usual
//! f_gj = bump t1 + lift t2
//! geomean:  m_j = (prod_g (1 + strength f_gj))^(1/G)
//! noisy-or: m_j = 1 + strength (bump + lift) (1 - prod_g (1 - f_gj / (bump + lift)))
//! ```
//!
//! The same bits on every platform: `exp` in the tiers and the geometric mean
//! are this crate's own (`crate::basic_math`), from the basic operations
//! alone, never the platform's math library. The geometric mean of two
//! groups is `sqrt` of the product of their factors; of more, e to the mean
//! of the factors' logarithms, added in group order.
//!
//! Bounds by construction, no clamp anywhere: `0 <= t1, t2 <= 1`, so each
//! group's factor is in `[1, 1 + strength (bump + lift)]`; a group that
//! marked nothing nearby has `f = 0` and factor exactly 1, so it never lowers
//! another group's lift. The dilution `a_i <= 1` is the specified bound on
//! one participant's mark, decided by an integer comparison, not a clamp on
//! a result.
//!
//! No vote value is read: only counts of votes seen and counts of marks.
//! Nothing per participant leaves this module: a marker is anonymous counts,
//! and the outcome is one multiplier per comment.
//!
//! A comment's exact multiplier must never appear per comment in any
//! receipt, log or response outside the job that computes it. It is a
//! function of the marks behind it and can be inverted: with two groups and
//! one marker of group B on comment j, nothing else near it, `m_j` read to
//! full precision gives back that marker's votes per mark, and with the
//! groups' published votes that can narrow a small conversation to one
//! person. A receipt names the term and its parameters, never a per-comment
//! factor.
//!
//! The group's usual rate `R_g` is an input: the caller either has it
//! recomputed from the marks at every call (`UsualRates::FromMarks`, so it
//! moves with every click) or passes the rates it holds
//! (`UsualRates::Given`, for example fixed once per run). Neither is the
//! default. Recomputed, a click raises its group's usual rate and so lowers
//! tier 2 for that group's other comments whose neighbourhood was above the
//! usual; in a small conversation that includes the clicked comment's own
//! neighbours. The clicked comment itself never falls. Recomputed, the
//! numerator counts the group's marks on every comment, moderated out or
//! not and in the frame or not, while the denominator counts votes seen on
//! the frame's comments only; a caller that wants both over one set gives
//! the rates. Under `own-only` that difference matters: marks on a comment
//! later moderated out still raise the group's recomputed rate (50 rare
//! marks on one spam comment take a rate of 22/1,000 to 72/1,000), which
//! takes tier 2 to almost nothing for every visible comment of that group.
//!
//! One mark must stay felt. `own_scale` accepts values up to 1e6, where one
//! undiluted click fills about a millionth of tier 1; whoever sets the
//! parameters checks that one rare click still moves its comment by a
//! visible amount under the chosen `combine` and group count.
//!
//! `Lifted` can carry every multiplier exactly 1 (marks in reach, but no
//! tier above zero); a caller composing the term treats that as neutral.

use crate::basic_math;
use crate::corrected::CorrectedWeights;
use crate::frames::CurrentGroupFrame;
use crate::registry::number;
use crate::types::{CommentId, GroupId, ParamError};
use std::fmt;

/// The term's id, as its canonical form names it.
pub const TERM_NAME: &str = "importance-nearby/1";
/// The dilution's name in the canonical form: issue #217's added weight
/// (votes cast over marks used), bounded at one mark's worth.
pub const DILUTION_NAME: &str = "issue217-added-bounded";

/// One participant who marked anything, anonymous: no pid ever enters the library.
#[derive(Clone, Copy, PartialEq, Eq)] // Debug written by hand: counts of rows only, never a row
pub struct Marker {
    pub group: Option<GroupId>,
    pub votes_cast: u32,
    pub marks_used: u32,
    pub first: u32,
    pub len: u32,
}

impl fmt::Debug for Marker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Marker { .. }")
    }
}

/// Every marker and the comments each marked, flat; checked lengths, ids ascending within a marker.
///
/// Held in a canonical order (markers sorted by group, votes cast, marks
/// used and the comments marked), so the order the caller gave them in can
/// never change a sum's bits.
#[derive(Clone, PartialEq, Eq)] // Debug by hand, as above
pub struct NearbyMarks {
    markers: Vec<Marker>,
    marked: Vec<CommentId>,
}

impl fmt::Debug for NearbyMarks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "NearbyMarks {{ markers: {}, marks: {} }}",
            self.markers.len(),
            self.marked.len()
        )
    }
}

impl NearbyMarks {
    /// Refused: more markers or marks than the limits; ranges that do not
    /// tile `marked` in order (marker 0 starts at 0, each starts where the
    /// last ended, the last ends at `marked.len()`); a marker with no marks
    /// used, more marks used than votes cast, or more comments listed than
    /// marks used; comment ids not strictly ascending within a marker.
    pub fn new(
        markers: Vec<Marker>,
        marked: Vec<CommentId>,
        limits: NearbyLimits,
    ) -> Result<Self, NearbyRefusal> {
        if markers.len() as u64 > u64::from(limits.max_markers) {
            return Err(NearbyRefusal::TooManyMarkers);
        }
        if marked.len() as u64 > u64::from(limits.max_marks) {
            return Err(NearbyRefusal::TooManyMarks);
        }
        let mut next = 0usize;
        let mut rows: Vec<(Marker, &[CommentId])> = Vec::with_capacity(markers.len());
        for m in &markers {
            if m.marks_used == 0 || m.marks_used > m.votes_cast || m.len > m.marks_used {
                return Err(NearbyRefusal::MarkerCounts);
            }
            let first = m.first as usize;
            let end = first
                .checked_add(m.len as usize)
                .ok_or(NearbyRefusal::MarkerRange)?;
            if first != next {
                return Err(NearbyRefusal::MarkerRange);
            }
            let slice = marked.get(first..end).ok_or(NearbyRefusal::MarkerRange)?;
            if slice.windows(2).any(|w| w.first() >= w.get(1)) {
                return Err(NearbyRefusal::MarksNotAscending);
            }
            rows.push((*m, slice));
            next = end;
        }
        if next != marked.len() {
            return Err(NearbyRefusal::MarkerRange);
        }
        rows.sort_by(|(a, sa), (b, sb)| {
            (a.group, a.votes_cast, a.marks_used, *sa).cmp(&(
                b.group,
                b.votes_cast,
                b.marks_used,
                *sb,
            ))
        });
        let mut canon_markers = Vec::with_capacity(rows.len());
        let mut canon_marked = Vec::with_capacity(marked.len());
        for (m, slice) in rows {
            let first =
                u32::try_from(canon_marked.len()).map_err(|_| NearbyRefusal::CountOverflow)?;
            canon_markers.push(Marker { first, ..m });
            canon_marked.extend_from_slice(slice);
        }
        Ok(Self {
            markers: canon_markers,
            marked: canon_marked,
        })
    }
    /// How many markers (a count, never a row).
    pub fn marker_count(&self) -> usize {
        self.markers.len()
    }
    /// How many marks in all (a count, never a row).
    pub fn mark_count(&self) -> usize {
        self.marked.len()
    }
    fn rows(&self) -> impl Iterator<Item = (&Marker, &[CommentId])> + '_ {
        self.markers.iter().map(|m| {
            let first = m.first as usize;
            let slice = self
                .marked
                .get(first..first + m.len as usize)
                .unwrap_or(&[]);
            (m, slice)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NearbyLimits {
    pub max_markers: u32,
    pub max_marks: u32,
    pub max_nodes: u32,
    pub max_k: u16,
}

/// The k nearest of each comment that has a vector, in rank order; a comment not in `ids` is its own neighbourhood.
#[derive(Clone, Debug, PartialEq)]
pub struct NeighbourLists {
    ids: Vec<CommentId>,
    offsets: Vec<u32>,
    targets: Vec<u32>,
    weights: Vec<f32>,
}

impl NeighbourLists {
    /// Refused: more than `max_nodes` ids; ids not strictly ascending;
    /// `offsets` not of length `ids.len() + 1`, starting at 0,
    /// non-decreasing and ending at `targets.len()`; `weights` not of the
    /// targets' length; a row longer than `max_k`; a target that is the row's
    /// own comment, repeats within its row, or is not below `ids.len()`; an
    /// edge weight not finite and in (0, 1], or rising along its row.
    pub fn new(
        ids: Vec<CommentId>,
        offsets: Vec<u32>,
        targets: Vec<u32>,
        weights: Vec<f32>,
        limits: NearbyLimits,
    ) -> Result<Self, NearbyRefusal> {
        if ids.len() as u64 > u64::from(limits.max_nodes) {
            return Err(NearbyRefusal::TooManyNodes);
        }
        if ids.windows(2).any(|w| w.first() >= w.get(1)) {
            return Err(NearbyRefusal::IdsNotAscending);
        }
        if offsets.len() != ids.len() + 1
            || offsets.first() != Some(&0)
            || offsets.last().map(|l| *l as usize) != Some(targets.len())
            || offsets.windows(2).any(|w| w.first() > w.get(1))
        {
            return Err(NearbyRefusal::OffsetsShape);
        }
        if weights.len() != targets.len() {
            return Err(NearbyRefusal::LengthMismatch);
        }
        let mut seen: Vec<u32> = Vec::with_capacity(usize::from(limits.max_k));
        for (row, (id, w)) in ids.iter().zip(offsets.windows(2)).enumerate() {
            let (Some(&start), Some(&end)) = (w.first(), w.get(1)) else {
                return Err(NearbyRefusal::OffsetsShape);
            };
            let (start, end) = (start as usize, end as usize);
            if end - start > usize::from(limits.max_k) {
                return Err(NearbyRefusal::RowTooLong { comment: *id });
            }
            let row_targets = targets.get(start..end).ok_or(NearbyRefusal::OffsetsShape)?;
            let row_weights = weights.get(start..end).ok_or(NearbyRefusal::OffsetsShape)?;
            for t in row_targets {
                if *t as usize >= ids.len() {
                    return Err(NearbyRefusal::TargetOutOfRange { comment: *id });
                }
                if *t as usize == row {
                    return Err(NearbyRefusal::SelfNeighbour { comment: *id });
                }
            }
            seen.clear();
            seen.extend_from_slice(row_targets);
            seen.sort_unstable();
            if seen.windows(2).any(|p| p.first() == p.get(1)) {
                return Err(NearbyRefusal::RepeatedNeighbour { comment: *id });
            }
            if row_weights
                .iter()
                .any(|k| !(k.is_finite() && *k > 0.0 && *k <= 1.0))
                || row_weights.windows(2).any(|p| p.first() < p.get(1))
            {
                return Err(NearbyRefusal::EdgeWeight { comment: *id });
            }
        }
        Ok(Self {
            ids,
            offsets,
            targets,
            weights,
        })
    }
    /// How many comments have a list.
    pub fn len(&self) -> usize {
        self.ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
    /// j's neighbours in rank order with their edge weights widened to f64
    /// (exact); empty for a comment with no list.
    pub(crate) fn row(&self, j: CommentId) -> impl Iterator<Item = (CommentId, f64)> + '_ {
        let range = self
            .ids
            .binary_search(&j)
            .ok()
            .and_then(|i| Some((*self.offsets.get(i)?, *self.offsets.get(i + 1)?)))
            .map_or(0..0, |(s, e)| s as usize..e as usize);
        let targets = self.targets.get(range.clone()).unwrap_or(&[]);
        let weights = self.weights.get(range).unwrap_or(&[]);
        targets
            .iter()
            .zip(weights)
            .filter_map(|(t, k)| self.ids.get(*t as usize).map(|id| (*id, f64::from(*k))))
    }
}

pub use polis_routing_draw::params::{NearbyCombine, NearbyForm};
/// Whether a moderated-out comment's marks (and votes) count in its
/// neighbours' sums (`Spread`) or only in its own (`OwnOnly`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeratedMarks {
    Spread,
    OwnOnly,
}

/// Every parameter of the term, no defaults inside the type; `to_plain` writes them all.
///
/// `own_scale` is tier 1's e1; `prior_strength` the rate form's kappa;
/// `excess_scale` the rate form's z; `count_scale` the count form's e2;
/// `bump` and `lift` the two tiers' sizes b1 and b2; `strength` the overall
/// sigma (0 is off).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NearbyParams {
    pub combine: NearbyCombine,
    pub form: NearbyForm,
    pub votes_per_mark: u32,
    pub own_scale: f64,
    pub prior_strength: f64,
    pub excess_scale: f64,
    pub count_scale: f64,
    pub bump: f64,
    pub lift: f64,
    pub strength: f64,
    pub min_groups: u32,
    pub max_groups: u32,
    pub moderated: ModeratedMarks,
}

const SCALE_RANGE: &str = "(0, 1e6]";
const SIZE_RANGE: &str = "[0, 1000]";

fn positive(name: &'static str, v: f64) -> Result<(), ParamError> {
    if v > 0.0 {
        crate::corrected::within(name, v, 0.0, 1e6, SCALE_RANGE)
    } else {
        Err(ParamError {
            name,
            value: format!("{v:?}"),
            allowed: SCALE_RANGE,
        })
    }
}

fn int_error(name: &'static str, v: u32, allowed: &'static str) -> ParamError {
    ParamError {
        name,
        value: v.to_string(),
        allowed,
    }
}

impl NearbyParams {
    /// `votes_per_mark` in [1, 1e6]; `own_scale`, `prior_strength`,
    /// `excess_scale`, `count_scale` in (0, 1e6]; `bump`, `lift`, `strength`
    /// in [0, 1000]; `min_groups` in [2, 1000] (so one opinion group is
    /// always neutral); `max_groups` in [min_groups, 1000].
    pub fn validate(&self) -> Result<(), ParamError> {
        if !(1..=1_000_000).contains(&self.votes_per_mark) {
            return Err(int_error("votes_per_mark", self.votes_per_mark, "[1, 1e6]"));
        }
        positive("own_scale", self.own_scale)?;
        positive("prior_strength", self.prior_strength)?;
        positive("excess_scale", self.excess_scale)?;
        positive("count_scale", self.count_scale)?;
        crate::corrected::within("bump", self.bump, 0.0, 1000.0, SIZE_RANGE)?;
        crate::corrected::within("lift", self.lift, 0.0, 1000.0, SIZE_RANGE)?;
        crate::corrected::within("strength", self.strength, 0.0, 1000.0, SIZE_RANGE)?;
        if !(2..=1000).contains(&self.min_groups) {
            return Err(int_error("min_groups", self.min_groups, "[2, 1000]"));
        }
        if self.max_groups < self.min_groups || self.max_groups > 1000 {
            return Err(int_error(
                "max_groups",
                self.max_groups,
                "[min_groups, 1000]",
            ));
        }
        Ok(())
    }

    /// `{"term":"importance-nearby/1","params":{...}}`, every parameter
    /// written out, the dilution named.
    pub fn to_plain(&self) -> String {
        format!(
            concat!(
                "{{\"term\":\"{}\",\"params\":{{\"combine\":\"{}\",\"dilution\":\"{}\",",
                "\"votes_per_mark\":{},\"own_scale\":{},\"form\":\"{}\",\"prior_strength\":{},",
                "\"excess_scale\":{},\"count_scale\":{},\"bump\":{},\"lift\":{},\"strength\":{},",
                "\"min_groups\":{},\"max_groups\":{},\"moderated\":\"{}\"}}}}"
            ),
            TERM_NAME,
            combine_name(self.combine),
            DILUTION_NAME,
            self.votes_per_mark,
            number(self.own_scale),
            form_name(self.form),
            number(self.prior_strength),
            number(self.excess_scale),
            number(self.count_scale),
            number(self.bump),
            number(self.lift),
            number(self.strength),
            self.min_groups,
            self.max_groups,
            moderated_name(self.moderated),
        )
    }

    /// Reads exactly the form `to_plain` writes (every key, no other), then
    /// validates.
    pub fn from_plain(v: &serde_json::Value) -> Result<Self, ParamError> {
        let bad =
            |name: &'static str, allowed: &'static str, value: &serde_json::Value| ParamError {
                name,
                value: value.to_string(),
                allowed,
            };
        let top = v
            .as_object()
            .ok_or_else(|| bad("term", "an object with term and params", v))?;
        if top.len() != 2 {
            return Err(bad("term", "exactly the keys term and params", v));
        }
        match top.get("term").and_then(serde_json::Value::as_str) {
            Some(TERM_NAME) => {}
            _ => return Err(bad("term", "\"importance-nearby/1\"", v)),
        }
        let params = top
            .get("params")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| bad("params", "an object", v))?;
        const KEYS: [&str; 14] = [
            "combine",
            "dilution",
            "votes_per_mark",
            "own_scale",
            "form",
            "prior_strength",
            "excess_scale",
            "count_scale",
            "bump",
            "lift",
            "strength",
            "min_groups",
            "max_groups",
            "moderated",
        ];
        if params.len() != KEYS.len() || KEYS.iter().any(|k| !params.contains_key(*k)) {
            return Err(bad("params", "exactly the term's fourteen keys", v));
        }
        let null = serde_json::Value::Null;
        let get = |k: &str| params.get(k).unwrap_or(&null);
        let text = |k: &'static str| get(k).as_str().ok_or_else(|| bad(k, "a string", get(k)));
        let float = |k: &'static str| get(k).as_f64().ok_or_else(|| bad(k, "a number", get(k)));
        let int = |k: &'static str| {
            get(k)
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad(k, "a whole number", get(k)))
        };
        let combine = match text("combine")? {
            "geomean" => NearbyCombine::Geomean,
            "noisy-or" => NearbyCombine::NoisyOr,
            _ => {
                return Err(bad(
                    "combine",
                    "\"geomean\" or \"noisy-or\"",
                    get("combine"),
                ));
            }
        };
        if text("dilution")? != DILUTION_NAME {
            return Err(bad(
                "dilution",
                "\"issue217-added-bounded\"",
                get("dilution"),
            ));
        }
        let form = match text("form")? {
            "rate" => NearbyForm::Rate,
            "count" => NearbyForm::Count,
            _ => return Err(bad("form", "\"rate\" or \"count\"", get("form"))),
        };
        let moderated = match text("moderated")? {
            "spread" => ModeratedMarks::Spread,
            "own-only" => ModeratedMarks::OwnOnly,
            _ => {
                return Err(bad(
                    "moderated",
                    "\"spread\" or \"own-only\"",
                    get("moderated"),
                ));
            }
        };
        let p = Self {
            combine,
            form,
            votes_per_mark: int("votes_per_mark")?,
            own_scale: float("own_scale")?,
            prior_strength: float("prior_strength")?,
            excess_scale: float("excess_scale")?,
            count_scale: float("count_scale")?,
            bump: float("bump")?,
            lift: float("lift")?,
            strength: float("strength")?,
            min_groups: int("min_groups")?,
            max_groups: int("max_groups")?,
            moderated,
        };
        p.validate()?;
        Ok(p)
    }
}

fn combine_name(c: NearbyCombine) -> &'static str {
    match c {
        NearbyCombine::Geomean => "geomean",
        NearbyCombine::NoisyOr => "noisy-or",
    }
}
fn form_name(f: NearbyForm) -> &'static str {
    match f {
        NearbyForm::Rate => "rate",
        NearbyForm::Count => "count",
    }
}
fn moderated_name(m: ModeratedMarks) -> &'static str {
    match m {
        ModeratedMarks::Spread => "spread",
        ModeratedMarks::OwnOnly => "own-only",
    }
}

/// Where each opinion group's usual rate `R_g` comes from. There is no
/// default: the caller says which.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UsualRates<'a> {
    /// Recomputed at this call from these marks and the frame: the group's
    /// diluted marks on every comment over its votes seen on the frame's
    /// comments. It moves with every click.
    FromMarks,
    /// Held as the caller gives them: one `(group, rate)` per group of the
    /// frame, in the frame's group order, each rate finite and at least 0;
    /// 0 is an undefined rate (that group's tier 2 is 0). Given the rates
    /// `FromMarks` would compute, the result is the same to the bit.
    Given(&'a [(GroupId, f64)]),
}

/// What the term reads; `groups` is the same frame the base rule read (same tick).
#[derive(Clone, Copy, Debug)]
pub struct NearbyInputs<'a> {
    pub groups: &'a CurrentGroupFrame,
    pub marks: &'a NearbyMarks,
    pub neighbours: Option<&'a NeighbourLists>,
    pub moderated_out: &'a [CommentId], /* ascending */
    pub usual_rates: UsualRates<'a>,
}

/// Why every multiplier is exactly 1; the caller then composes nothing.
///
/// `StrengthZero` also covers `bump + lift = 0`. `NoMarks`: no marker in an
/// opinion group of the frame marked anything. `NoMarkedScored`: no scored
/// comment has a counted mark in its neighbourhood.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Neutral {
    StrengthZero,
    NoMarks,
    TooFewGroups,
    TooManyGroups,
    NoMarkedScored,
}

#[derive(Clone, PartialEq)] // Debug by hand: never a per-comment factor
pub enum NearbyOutcome {
    Neutral(Neutral),
    Lifted(Vec<(CommentId, f64)>), /* scored ids ascending, each >= 1 */
}

/// Prints the reason, or how many comments were lifted, never a
/// multiplier: an outcome that reaches a log must not carry the factors.
impl fmt::Debug for NearbyOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NearbyOutcome::Neutral(n) => f.debug_tuple("Neutral").field(n).finish(),
            NearbyOutcome::Lifted(v) => write!(f, "Lifted({} comments)", v.len()),
        }
    }
}

/// The closed list of refusals: lengths, order, ranges, overflow.
#[derive(Clone, Debug, PartialEq)]
pub enum NearbyRefusal {
    /// More markers than `max_markers`.
    TooManyMarkers,
    /// More marks than `max_marks`.
    TooManyMarks,
    /// The markers' ranges do not tile the marks in order.
    MarkerRange,
    /// A marker with no marks used, more marks used than votes cast, or more
    /// comments listed than marks used.
    MarkerCounts,
    /// A marker's comment ids are not strictly ascending.
    MarksNotAscending,
    /// More listed comments than `max_nodes`.
    TooManyNodes,
    /// The listed comment ids are not strictly ascending.
    IdsNotAscending,
    /// The offsets are not `ids.len() + 1` long, from 0, non-decreasing, to
    /// `targets.len()`.
    OffsetsShape,
    /// The edge weights are not as many as the targets.
    LengthMismatch,
    RowTooLong {
        comment: CommentId,
    },
    SelfNeighbour {
        comment: CommentId,
    },
    RepeatedNeighbour {
        comment: CommentId,
    },
    TargetOutOfRange {
        comment: CommentId,
    },
    /// An edge weight not finite and in (0, 1], or rising along the row.
    EdgeWeight {
        comment: CommentId,
    },
    /// The moderated-out ids are not strictly ascending.
    ModeratedNotAscending,
    /// A marker's group is not a group of the frame.
    UnknownGroup(GroupId),
    /// The groups frame is not the one the base rule read.
    GroupsSourceMismatch,
    /// Given usual rates that are not one per group of the frame, in its
    /// order, or a rate that is not finite and at least 0.
    UsualRates,
    Param(ParamError),
    CountOverflow,
}

/// One marker's mark: 1 at `votes_per_mark` or more votes cast per mark
/// used, else V / (D U), rounded once. Decided by integer comparison.
/// No marks, impossible counts or a zero divisor contribute nothing.
pub fn dilution(votes_cast: u32, marks_used: u32, votes_per_mark: u32) -> f64 {
    if marks_used == 0 || marks_used > votes_cast || votes_per_mark == 0 {
        return 0.0;
    }
    let full = u64::from(votes_per_mark) * u64::from(marks_used);
    if u64::from(votes_cast) >= full {
        1.0
    } else {
        f64::from(votes_cast) / full as f64
    }
}

/// The multiplier `importance-nearby/1` gives every comment the base rule
/// scored, or the reason all of them are exactly 1.
pub fn nearby_multipliers(
    weights: &CorrectedWeights,
    params: &NearbyParams,
    inputs: &NearbyInputs<'_>,
) -> Result<NearbyOutcome, NearbyRefusal> {
    params.validate().map_err(NearbyRefusal::Param)?;
    let frame = inputs.groups;
    if weights
        .current_groups()
        .is_some_and(|s| s != frame.source())
    {
        return Err(NearbyRefusal::GroupsSourceMismatch);
    }
    let moderated = inputs.moderated_out;
    if moderated.windows(2).any(|w| w.first() >= w.get(1)) {
        return Err(NearbyRefusal::ModeratedNotAscending);
    }
    let groups: Vec<GroupId> = frame.groups().map(|(g, _)| g).collect();
    if let UsualRates::Given(given) = inputs.usual_rates
        && (given.len() != groups.len()
            || given
                .iter()
                .zip(&groups)
                .any(|((g, r), want)| g != want || !r.is_finite() || *r < 0.0))
    {
        return Err(NearbyRefusal::UsualRates);
    }
    for (m, _) in inputs.marks.rows() {
        if let Some(g) = m.group
            && groups.binary_search(&g).is_err()
        {
            return Err(NearbyRefusal::UnknownGroup(g));
        }
    }
    if params.strength == 0.0 || params.bump + params.lift == 0.0 {
        return Ok(NearbyOutcome::Neutral(Neutral::StrengthZero));
    }
    if (groups.len() as u64) < u64::from(params.min_groups) {
        return Ok(NearbyOutcome::Neutral(Neutral::TooFewGroups));
    }
    if groups.len() as u64 > u64::from(params.max_groups) {
        return Ok(NearbyOutcome::Neutral(Neutral::TooManyGroups));
    }

    // A_gl: every (comment, group) pair's diluted marks, summed in the
    // canonical marker order (a stable sort keeps it within each pair).
    let mut parts: Vec<(CommentId, usize, f64)> = Vec::with_capacity(inputs.marks.mark_count());
    for (m, slice) in inputs.marks.rows() {
        let Some(gi) = m.group.and_then(|g| groups.binary_search(&g).ok()) else {
            continue;
        };
        let a = dilution(m.votes_cast, m.marks_used, params.votes_per_mark);
        for c in slice {
            parts.push((*c, gi, a));
        }
    }
    if parts.is_empty() {
        return Ok(NearbyOutcome::Neutral(Neutral::NoMarks));
    }
    parts.sort_by_key(|x| (x.0, x.1)); // stable: canonical marker order kept
    let mut marks: Vec<(CommentId, usize, f64)> = Vec::with_capacity(parts.len());
    for (c, gi, a) in parts {
        match marks.last_mut() {
            Some(last) if last.0 == c && last.1 == gi => last.2 += a,
            _ => marks.push((c, gi, a)),
        }
    }
    let mark_of = |c: CommentId, gi: usize| -> f64 {
        marks
            .binary_search_by(|e| (e.0, e.1).cmp(&(c, gi)))
            .ok()
            .and_then(|i| marks.get(i))
            .map_or(0.0, |e| e.2)
    };

    // R_g: the group's usual rate, given, or marks over votes seen.
    let rates: Vec<Option<f64>> = match inputs.usual_rates {
        UsualRates::Given(given) => given
            .iter()
            .map(|(_, r)| (*r > 0.0).then_some(*r))
            .collect(),
        UsualRates::FromMarks => usual_rates_from_marks(frame, groups.len(), &marks)?,
    };

    let own_only = params.moderated == ModeratedMarks::OwnOnly;
    let counted = |j: CommentId, l: CommentId| -> bool {
        !(own_only && l != j && moderated.binary_search(&l).is_ok())
    };
    let seen_of = |gi: usize, l: CommentId| -> f64 {
        groups
            .get(gi)
            .and_then(|g| frame.cell(*g, l))
            .map_or(0.0, |c| c.seen() as f64)
    };
    let tiers = params.bump + params.lift;
    let mut out: Vec<(CommentId, f64)> = Vec::with_capacity(weights.scored().count());
    let mut reached = false;
    let mut factors: Vec<f64> = Vec::with_capacity(groups.len());
    for (j, _) in weights.scored() {
        factors.clear();
        let mut miss = 1.0f64;
        for (gi, rate) in rates.iter().enumerate() {
            let own = mark_of(j, gi);
            let mut near = own;
            let mut seen = seen_of(gi, j);
            reached |= own > 0.0;
            if let Some(lists) = inputs.neighbours {
                for (l, k) in lists.row(j) {
                    if !counted(j, l) {
                        continue;
                    }
                    let a = mark_of(l, gi);
                    reached |= a > 0.0;
                    near += k * a;
                    seen += k * seen_of(gi, l);
                }
            }
            let t1 = basic_math::one_minus_exp_neg(own / params.own_scale);
            let t2 = nearby_effect(
                params.form,
                near,
                seen,
                *rate,
                params.prior_strength,
                params.excess_scale,
                params.count_scale,
            );
            let f = params.bump * t1 + params.lift * t2;
            match params.combine {
                NearbyCombine::Geomean => factors.push(1.0 + params.strength * f),
                NearbyCombine::NoisyOr => miss *= 1.0 - f / tiers,
            }
        }
        let m = match params.combine {
            NearbyCombine::Geomean => basic_math::geomean(&factors),
            NearbyCombine::NoisyOr => 1.0 + params.strength * tiers * (1.0 - miss),
        };
        out.push((j, m));
    }
    if !reached {
        return Ok(NearbyOutcome::Neutral(Neutral::NoMarkedScored));
    }
    Ok(NearbyOutcome::Lifted(out))
}

/// `R_g` recomputed: the group's diluted marks on every comment over its
/// votes seen on the frame's comments; `None` where either sum is 0.
fn usual_rates_from_marks(
    frame: &CurrentGroupFrame,
    n_groups: usize,
    marks: &[(CommentId, usize, f64)],
) -> Result<Vec<Option<f64>>, NearbyRefusal> {
    let mut marked_sum = vec![0.0f64; n_groups];
    for (_, gi, a) in marks {
        if let Some(s) = marked_sum.get_mut(*gi) {
            *s += *a;
        }
    }
    let mut seen_sum = vec![0u64; n_groups];
    for c in frame.comment_ids() {
        for (gi, (_, cell)) in frame.cells_for(c).enumerate() {
            if let (Some(s), Some(cell)) = (seen_sum.get_mut(gi), cell) {
                *s = s
                    .checked_add(cell.seen())
                    .ok_or(NearbyRefusal::CountOverflow)?;
            }
        }
    }
    Ok(marked_sum
        .iter()
        .zip(&seen_sum)
        .map(|(a, s)| (*a > 0.0 && *s > 0).then(|| *a / *s as f64))
        .collect())
}

/// Above-usual marks in a neighbourhood, including the comment itself.
pub(crate) fn nearby_effect(
    form: NearbyForm,
    near: f64,
    seen: f64,
    rate: Option<f64>,
    prior_strength: f64,
    excess_scale: f64,
    count_scale: f64,
) -> f64 {
    let Some(r) = rate else { return 0.0 };
    let excess = match form {
        NearbyForm::Rate => {
            let x = ((near + prior_strength * r) / (seen + prior_strength)) / r;
            if x > 1.0 {
                (x - 1.0) / excess_scale
            } else {
                0.0
            }
        }
        NearbyForm::Count => {
            let c = near - r * seen;
            if c > 0.0 { c / count_scale } else { 0.0 }
        }
    };
    basic_math::one_minus_exp_neg(excess)
}

impl NeighbourLists {
    pub(crate) fn all_visible(&self, visible: &[CommentId]) -> bool {
        self.ids.iter().all(|id| visible.binary_search(id).is_ok())
    }
}
