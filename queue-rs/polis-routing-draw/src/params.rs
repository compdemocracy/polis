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

/// The group comparison used by nearby importance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NearbyForm {
    Rate,
    Count,
}

/// How the groups' importance contributions combine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NearbyCombine {
    Geomean,
    NoisyOr,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UsualRate {
    Current,
    Fixed(f64),
}

/// Both the source policy and the model revision are part of the rule digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EmbeddingSource {
    #[serde(rename = "delphi-shadow")]
    DelphiShadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EmbeddingModel {
    #[serde(
        rename = "ibm-granite/granite-embedding-311m-multilingual-r2@44399559930365213510b1ee2eb15ded83374f0e:384"
    )]
    Granite,
}

/// The early ticket term, independent of the nearby importance form.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum EarlyTerm {
    Spread,
    Extremity { n: u32, r: f64 },
}

/// The canonical rule text requires every setting, including the early term.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DivisiveGicSettings {
    pub h: u32,
    pub a: f64,
    pub p: f64,
    pub o: f64,
    pub w: f64,
    pub m: f64,
    pub d: u32,
    pub alpha: f64,
    pub kappa: f64,
    pub e: f64,
    pub c: f64,
    pub b: f64,
    pub l: f64,
    pub s: f64,
    pub form: NearbyForm,
    pub combine: NearbyCombine,
    pub usual_rate: UsualRate,
    pub k: u16,
    pub source_policy: EmbeddingSource,
    pub model: EmbeddingModel,
    pub early: EarlyTerm,
}

/// Validated settings. Keep the inline parameter set within its original
/// cache charge. Both discrete settings fit in a byte after validation,
/// and zero is available to represent Current since fixed rates are positive.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DivisiveGicParams {
    h: u32,
    a: f64,
    p: f64,
    o: f64,
    w: f64,
    m: f64,
    d: u8,
    alpha: f64,
    kappa: f64,
    e: f64,
    c: f64,
    b: f64,
    l: f64,
    s: f64,
    form: NearbyForm,
    combine: NearbyCombine,
    fixed_rate: f64,
    k: u8,
    source_policy: EmbeddingSource,
    model: EmbeddingModel,
    early: EarlyTerm,
}

impl Default for DivisiveGicParams {
    fn default() -> Self {
        Self {
            h: 8,
            a: 1.0,
            p: 0.25,
            o: 0.5,
            w: 1.0,
            m: 49.0,
            d: 20,
            alpha: 0.5,
            kappa: 20.0,
            e: 1.0,
            c: 3.0,
            b: 0.15,
            l: 0.6,
            s: 1.0,
            form: NearbyForm::Rate,
            combine: NearbyCombine::Geomean,
            fixed_rate: 0.0,
            k: 10,
            source_policy: EmbeddingSource::DelphiShadow,
            model: EmbeddingModel::Granite,
            early: EarlyTerm::Spread,
        }
    }
}

impl DivisiveGicSettings {
    /// Includes the replay controls. Only `DivisiveGicParams::new` admits
    /// settings to the platform rule.
    pub fn validate_replay(&self) -> Result<(), ParamError> {
        if let EarlyTerm::Extremity { n, r } = self.early {
            if n == 0 {
                return Err(ParamError {
                    name: "n",
                    value: n.to_string(),
                    allowed: "positive u32",
                });
            }
            if !r.is_finite() || r <= 0.0 {
                return Err(ParamError {
                    name: "r",
                    value: r.to_string(),
                    allowed: "positive finite number",
                });
            }
        }
        if self.h == 0 {
            return Err(ParamError {
                name: "h",
                value: self.h.to_string(),
                allowed: "positive u32",
            });
        }
        within("a", self.a, 0.25, 4.0, "[0.25, 4]")?;
        within("p", self.p, 0.0625, 1.0, "[0.0625, 1]")?;
        within("o", self.o, 0.1, 0.5, "[0.1, 0.5]")?;
        within("w", self.w, 0.25, 4.0, "[0.25, 4]")?;
        within("m", self.m, 4.0, 49.0, "[4, 49]")?;
        if !matches!(self.d, 1 | 5 | 10 | 20 | 40) {
            return Err(ParamError {
                name: "d",
                value: self.d.to_string(),
                allowed: "1, 5, 10, 20 or 40",
            });
        }
        within("alpha", self.alpha, 0.05, 4.0, "[0.05, 4]")?;
        within("kappa", self.kappa, 5.0, 80.0, "[5, 80]")?;
        within("e", self.e, 0.25, 4.0, "[0.25, 4]")?;
        within("c", self.c, 0.75, 12.0, "[0.75, 12]")?;
        if self.b != 0.0 {
            within("b", self.b, 0.075, 0.3, "[0.075, 0.3] or zero")?;
        }
        if self.l != 0.0 {
            within("l", self.l, 0.3, 1.2, "[0.3, 1.2] or zero")?;
        }
        if self.s != 0.0 {
            within("s", self.s, 0.5, 2.0, "[0.5, 2] or zero")?;
        }
        if let UsualRate::Fixed(r) = self.usual_rate
            && !(r > 0.0 && r <= 1.0)
        {
            return Err(ParamError {
                name: "usual_rate",
                value: r.to_string(),
                allowed: "current or fixed in (0, 1]",
            });
        }
        if !matches!(self.k, 0 | 1 | 3 | 5 | 10) {
            return Err(ParamError {
                name: "k",
                value: self.k.to_string(),
                allowed: "0, 1, 3, 5 or 10",
            });
        }
        Ok(())
    }
}

/// The math job publishes two components today. Raising n requires changing that job first.
const PLATFORM_EXTREMITY_COMPONENTS: u32 = 2;
/// The smallest extremity scale in the replay sweep.
const PLATFORM_EXTREMITY_R_MIN: f64 = 0.25;
/// The largest extremity scale in the replay sweep.
const PLATFORM_EXTREMITY_R_MAX: f64 = 4.0;

impl DivisiveGicParams {
    pub fn new(v: DivisiveGicSettings) -> Result<Self, ParamError> {
        v.validate_replay()?;
        if let EarlyTerm::Extremity { n, r } = v.early {
            if n != PLATFORM_EXTREMITY_COMPONENTS {
                return Err(ParamError {
                    name: "n",
                    value: n.to_string(),
                    allowed: "2",
                });
            }
            within(
                "r",
                r,
                PLATFORM_EXTREMITY_R_MIN,
                PLATFORM_EXTREMITY_R_MAX,
                "[0.25, 4]",
            )?;
        }
        within("p", v.p, 0.0625, 0.5, "[0.0625, 0.5]")?;
        within("b", v.b, 0.075, 0.3, "[0.075, 0.3]")?;
        within("l", v.l, 0.3, 1.2, "[0.3, 1.2]")?;
        within("s", v.s, 0.5, 2.0, "[0.5, 2]")?;
        if v.d < 2 {
            return Err(ParamError {
                name: "d",
                value: v.d.to_string(),
                allowed: "5, 10, 20 or 40",
            });
        }
        if v.k == 0 {
            return Err(ParamError {
                name: "k",
                value: v.k.to_string(),
                allowed: "1, 3, 5 or 10",
            });
        }
        if v.form != NearbyForm::Rate {
            return Err(ParamError {
                name: "form",
                value: "count".into(),
                allowed: "rate",
            });
        }
        if v.m <= v.w.max(v.o + 1.0) * (1.0 + v.s * (v.b + v.l)) {
            return Err(ParamError {
                name: "m",
                value: v.m.to_string(),
                allowed: "greater than max(w, o + 1) * (1 + s * (b + l))",
            });
        }
        Ok(Self {
            h: v.h,
            a: v.a,
            p: v.p,
            o: v.o,
            w: v.w,
            m: v.m,
            d: v.d as u8,
            alpha: v.alpha,
            kappa: v.kappa,
            e: v.e,
            c: v.c,
            b: v.b,
            l: v.l,
            s: v.s,
            form: v.form,
            combine: v.combine,
            fixed_rate: match v.usual_rate {
                UsualRate::Current => 0.0,
                UsualRate::Fixed(rate) => rate,
            },
            k: v.k as u8,
            source_policy: v.source_policy,
            model: v.model,
            early: v.early,
        })
    }

    pub fn settings(&self) -> DivisiveGicSettings {
        DivisiveGicSettings {
            h: self.h,
            a: self.a,
            p: self.p,
            o: self.o,
            w: self.w,
            m: self.m,
            d: self.d(),
            alpha: self.alpha,
            kappa: self.kappa,
            e: self.e,
            c: self.c,
            b: self.b,
            l: self.l,
            s: self.s,
            form: self.form,
            combine: self.combine,
            usual_rate: if self.fixed_rate == 0.0 {
                UsualRate::Current
            } else {
                UsualRate::Fixed(self.fixed_rate)
            },
            k: self.k(),
            source_policy: self.source_policy,
            model: self.model,
            early: self.early,
        }
    }
    pub fn h(&self) -> u32 {
        self.h
    }
    pub fn w(&self) -> f64 {
        self.w
    }
    pub fn d(&self) -> u32 {
        u32::from(self.d)
    }
    pub fn k(&self) -> u16 {
        u16::from(self.k)
    }
}
