//! The inputs and outputs every rule shares: identifiers, counts, frames,
//! extremity, weights, explanations and the refusals.
//!
//! Every public type keeps its fields private and is built only through a
//! constructor that validates it; where a type is read from JSON, the reading
//! goes through the same constructor.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use polis_routing_draw::types::{
    CommentId, DrawRefusal, GroupId, MAX_CANDIDATES, ParamError, Refusal, SourceId, WEIGHT_CEILING,
};

/// How many participants agreed with, disagreed with and passed on one
/// comment: three unsigned counts, each by name. There is no vote type in this
/// crate and no signed number that could stand for one; what a stored or an
/// exported vote value means is decided by whoever counts.
///
/// Seen is never stored: it is `agreed + disagreed + passed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(from = "CountsRaw")]
pub struct Counts {
    agreed: u32,
    disagreed: u32,
    passed: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CountsRaw {
    agreed: u32,
    disagreed: u32,
    passed: u32,
}

impl From<CountsRaw> for Counts {
    fn from(raw: CountsRaw) -> Self {
        Self::new(raw.agreed, raw.disagreed, raw.passed)
    }
}

impl Counts {
    pub fn new(agreed: u32, disagreed: u32, passed: u32) -> Self {
        Self {
            agreed,
            disagreed,
            passed,
        }
    }

    /// From the math engine's `{A, D, S}` shape: passes are
    /// `S - (A + D)`, as the engine computes them. A seen count below
    /// `A + D` is refused.
    pub fn from_seen(agreed: u32, disagreed: u32, seen: u64) -> Result<Self, Refusal> {
        let voted = u64::from(agreed) + u64::from(disagreed);
        if seen < voted {
            return Err(Refusal::SeenBelowVotes {
                agreed,
                disagreed,
                seen,
            });
        }
        let passed = u32::try_from(seen - voted).map_err(|_| Refusal::CountOverflow)?;
        Ok(Self::new(agreed, disagreed, passed))
    }

    pub fn agreed(self) -> u32 {
        self.agreed
    }
    pub fn disagreed(self) -> u32 {
        self.disagreed
    }
    pub fn passed(self) -> u32 {
        self.passed
    }

    /// `agreed + disagreed + passed`. Three `u32` values sum to at most
    /// 3 x (2^32 - 1), so this sum in `u64` is exact and cannot wrap.
    pub fn seen(self) -> u64 {
        u64::from(self.agreed) + u64::from(self.disagreed) + u64::from(self.passed)
    }
}

fn unique_map<V>(
    cells: impl IntoIterator<Item = (CommentId, V)>,
) -> Result<BTreeMap<CommentId, V>, Refusal> {
    let mut map = BTreeMap::new();
    for (id, value) in cells {
        // A duplicate is refused before insertion, so no value is overwritten.
        if map.contains_key(&id) {
            return Err(Refusal::DuplicateComment(id));
        }
        map.insert(id, value);
    }
    Ok(map)
}

/// The per-comment counts the historical equation consumes, already summed
/// over the previous scoring tick's opinion groups. A comment absent from the
/// frame was not scored in that tick; it does not mean zero votes.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoricalCountFrame {
    source: SourceId,
    cells: BTreeMap<CommentId, Counts>,
}

impl HistoricalCountFrame {
    pub fn new(
        source: SourceId,
        cells: impl IntoIterator<Item = (CommentId, Counts)>,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            source,
            cells: unique_map(cells)?,
        })
    }
    pub fn source(&self) -> &SourceId {
        &self.source
    }
    pub fn get(&self, id: CommentId) -> Option<Counts> {
        self.cells.get(&id).copied()
    }
    pub fn len(&self) -> usize {
        self.cells.len()
    }
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }
    pub fn ids(&self) -> impl Iterator<Item = CommentId> + '_ {
        self.cells.keys().copied()
    }
    /// The votes seen across every comment of the frame, refused rather than
    /// wrapped if the sum leaves `u64`.
    pub fn total_seen(&self) -> Result<u64, Refusal> {
        self.cells.values().try_fold(0u64, |sum, c| {
            sum.checked_add(c.seen()).ok_or(Refusal::CountOverflow)
        })
    }
}

/// A comment's extremity: finite and not negative. Its one source is the math
/// result's stored `pca.comment-extremity`, aligned by the result's `tids`; a
/// caller passes the stored value through and never recomputes it.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Extremity(f64);

impl Extremity {
    pub fn new(value: f64) -> Result<Self, Refusal> {
        if !value.is_finite() || value < 0.0 {
            return Err(Refusal::InvalidExtremity);
        }
        Ok(Self(value))
    }
    pub fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for Extremity {
    type Error = Refusal;
    fn try_from(value: f64) -> Result<Self, Refusal> {
        Self::new(value)
    }
}

impl From<Extremity> for f64 {
    fn from(e: Extremity) -> f64 {
        e.0
    }
}

/// The current tick's extremity for each comment.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtremityFrame {
    source: SourceId,
    values: BTreeMap<CommentId, Extremity>,
}

impl ExtremityFrame {
    pub fn new(
        source: SourceId,
        values: impl IntoIterator<Item = (CommentId, Extremity)>,
    ) -> Result<Self, Refusal> {
        Ok(Self {
            source,
            values: unique_map(values)?,
        })
    }
    pub fn source(&self) -> &SourceId {
        &self.source
    }
    pub fn get(&self, id: CommentId) -> Option<Extremity> {
        self.values.get(&id).copied()
    }
    pub fn ids(&self) -> impl Iterator<Item = CommentId> + '_ {
        self.values.keys().copied()
    }
}

/// Signed principal component loadings in the fit's original column order.
/// The count is of participants in the fit, including those without a group.
#[derive(Clone, Debug, PartialEq)]
pub struct ComponentFrame {
    source: SourceId,
    participants: u64,
    ids: Vec<CommentId>,
    rows: Vec<Vec<f64>>,
}

impl ComponentFrame {
    /// An empty conversation can have one-wide placeholder rows. Check
    /// for absent ids before comparing row widths.
    pub fn new(
        source: SourceId,
        participants: u64,
        ids: Vec<CommentId>,
        rows: Vec<Vec<f64>>,
    ) -> Result<Option<Self>, crate::DivisiveGicRefusal> {
        if ids.is_empty() {
            return Ok(None);
        }
        unique_map(ids.iter().map(|&id| (id, ())))?;
        for row in &rows {
            if row.len() != ids.len() {
                return Err(crate::DivisiveGicRefusal::ComponentWidth);
            }
            if row.iter().any(|x| !x.is_finite()) {
                return Err(crate::DivisiveGicRefusal::InvalidLoading);
            }
        }
        if rows.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            source,
            participants,
            ids,
            rows,
        }))
    }

    pub fn source(&self) -> &SourceId {
        &self.source
    }
    pub fn participants(&self) -> u64 {
        self.participants
    }
    pub fn ids(&self) -> &[CommentId] {
        &self.ids
    }
    pub fn rows(&self) -> &[Vec<f64>] {
        &self.rows
    }
}

/// A rule's weight for one comment: finite, not negative and at most
/// `WEIGHT_CEILING`. Only this crate builds one.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd, Serialize)]
pub struct Weight(f64);

impl Weight {
    pub(crate) fn checked(value: f64) -> Option<Self> {
        (value.is_finite() && (0.0..=WEIGHT_CEILING).contains(&value)).then_some(Self(value))
    }
    pub fn get(self) -> f64 {
        self.0
    }
}

/// The stable names of the factors an explanation can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FactorName {
    AgreeShare,
    NotPassShare,
    SideShare,
    ExtremityBoost,
    AxisBoost,
    Novelty,
    Meta,
    GroupConsensus,
    Importance,
}

impl FactorName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgreeShare => "agree_share",
            Self::NotPassShare => "not_pass_share",
            Self::SideShare => "side_share",
            Self::ExtremityBoost => "extremity_boost",
            Self::AxisBoost => "axis_boost",
            Self::Novelty => "novelty",
            Self::Meta => "meta",
            Self::GroupConsensus => "group_consensus",
            Self::Importance => "importance",
        }
    }
}

/// One named factor of a weight and its value.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Factor {
    name: FactorName,
    value: f64,
}

impl Factor {
    pub(crate) fn new(name: FactorName, value: f64) -> Self {
        Self { name, value }
    }
    pub fn name(self) -> FactorName {
        self.name
    }
    pub fn value(self) -> f64 {
        self.value
    }
}

/// How a weight was made: the factors inside the power, multiplied left to
/// right; the power, taken by repeated multiplication; then the factors
/// outside it, left to right. A rule computes its weight by evaluating its
/// explanation, so the two agree bit for bit (a property of this
/// implementation, not evidence from an independent oracle).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Explanation {
    inner: Vec<Factor>,
    exponent: u8,
    outer: Vec<Factor>,
}

impl Explanation {
    pub(crate) fn new(inner: Vec<Factor>, exponent: u8, outer: Vec<Factor>) -> Self {
        Self {
            inner,
            exponent,
            outer,
        }
    }
    pub fn inner(&self) -> &[Factor] {
        &self.inner
    }
    pub fn exponent(&self) -> u8 {
        self.exponent
    }
    pub fn outer(&self) -> &[Factor] {
        &self.outer
    }

    /// The weight, evaluated left to right.
    pub fn evaluate(&self) -> f64 {
        match self.evaluate_checked() {
            Ok(v) | Err((v, _)) => v,
        }
    }

    /// The weight, or the first step at which the running value left the
    /// finite range `[0, WEIGHT_CEILING]` together with that step's name.
    pub(crate) fn evaluate_checked(&self) -> Result<f64, (f64, &'static str)> {
        let in_range = |v: f64| v.is_finite() && (0.0..=WEIGHT_CEILING).contains(&v);
        let mut base = 1.0f64;
        for f in &self.inner {
            if !in_range(f.value) {
                return Err((f.value, f.name.as_str()));
            }
            base *= f.value;
            if !in_range(base) {
                return Err((base, f.name.as_str()));
            }
        }
        let mut value = base;
        for _ in 1..self.exponent {
            value *= base;
        }
        if !in_range(value) {
            return Err((value, "power"));
        }
        for f in &self.outer {
            value *= f.value;
            if !in_range(value) {
                return Err((value, f.name.as_str()));
            }
        }
        Ok(value)
    }
}
