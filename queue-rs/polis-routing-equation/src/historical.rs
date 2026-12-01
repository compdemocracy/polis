//! `historical/1`: the weight the math engine gives each comment today.
//!
//! The code of record is `priority_metric` in
//! `delphi/polismath/conversation/conversation.py`, fed by the engine's
//! comment-priority loop in the same file. Its arithmetic is followed here to
//! the operation, in the same order.

use crate::types::{
    CommentId, Counts, Explanation, Extremity, ExtremityFrame, Factor, FactorName,
    HistoricalCountFrame, Refusal, SourceId, Weight,
};
pub use polis_routing_draw::params::{HistoricalParams, HistoricalProvenance, MetaComments};
use std::collections::{BTreeMap, BTreeSet};

/// One scored comment: its weight and how it was made.
#[derive(Clone, Debug, PartialEq)]
pub struct Scored {
    weight: Weight,
    explanation: Explanation,
}

impl Scored {
    pub(crate) fn new(weight: Weight, explanation: Explanation) -> Self {
        Self {
            weight,
            explanation,
        }
    }
    pub fn weight(&self) -> Weight {
        self.weight
    }
    pub fn explanation(&self) -> &Explanation {
        &self.explanation
    }
}

/// What `historical/1` gives for a conversation: a weight and explanation for
/// every scored comment, the comments it did not score, and what produced
/// them.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoricalWeights {
    provenance: HistoricalProvenance,
    scored: BTreeMap<CommentId, Scored>,
    unscored: BTreeSet<CommentId>,
}

impl HistoricalWeights {
    pub fn provenance(&self) -> &HistoricalProvenance {
        &self.provenance
    }
    pub fn params(&self) -> &HistoricalParams {
        self.provenance.params()
    }
    pub fn counts_source(&self) -> &SourceId {
        self.provenance.previous_counts()
    }
    pub fn extremity_source(&self) -> &SourceId {
        self.provenance.current_extremity()
    }
    pub fn get(&self, id: CommentId) -> Option<&Scored> {
        self.scored.get(&id)
    }
    pub fn scored(&self) -> impl Iterator<Item = (CommentId, &Scored)> + '_ {
        self.scored.iter().map(|(id, s)| (*id, s))
    }
    /// Comments in only one of the two frames: they get no weight here, and a
    /// draw over stored weights gives them 1, as today.
    pub fn unscored(&self) -> impl Iterator<Item = CommentId> + '_ {
        self.unscored.iter().copied()
    }
}

/// `historical/1` over a conversation. The decision table, in order:
/// 1. invalid inputs were already refused by their constructors;
/// 2. a comment absent from either frame gets no weight (unscored);
/// 3. a scored meta comment weighs `meta_inner ^ exponent`;
/// 4. every other scored comment gets the formula.
///
/// A weight that would leave `[0, 1e150]` is `Refusal::WeightOutOfRange`.
pub fn historical_1(
    params: &HistoricalParams,
    counts: &HistoricalCountFrame,
    extremity: &ExtremityFrame,
    meta: &MetaComments,
) -> Result<HistoricalWeights, Refusal> {
    let mut scored = BTreeMap::new();
    let mut unscored = BTreeSet::new();
    let ids: BTreeSet<CommentId> = counts.ids().chain(extremity.ids()).collect();
    for id in ids {
        let (Some(c), Some(e)) = (counts.get(id), extremity.get(id)) else {
            unscored.insert(id);
            continue;
        };
        let explanation = if meta.contains(id) {
            params.meta()
        } else {
            params.ordinary(c, e)
        };
        let value = explanation
            .evaluate_checked()
            .map_err(|(_, term)| Refusal::WeightOutOfRange { comment: id, term })?;
        let weight = Weight::checked(value).ok_or(Refusal::WeightOutOfRange {
            comment: id,
            term: "power",
        })?;
        scored.insert(
            id,
            Scored {
                weight,
                explanation,
            },
        );
    }
    Ok(HistoricalWeights {
        provenance: HistoricalProvenance::new(
            *params,
            counts.source().clone(),
            extremity.source().clone(),
        ),
        scored,
        unscored,
    })
}

/// The explanation of a scored comment under `historical/1`'s parameters.
trait HistoricalExplain {
    fn ordinary(&self, counts: Counts, extremity: Extremity) -> Explanation;
    fn meta(&self) -> Explanation;
}

impl HistoricalExplain for HistoricalParams {
    /// The explanation of an ordinary (not meta) scored comment, in Python's
    /// order: `(1 - p) * (E + offset) * a`, then times the novelty, then the
    /// power.
    fn ordinary(&self, counts: Counts, extremity: Extremity) -> Explanation {
        // Exact: a seen count is at most 3 x (2^32 - 1), far below 2^53.
        let seen = counts.seen() as f64;
        let p = (f64::from(counts.passed()) + self.pass_prior()) / (seen + self.seen_prior());
        let a = (f64::from(counts.agreed()) + self.agree_prior()) / (seen + self.seen_prior());
        let not_pass = 1.0 - p;
        let boost = extremity.get() + self.extremity_offset();
        let novelty =
            1.0 + self.novelty_amplitude() * 2f64.powf(-seen / self.novelty_halving_votes());
        Explanation::new(
            vec![
                Factor::new(FactorName::NotPassShare, not_pass),
                Factor::new(FactorName::ExtremityBoost, boost),
                Factor::new(FactorName::AgreeShare, a),
                Factor::new(FactorName::Novelty, novelty),
            ],
            self.exponent(),
            vec![],
        )
    }

    fn meta(&self) -> Explanation {
        Explanation::new(
            vec![Factor::new(FactorName::Meta, self.meta_inner())],
            self.exponent(),
            vec![],
        )
    }
}
