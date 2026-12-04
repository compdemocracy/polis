//! The parameters of every rule and the provenance a receipt names: plain
//! data with its canonical text and its validation. Nothing here reads a
//! frame or a count or computes a weight; the functions that do are in the
//! routing equation crate, which takes these types from here.

use crate::types::{CommentId, ParamError, Refusal, SourceId};
use std::collections::BTreeSet;

#[doc(hidden)]
pub fn within(
    name: &'static str,
    value: f64,
    lo: f64,
    hi: f64,
    allowed: &'static str,
) -> Result<(), ParamError> {
    if value.is_finite() && value >= lo && value <= hi {
        Ok(())
    } else {
        Err(ParamError {
            name,
            value: format!("{value:?}"),
            allowed,
        })
    }
}

/// Which math update's counts feed a rule's base count term. A fixed
/// property of a rule version, never a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CountPolicy {
    /// The counts summed over the opinion groups of the update before the
    /// one read; extremity and groups come from the update read.
    Lag1,
    /// The counts summed over the opinion groups of the update read itself;
    /// everything comes from that one update.
    Lag0,
}

impl CountPolicy {
    pub const ALL: [CountPolicy; 2] = [CountPolicy::Lag1, CountPolicy::Lag0];

    /// `base-counts:lag-1` or `base-counts:lag-0`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Lag1 => "base-counts:lag-1",
            Self::Lag0 => "base-counts:lag-0",
        }
    }

    /// The policy of exactly that name; every other spelling is `None`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.name() == name)
    }
}

/// What a corrected rule does with a meta comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaPolicy {
    /// A scored meta comment weighs `meta_inner ^ exponent` (49 at the
    /// defaults), outside every other factor: today's behaviour.
    Fixed,
    /// A meta comment is scored like any other comment.
    Ordinary,
    /// A meta comment gets no weight and is listed as excluded; a draw must
    /// not be given it as a candidate.
    Exclude,
}

impl MetaPolicy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Ordinary => "ordinary",
            Self::Exclude => "exclude",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Fixed, Self::Ordinary, Self::Exclude]
            .into_iter()
            .find(|m| m.name() == name)
    }
}

/// The parameters of `symmetric/1`: those of `historical/1`, with one
/// `side_prior` in place of the agree and pass priors, and the meta policy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SymmetricParams {
    side_prior: f64,
    seen_prior: f64,
    extremity_offset: f64,
    novelty_amplitude: f64,
    novelty_halving_votes: f64,
    exponent: u8,
    meta_inner: f64,
    meta_policy: MetaPolicy,
}

impl Default for SymmetricParams {
    fn default() -> Self {
        Self {
            side_prior: 1.0,
            seen_prior: 2.0,
            extremity_offset: 1.0,
            novelty_amplitude: 8.0,
            novelty_halving_votes: 5.0,
            exponent: 2,
            meta_inner: 7.0,
            meta_policy: MetaPolicy::Fixed,
        }
    }
}

impl SymmetricParams {
    /// Validates every range and the coupled one, `side_prior <= seen_prior`,
    /// on which the side share is in (0, 1].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        side_prior: f64,
        seen_prior: f64,
        extremity_offset: f64,
        novelty_amplitude: f64,
        novelty_halving_votes: f64,
        exponent: u8,
        meta_inner: f64,
        meta_policy: MetaPolicy,
    ) -> Result<Self, ParamError> {
        const SIDE: &str = "[1e-3, 1000], and seen_prior - side_prior >= 0";
        within("side_prior", side_prior, 1e-3, 1000.0, SIDE)?;
        within("seen_prior", seen_prior, 1e-3, 1000.0, "[1e-3, 1000]")?;
        within(
            "extremity_offset",
            extremity_offset,
            1e-3,
            100.0,
            "[1e-3, 100]",
        )?;
        within(
            "novelty_amplitude",
            novelty_amplitude,
            0.0,
            1000.0,
            "[0, 1000]",
        )?;
        within(
            "novelty_halving_votes",
            novelty_halving_votes,
            1e-3,
            1e6,
            "[1e-3, 1e6]",
        )?;
        within("meta_inner", meta_inner, 1e-3, 1e6, "[1e-3, 1e6]")?;
        if !(1..=4).contains(&exponent) {
            return Err(ParamError {
                name: "exponent",
                value: exponent.to_string(),
                allowed: "an integer from 1 to 4",
            });
        }
        if seen_prior - side_prior < 0.0 {
            return Err(ParamError {
                name: "side_prior",
                value: format!("{side_prior:?}"),
                allowed: SIDE,
            });
        }
        Ok(Self {
            side_prior,
            seen_prior,
            extremity_offset,
            // One representation of zero, as in `historical/1`.
            novelty_amplitude: if novelty_amplitude == 0.0 {
                0.0
            } else {
                novelty_amplitude
            },
            novelty_halving_votes,
            exponent,
            meta_inner,
            meta_policy,
        })
    }

    pub fn side_prior(&self) -> f64 {
        self.side_prior
    }
    pub fn seen_prior(&self) -> f64 {
        self.seen_prior
    }
    pub fn extremity_offset(&self) -> f64 {
        self.extremity_offset
    }
    pub fn novelty_amplitude(&self) -> f64 {
        self.novelty_amplitude
    }
    pub fn novelty_halving_votes(&self) -> f64 {
        self.novelty_halving_votes
    }
    pub fn exponent(&self) -> u8 {
        self.exponent
    }
    pub fn meta_inner(&self) -> f64 {
        self.meta_inner
    }
    pub fn meta_policy(&self) -> MetaPolicy {
        self.meta_policy
    }
}

/// Which form of the group-informed consensus factor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsensusForm {
    /// `gic-mean/1`: the report's form.
    GicMean1,
    /// `gic-geomean/1`: the geometric mean, passes included.
    GicGeomean1,
}

impl ConsensusForm {
    pub fn name(self) -> &'static str {
        match self {
            Self::GicMean1 => "gic-mean/1",
            Self::GicGeomean1 => "gic-geomean/1",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::GicMean1, Self::GicGeomean1]
            .into_iter()
            .find(|f| f.name() == name)
    }
}

/// The parameters of the group-informed consensus factor (both forms).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GicParams {
    offset: f64,
    min_groups: u8,
}

impl Default for GicParams {
    fn default() -> Self {
        Self {
            offset: 0.5,
            min_groups: 2,
        }
    }
}

impl GicParams {
    /// `gic_offset` in [1e-3, 100] (the factor is then always positive) and
    /// `gic_min_groups` an integer from 1 to 64.
    pub fn new(offset: f64, min_groups: u8) -> Result<Self, ParamError> {
        within("gic_offset", offset, 1e-3, 100.0, "[1e-3, 100]")?;
        if !(1..=64).contains(&min_groups) {
            return Err(ParamError {
                name: "gic_min_groups",
                value: min_groups.to_string(),
                allowed: "an integer from 1 to 64",
            });
        }
        Ok(Self { offset, min_groups })
    }
    pub fn offset(&self) -> f64 {
        self.offset
    }
    pub fn min_groups(&self) -> u8 {
        self.min_groups
    }
}

/// The parameters of `symmetric-gic/1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SymmetricGicParams {
    base: SymmetricParams,
    form: ConsensusForm,
    gic: GicParams,
}

impl Default for SymmetricGicParams {
    fn default() -> Self {
        Self {
            base: SymmetricParams::default(),
            form: ConsensusForm::GicGeomean1,
            gic: GicParams::default(),
        }
    }
}

impl SymmetricGicParams {
    pub fn new(base: SymmetricParams, form: ConsensusForm, gic: GicParams) -> Self {
        Self { base, form, gic }
    }
    pub fn base(&self) -> &SymmetricParams {
        &self.base
    }
    pub fn form(&self) -> ConsensusForm {
        self.form
    }
    pub fn gic(&self) -> &GicParams {
        &self.gic
    }
}

/// Which counts a corrected rule's base count term read, and their source.
/// Set only by the function that computed the weights: a `/1` rule (and
/// `historical/1`) writes `Previous`, a `/2` rule writes `Latest`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseCounts {
    /// Summed over the opinion groups of the update before the one read
    /// (`base-counts:lag-1`).
    Previous(SourceId),
    /// Summed over the opinion groups of the update read
    /// (`base-counts:lag-0`); its source is the group frame's.
    Latest(SourceId),
}

impl BaseCounts {
    /// The policy these counts were read under.
    pub fn policy(&self) -> CountPolicy {
        match self {
            Self::Previous(_) => CountPolicy::Lag1,
            Self::Latest(_) => CountPolicy::Lag0,
        }
    }
    /// The source of the counts, whichever update they came from.
    pub fn source(&self) -> &SourceId {
        match self {
            Self::Previous(s) | Self::Latest(s) => s,
        }
    }
}

/// The parameters of `historical/1`. Every default is the constant in the
/// Python source; changing a default is a new rule version (`historical/2`),
/// while running another allowed set is a parameter set of this one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HistoricalParams {
    agree_prior: f64,
    pass_prior: f64,
    seen_prior: f64,
    extremity_offset: f64,
    novelty_amplitude: f64,
    novelty_halving_votes: f64,
    exponent: u8,
    meta_inner: f64,
}

impl Default for HistoricalParams {
    fn default() -> Self {
        Self {
            agree_prior: 1.0,
            pass_prior: 1.0,
            seen_prior: 2.0,
            extremity_offset: 1.0,
            novelty_amplitude: 8.0,
            novelty_halving_votes: 5.0,
            exponent: 2,
            meta_inner: 7.0,
        }
    }
}

impl HistoricalParams {
    /// Validates every parameter against its allowed range, and the coupled
    /// ranges: `agree_prior <= seen_prior` and
    /// `seen_prior - pass_prior >= 1e-3`. On these ranges every factor of
    /// the weight has a positive lower bound.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        agree_prior: f64,
        pass_prior: f64,
        seen_prior: f64,
        extremity_offset: f64,
        novelty_amplitude: f64,
        novelty_halving_votes: f64,
        exponent: u8,
        meta_inner: f64,
    ) -> Result<Self, ParamError> {
        within(
            "agree_prior",
            agree_prior,
            1e-3,
            1000.0,
            "[1e-3, 1000], and <= seen_prior",
        )?;
        within(
            "pass_prior",
            pass_prior,
            1e-3,
            1000.0,
            "[1e-3, 1000], and seen_prior - pass_prior >= 1e-3",
        )?;
        within("seen_prior", seen_prior, 1e-3, 1000.0, "[1e-3, 1000]")?;
        within(
            "extremity_offset",
            extremity_offset,
            1e-3,
            100.0,
            "[1e-3, 100]",
        )?;
        within(
            "novelty_amplitude",
            novelty_amplitude,
            0.0,
            1000.0,
            "[0, 1000]",
        )?;
        within(
            "novelty_halving_votes",
            novelty_halving_votes,
            1e-3,
            1e6,
            "[1e-3, 1e6]",
        )?;
        within("meta_inner", meta_inner, 1e-3, 1e6, "[1e-3, 1e6]")?;
        if !(1..=4).contains(&exponent) {
            return Err(ParamError {
                name: "exponent",
                value: exponent.to_string(),
                allowed: "an integer from 1 to 4",
            });
        }
        if agree_prior > seen_prior {
            return Err(ParamError {
                name: "agree_prior",
                value: format!("{agree_prior:?}"),
                allowed: "[1e-3, 1000], and <= seen_prior",
            });
        }
        if seen_prior - pass_prior < 1e-3 {
            return Err(ParamError {
                name: "pass_prior",
                value: format!("{pass_prior:?}"),
                allowed: "[1e-3, 1000], and seen_prior - pass_prior >= 1e-3",
            });
        }
        Ok(Self {
            agree_prior,
            pass_prior,
            seen_prior,
            extremity_offset,
            // Signed zero has no mathematical distinction in this parameter.
            // Keep one representation for equal parameter sets and receipts.
            novelty_amplitude: if novelty_amplitude == 0.0 {
                0.0
            } else {
                novelty_amplitude
            },
            novelty_halving_votes,
            exponent,
            meta_inner,
        })
    }

    pub fn agree_prior(&self) -> f64 {
        self.agree_prior
    }
    pub fn pass_prior(&self) -> f64 {
        self.pass_prior
    }
    pub fn seen_prior(&self) -> f64 {
        self.seen_prior
    }
    pub fn extremity_offset(&self) -> f64 {
        self.extremity_offset
    }
    pub fn novelty_amplitude(&self) -> f64 {
        self.novelty_amplitude
    }
    pub fn novelty_halving_votes(&self) -> f64 {
        self.novelty_halving_votes
    }
    pub fn exponent(&self) -> u8 {
        self.exponent
    }
    pub fn meta_inner(&self) -> f64 {
        self.meta_inner
    }
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The comments the conversation marks as meta. A scored meta comment weighs
/// `meta_inner ^ exponent` (49 at the defaults).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetaComments(BTreeSet<CommentId>);

impl MetaComments {
    pub fn new(ids: impl IntoIterator<Item = CommentId>) -> Result<Self, Refusal> {
        let mut set = BTreeSet::new();
        for id in ids {
            if !set.insert(id) {
                return Err(Refusal::DuplicateComment(id));
            }
        }
        Ok(Self(set))
    }
    pub fn none() -> Self {
        Self::default()
    }
    pub fn contains(&self, id: CommentId) -> bool {
        self.0.contains(&id)
    }
    pub fn ids(&self) -> impl Iterator<Item = CommentId> + '_ {
        self.0.iter().copied()
    }
    /// The meta comments as the ordered set a draw looks them up in.
    pub fn set(&self) -> &BTreeSet<CommentId> {
        &self.0
    }
}

/// What produced a set of `historical/1` weights: the exact parameter set and
/// the sources of the two frames it read. Computed weight maps receive this
/// only through `historical_1`; their provenance cannot be supplied by a caller.
/// Reading a receipt also restores its claimed provenance, without computing
/// weights or authenticating the claim. That receipt cannot construct a
/// computed weight map.
///
/// It comes from the weights (`historical_1` in the routing equation crate,
/// the one caller of its hidden constructor), or from a receipt read back.
/// Its fields are private, so it cannot be written out by a caller:
///
/// ```compile_fail,E0451
/// use polis_routing_draw::{HistoricalParams, HistoricalProvenance, SourceId};
/// let s = SourceId::new("previous").unwrap();
/// let p = HistoricalProvenance {
///     params: HistoricalParams::default(),
///     previous_counts: s.clone(),
///     current_extremity: s,
/// };
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct HistoricalProvenance {
    params: HistoricalParams,
    previous_counts: SourceId,
    current_extremity: SourceId,
}

impl HistoricalProvenance {
    /// For the routing equation crate's `historical_1` and the receipt reader
    /// only: a provenance states what computed the weights.
    #[doc(hidden)]
    pub fn new(
        params: HistoricalParams,
        previous_counts: SourceId,
        current_extremity: SourceId,
    ) -> Self {
        Self {
            params,
            previous_counts,
            current_extremity,
        }
    }
    pub fn params(&self) -> &HistoricalParams {
        &self.params
    }
    /// The source of the previous tick's count frame.
    pub fn previous_counts(&self) -> &SourceId {
        &self.previous_counts
    }
    /// The source of the current tick's extremity frame.
    pub fn current_extremity(&self) -> &SourceId {
        &self.current_extremity
    }
}

/// The parameters of `importance-lift/1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiftParams {
    prior_strength: f64,
    cap: f64,
}

impl Default for LiftParams {
    fn default() -> Self {
        Self {
            prior_strength: 20.0,
            cap: 3.0,
        }
    }
}

impl LiftParams {
    /// `prior_strength` (k) in [0, 1e6]; `cap` in [1, 1000].
    pub fn new(prior_strength: f64, cap: f64) -> Result<Self, ParamError> {
        crate::params::within("prior_strength", prior_strength, 0.0, 1e6, "[0, 1e6]")?;
        crate::params::within("cap", cap, 1.0, 1000.0, "[1, 1000]")?;
        Ok(Self {
            prior_strength: prior_strength + 0.0,
            cap,
        })
    }
    pub fn prior_strength(&self) -> f64 {
        self.prior_strength
    }
    pub fn cap(&self) -> f64 {
        self.cap
    }
}

/// The parameters of `importance-normalized-lift/1`: an optional cap.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct NormalizedLiftParams {
    cap: Option<f64>,
}

impl NormalizedLiftParams {
    /// `cap`, when given, in [1, 1e6]. None (the default) is unbounded.
    pub fn new(cap: Option<f64>) -> Result<Self, ParamError> {
        if let Some(c) = cap {
            crate::params::within("cap", c, 1.0, 1e6, "[1, 1e6], or none")?;
        }
        Ok(Self { cap })
    }
    pub fn cap(&self) -> Option<f64> {
        self.cap
    }
}

/// An importance term with its complete parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TermParams {
    ImportanceLift1(LiftParams),
    ImportanceNormalizedLift1(NormalizedLiftParams),
}

impl TermParams {
    pub fn name(&self) -> &'static str {
        match self {
            Self::ImportanceLift1(_) => "importance-lift/1",
            Self::ImportanceNormalizedLift1(_) => "importance-normalized-lift/1",
        }
    }
    /// `{"term":<name>,"params":{...}}`, every parameter written out.
    pub fn to_plain(&self) -> String {
        match self {
            Self::ImportanceLift1(p) => format!(
                "{{\"term\":\"importance-lift/1\",\"params\":{{\"prior_strength\":{},\"cap\":{}}}}}",
                crate::registry::number(p.prior_strength),
                crate::registry::number(p.cap)
            ),
            Self::ImportanceNormalizedLift1(p) => format!(
                "{{\"term\":\"importance-normalized-lift/1\",\"params\":{{\"cap\":{}}}}}",
                p.cap
                    .map_or_else(|| "null".to_string(), crate::registry::number)
            ),
        }
    }
    #[doc(hidden)]
    pub fn from_value(value: &serde_json::Value) -> Result<Self, Refusal> {
        let bad = |why: &str| Refusal::Plain(format!("a term: {why}"));
        let top = value.as_object().ok_or_else(|| bad("not an object"))?;
        crate::registry::exact_keys(top, &["term", "params"], "a term")?;
        let params = top
            .get("params")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| bad("params is not an object"))?;
        let float = |k: &str| {
            params
                .get(k)
                .and_then(serde_json::Value::as_f64)
                .ok_or_else(|| bad("a parameter is not a number"))
        };
        match top.get("term").and_then(serde_json::Value::as_str) {
            Some("importance-lift/1") => {
                crate::registry::exact_keys(params, &["prior_strength", "cap"], "params")?;
                LiftParams::new(float("prior_strength")?, float("cap")?)
                    .map(Self::ImportanceLift1)
                    .map_err(Refusal::Param)
            }
            Some("importance-normalized-lift/1") => {
                crate::registry::exact_keys(params, &["cap"], "params")?;
                let cap = match params.get("cap") {
                    Some(serde_json::Value::Null) => None,
                    _ => Some(float("cap")?),
                };
                NormalizedLiftParams::new(cap)
                    .map(Self::ImportanceNormalizedLift1)
                    .map_err(Refusal::Param)
            }
            _ => Err(bad("unknown term")),
        }
    }
}

/// The parameters of `symmetric-gic-floor/1`: `symmetric-gic/1`'s, and the
/// uniform lane's share.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloorParams {
    base: SymmetricGicParams,
    floor_share: f64,
}

impl Default for FloorParams {
    fn default() -> Self {
        Self {
            base: SymmetricGicParams::default(),
            floor_share: 0.1,
        }
    }
}

impl FloorParams {
    /// `floor_share` in [0, 1); a negative zero is stored as +0.
    pub fn new(base: SymmetricGicParams, floor_share: f64) -> Result<Self, ParamError> {
        if !(floor_share.is_finite() && (0.0..1.0).contains(&floor_share)) {
            return Err(crate::floor::share_error(floor_share));
        }
        Ok(Self {
            base,
            floor_share: floor_share + 0.0,
        })
    }
    pub fn base(&self) -> &SymmetricGicParams {
        &self.base
    }
    pub fn floor_share(&self) -> f64 {
        self.floor_share
    }
}
