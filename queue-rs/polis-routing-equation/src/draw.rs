//! `stored-weights/1` and the shared draw arithmetic, `legacy-cdf/1`.
//!
//! The arithmetic is today's inverse CDF, as the Node server's
//! `selectProbabilistically` (`server/src/nextComment.ts`) and the Rust
//! selector's `select` (`queue-rs/polis-api/src/next_comment.rs`) compute it:
//! running sums in the candidates' order, `random_n = unit * total`, and the
//! first candidate whose running sum is greater than `random_n`.
//!
//! The draw itself, its receipt and the stored map live in the draw crate
//! (`polis-routing-draw`), which evaluates no rule; they are re-exported here
//! unchanged. What stays here is the one thing that reads this crate's
//! computed weights: making a stored map from them.

pub use polis_routing_draw::draw::*;

use crate::corrected::CorrectedWeights;
use crate::historical::HistoricalWeights;
use crate::registry::ParamSet;
use crate::types::{Refusal, SourceId};

/// Makes a stored map, which `stored-weights/1` draws, from weights this
/// crate computed. A trait because `StoredWeights` is the draw crate's type;
/// bring it into scope to call `StoredWeights::from_historical` and
/// `StoredWeights::from_latest` as before.
pub trait StoredWeightsFrom: Sized {
    /// The weights `historical/1` gave, as a stored map: each scored comment
    /// its weight; unscored comments are absent (and so draw at 1). `source`
    /// names this map; the provenance keeps the parameter set and the two
    /// frames' sources that computed it.
    fn from_historical(source: SourceId, weights: &HistoricalWeights) -> Self;
    /// The weights a `/2` rule (`symmetric/2` or `symmetric-gic/2`, with or
    /// without a term) gave, as a map `stored-weights/1` draws: each scored
    /// comment its weight; unscored comments are absent (and so draw at 1).
    /// The provenance keeps the producing rule, its parameters, terms and
    /// sources, under `base-counts:lag-0`.
    ///
    /// Refused (`BaseMismatch`): weights of any other rule (the `/1` rules'
    /// weights are drawn by their floor plan, as before), and weights with
    /// excluded comments, which a stored map cannot tell apart from absent
    /// ones (a draw would give them 1).
    fn from_latest(source: SourceId, weights: &CorrectedWeights) -> Result<Self, Refusal>;
}

impl StoredWeightsFrom for StoredWeights {
    fn from_historical(source: SourceId, weights: &HistoricalWeights) -> Self {
        StoredWeights::computed(
            source,
            WeightProvenance::Historical1(weights.provenance().clone()),
            weights.scored().map(|(id, s)| (id, s.weight().get())),
        )
    }

    fn from_latest(source: SourceId, weights: &CorrectedWeights) -> Result<Self, Refusal> {
        let latest = matches!(
            weights.params(),
            ParamSet::Symmetric2(_) | ParamSet::SymmetricGic2(_)
        ) && weights.latest_counts().is_some();
        if !latest || weights.excluded().next().is_some() {
            return Err(Refusal::BaseMismatch);
        }
        Ok(StoredWeights::computed(
            source,
            WeightProvenance::Corrected(weights.provenance()),
            weights.scored().map(|(id, s)| (id, s.weight().get())),
        ))
    }
}
