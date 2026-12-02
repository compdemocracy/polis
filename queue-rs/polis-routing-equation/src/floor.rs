//! `uniform/1`, the two-lane floor and the stable draw `stable-cdf/1`.
//!
//! The floor mixes two lanes: a stated share of the chance is spread evenly
//! over the candidates (the uniform lane) and the rest follows a base rule's
//! weights (the weighted lane). Each candidate's draw weight is its marginal
//! chance under that mixture,
//!
//! ```text
//! d_j = s_u / n + s_w * w_j / W,     W = sum of w over the candidates,
//! ```
//!
//! with effective shares `s_u = floor_share` and `s_w = 1 - floor_share`, or,
//! when the weighted lane has no mass (W = 0), its share donated to the
//! uniform lane: `s_u = 1`, `s_w = 0`. Mathematically the d_j add up to 1, so
//! d_j is the chance itself; the draw runs today's arithmetic over them and
//! reports `q_j = d_j / T`, T their computed sum. No lane is sampled.
//!
//! `stable-cdf/1` is that arithmetic with validation first: a plan in which a
//! positive draw weight is below 2^-40 of the total is refused
//! (`NumericDegeneracy`), so every candidate that has a chance has one of at
//! least 2^-40 - 2^-50. With fixed ordered candidates and unchanged donation
//! and acceptance branches, small changes in the normalised marginal scores
//! move interval boundaries only a little. Small absolute base-weight changes
//! need not do so near zero mass, and changing candidate membership or order
//! does not preserve a unit's choice.

use crate::corrected::{CorrectedWeights, MetaPolicy};
use crate::historical::{MetaComments, Scored};
use crate::registry::ParamSet;
use crate::types::{DrawRefusal, Refusal, SourceId};
pub use polis_routing_draw::floor::{
    DEGENERACY_RATIO, FloorMarginals, FloorParts, FloorRule, ZERO_MASS_DONATION, floor_marginals,
    stable_cdf, uniform_1,
};
pub use polis_routing_draw::params::FloorParams;
use polis_routing_draw::{Candidates, Drawn, Unit, WeightProvenance};

/// A `symmetric-gic-floor/1` plan: the weights `symmetric-gic/1` gave with
/// the same base parameters, the floor's share, and the meta comments the
/// weights were computed with.
#[derive(Clone, Debug, PartialEq)]
pub struct FloorPlan {
    params: FloorParams,
    weights: CorrectedWeights,
    meta: MetaComments,
}

/// Builds a `symmetric-gic-floor/1` plan. Refused (`BaseMismatch`) unless the
/// weights were computed by `symmetric-gic/1` with exactly the floor's base
/// parameters. `meta` must be the set the weights were computed with (a
/// caller obligation the crate cannot check); under `meta_policy = exclude`
/// it is what decides exclusion at the draw.
pub fn symmetric_gic_floor_1(
    params: &FloorParams,
    weights: CorrectedWeights,
    meta: &MetaComments,
) -> Result<FloorPlan, Refusal> {
    if *weights.params() != ParamSet::SymmetricGic1(*params.base()) {
        return Err(Refusal::BaseMismatch);
    }
    Ok(FloorPlan {
        params: *params,
        weights,
        meta: meta.clone(),
    })
}

/// Builds a `symmetric-gic-floor/2` plan: `symmetric-gic-floor/1`'s floor,
/// draw and refusals over `symmetric-gic/2` weights (`base-counts:lag-0`).
/// Refused (`BaseMismatch`) unless the weights were computed by
/// `symmetric-gic/2` with exactly the floor's base parameters; it takes the
/// computed weights, so it neither has the groups nor rebuilds the counts.
/// `meta` is as for `symmetric_gic_floor_1`.
pub fn symmetric_gic_floor_2(
    params: &FloorParams,
    weights: CorrectedWeights,
    meta: &MetaComments,
) -> Result<FloorPlan, Refusal> {
    if *weights.params() != ParamSet::SymmetricGic2(*params.base())
        || weights.latest_counts().is_none()
    {
        return Err(Refusal::BaseMismatch);
    }
    Ok(FloorPlan {
        params: *params,
        weights,
        meta: meta.clone(),
    })
}

impl FloorPlan {
    /// The rule that draws: `symmetric-gic-floor/1` over `symmetric-gic/1`
    /// weights, `symmetric-gic-floor/2` over `symmetric-gic/2` weights.
    pub fn drawing_rule(&self) -> ParamSet {
        match self.weights.params() {
            ParamSet::SymmetricGic2(_) => ParamSet::SymmetricGicFloor2(self.params),
            _ => ParamSet::SymmetricGicFloor1(self.params),
        }
    }
    pub fn params(&self) -> &FloorParams {
        &self.params
    }
    pub fn weights(&self) -> &CorrectedWeights {
        &self.weights
    }
    /// The meta comments the plan was built with, in ascending id: what a
    /// stored form of the plan writes, so that a plan read back excludes
    /// exactly what this one does. It only reads.
    pub fn meta_ids(&self) -> impl Iterator<Item = crate::types::CommentId> + '_ {
        self.meta.ids()
    }

    /// Whether this plan refuses `id` as an excluded candidate
    /// (`ExcludedCandidate`): under `meta_policy = exclude`, an id in the meta
    /// set the plan was built with; under any policy, an id its weights list
    /// as excluded. It is exactly the first check `draw` and `probabilities`
    /// make for each candidate, read from the plan's own sets: the snapshot
    /// the plan was built from, never current meta state. A caller that drops
    /// the candidate query's rows for which this is true, keeping their
    /// order, passes exactly the candidates the plan admits for exclusion,
    /// with no second copy of the meta set; the draw still makes every check
    /// itself. An id the plan does not know is not excluded (the draw refuses
    /// it as `NeedsBaseline`).
    pub fn excludes(&self, id: crate::types::CommentId) -> bool {
        let exclude = self.params.base().base().meta_policy() == MetaPolicy::Exclude;
        (exclude && self.meta.set().contains(&id)) || self.weights.excluded_set().contains(&id)
    }

    /// The parts this plan's draw reads: its rule, the meta set under
    /// `meta_policy = exclude`, and its weights' excluded, scored and unscored
    /// comments.
    pub fn parts(&self) -> FloorParts<'_, Scored> {
        let exclude = self.params.base().base().meta_policy() == MetaPolicy::Exclude;
        let rule = match self.weights.params() {
            ParamSet::SymmetricGic2(_) => FloorRule::Floor2(self.params),
            _ => FloorRule::Floor1(self.params),
        };
        FloorParts::new(
            rule,
            exclude.then(|| self.meta.set()),
            self.weights.excluded_set(),
            self.weights.scored_map(),
            |s: &Scored| s.weight().get(),
            self.weights.unscored_set(),
        )
    }

    #[cfg(test)]
    fn resolve(&self, candidates: &Candidates) -> Result<(Vec<f64>, usize), DrawRefusal> {
        self.parts().resolve(candidates)
    }

    /// The full marginal vector for these candidates, with the effective
    /// shares and the normalisers.
    pub fn probabilities(&self, candidates: &Candidates) -> Result<FloorMarginals, DrawRefusal> {
        self.parts().probabilities(candidates)
    }

    /// Draws one candidate under `stable-cdf/1` and writes its receipt: the
    /// draw crate's floor draw over this plan's parts.
    /// `weights_source` names the materialized weights the draw read.
    pub fn draw(
        &self,
        candidates: &Candidates,
        unit: Unit,
        weights_source: &SourceId,
        input_source: &SourceId,
    ) -> Result<Drawn, DrawRefusal> {
        self.parts().draw(
            candidates,
            unit,
            weights_source,
            || WeightProvenance::Corrected(self.weights.provenance()),
            input_source,
        )
    }
}

#[cfg(test)]
// The counted key holds a shared counter; its order and equality read only
// the id, so the counter changing cannot move a key in a set.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::mutable_key_type
)]
mod tests {
    //! The floor's resolution against the previous implementation, kept below
    //! for comparison, on many seeded constructed cases; and a count of the
    //! key comparisons the resolution makes, which must grow no faster than
    //! n log n.
    use super::*;
    use crate::corrected::SymmetricGicParams;
    use crate::corrected::{ConsensusForm, GicParams, SymmetricParams};
    use crate::types::{CommentId, Weight};
    use polis_routing_draw::floor::resolve_ids;
    use std::cell::Cell;
    use std::collections::{BTreeMap, BTreeSet};

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    // ---- The previous implementation, kept for comparison. ----
    //
    // `resolve`, `probabilities` and `draw` exactly as they were before the
    // resolution looked candidates up in ordered sets: the excluded and the
    // unscored comments were collected into lists and every candidate was
    // looked up in them by a linear scan, so the work was quadratic.

    fn previous_resolve(
        plan: &FloorPlan,
        candidates: &Candidates,
    ) -> Result<(Vec<f64>, usize), DrawRefusal> {
        let exclude = plan.params.base().base().meta_policy() == MetaPolicy::Exclude;
        let excluded: Vec<CommentId> = plan.weights.excluded().collect();
        let unscored: Vec<CommentId> = plan.weights.unscored().collect();
        let mut base = Vec::with_capacity(candidates.len());
        let mut mapped = 0usize;
        for id in candidates.ids() {
            if (exclude && plan.meta.contains(*id)) || excluded.contains(id) {
                return Err(DrawRefusal::ExcludedCandidate(*id));
            }
            if let Some(s) = plan.weights.get(*id) {
                base.push(s.weight().get());
            } else if unscored.contains(id) {
                mapped += 1;
                base.push(1.0);
            } else {
                return Err(DrawRefusal::NeedsBaseline(*id));
            }
        }
        Ok((base, mapped))
    }

    fn previous_probabilities(
        plan: &FloorPlan,
        candidates: &Candidates,
    ) -> Result<FloorMarginals, DrawRefusal> {
        let (base, _) = previous_resolve(plan, candidates)?;
        floor_marginals(plan.params.floor_share(), &base)
    }

    fn previous_draw(
        plan: &FloorPlan,
        candidates: &Candidates,
        unit: Unit,
        weights_source: &SourceId,
        input_source: &SourceId,
    ) -> Result<Drawn, DrawRefusal> {
        let (base, mapped) = previous_resolve(plan, candidates)?;
        plan.parts().draw_resolved(
            &base,
            mapped,
            candidates,
            unit,
            weights_source,
            || WeightProvenance::Corrected(plan.weights.provenance()),
            input_source,
        )
    }

    // ---- The comparison. ----

    fn bits(v: &[f64]) -> Vec<u64> {
        v.iter().map(|x| x.to_bits()).collect()
    }

    type MarginalBits = (Vec<u64>, Vec<u64>, Vec<u64>, [u64; 4], Vec<String>);

    fn marginal_bits(m: &FloorMarginals) -> MarginalBits {
        (
            bits(m.draw_weights()),
            bits(m.uniform()),
            bits(m.weighted()),
            [
                m.uniform_share().to_bits(),
                m.weighted_share().to_bits(),
                m.uniform_normaliser().to_bits(),
                m.weighted_normaliser().to_bits(),
            ],
            m.donations().to_vec(),
        )
    }

    /// Everything a draw reports, every number by its bits, and its receipt
    /// text.
    fn drawn_bits(d: &Drawn) -> (Drawn, u64, u64, Vec<[u64; 3]>, String) {
        (
            d.clone(),
            d.random_n().to_bits(),
            d.probability().to_bits(),
            d.lanes()
                .iter()
                .map(|l| {
                    [
                        l.share().to_bits(),
                        l.normaliser().to_bits(),
                        l.contribution().to_bits(),
                    ]
                })
                .collect(),
            d.to_plain(),
        )
    }

    fn src(s: &str) -> SourceId {
        SourceId::new(s).unwrap()
    }

    /// What each constructed comment is to the plan.
    #[derive(Clone, Copy)]
    enum Kind {
        Scored(f64),
        Unscored,
        Excluded,
        Stranger,
    }

    /// A constructed plan and its candidates (in a shuffled order), with a
    /// mix of scored (some at zero weight), unscored, excluded and unknown
    /// comments chosen by `mode`, and comments known to the plan that are not
    /// candidates.
    fn constructed_case(rng: &mut XorShift, n: usize, mode: u64) -> (FloorPlan, Vec<CommentId>) {
        let policy = match rng.below(3) {
            _ if mode == 6 => MetaPolicy::Exclude,
            0 => MetaPolicy::Exclude,
            1 => MetaPolicy::Fixed,
            _ => MetaPolicy::Ordinary,
        };
        let share = match rng.below(4) {
            0 => 0.0,
            1 => 0.1,
            2 => 0.5,
            _ => rng.unit(),
        };
        let base = SymmetricParams::new(1.0, 2.0, 1.0, 8.0, 5.0, 2, 7.0, policy).unwrap();
        let params = FloorParams::new(
            SymmetricGicParams::new(base, ConsensusForm::GicGeomean1, GicParams::default()),
            share,
        )
        .unwrap();
        let weight = |rng: &mut XorShift| match rng.below(8) {
            0 => 0.0,
            1 => 1e6 * (1.0 + rng.unit()),
            _ => (rng.below(1000) + 1) as f64 / 7.0,
        };
        // Under mode 6 a large share of the comments that are not candidates
        // are excluded (a tenth, half or all of as many as the candidates).
        let excluded_share = [10, 50, 100][rng.below(3) as usize];
        let kind = |rng: &mut XorShift, candidate: bool| -> Kind {
            let r = rng.below(100);
            match mode {
                6 if candidate && r < 50 => Kind::Scored(weight(rng)),
                6 if candidate => Kind::Unscored,
                6 if r < excluded_share => Kind::Excluded,
                6 => Kind::Scored(weight(rng)),
                0 => Kind::Scored((rng.below(1000) + 1) as f64 / 7.0),
                1 => Kind::Unscored,
                2 => Kind::Scored(0.0),
                3 if r < 50 => Kind::Scored(weight(rng)),
                3 => Kind::Unscored,
                4 if r < 50 => Kind::Scored(0.0),
                4 => Kind::Unscored,
                // Rare excluded and unknown comments, so that some cases
                // resolve and some are refused part way through.
                _ if r < 1 => Kind::Excluded,
                _ if r < 2 => Kind::Stranger,
                _ if r < 60 => Kind::Scored(weight(rng)),
                _ => Kind::Unscored,
            }
        };
        // Sparse, distinct ids; a fifth more comments than candidates (as
        // many again under mode 6), in a shuffled order; the first n are the
        // candidates.
        let known = if mode == 6 { 2 * n } else { n + n / 5 };
        let mut ids: Vec<CommentId> = (0..known)
            .map(|i| CommentId::new((i as u32) * 3 + rng.below(3) as u32))
            .collect();
        for i in (1..ids.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            ids.swap(i, j);
        }
        let all: Vec<(CommentId, Kind)> = ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, kind(rng, i < n)))
            .collect();
        let mut scored = vec![];
        let mut unscored = vec![];
        let mut meta = vec![];
        for (id, k) in &all {
            match k {
                Kind::Scored(w) => {
                    scored.push((*id, Weight::checked(*w).unwrap()));
                    // Meta comments that are scored under the other policies.
                    if policy != MetaPolicy::Exclude && rng.below(20) == 0 {
                        meta.push(*id);
                    }
                }
                Kind::Unscored => unscored.push(*id),
                Kind::Excluded => meta.push(*id),
                Kind::Stranger => {}
            }
        }
        let excluded: Vec<CommentId> = if policy == MetaPolicy::Exclude {
            meta.clone()
        } else {
            vec![]
        };
        let weights = CorrectedWeights::constructed(
            ParamSet::SymmetricGic1(*params.base()),
            [src("previous"), src("current"), src("groups")],
            scored,
            unscored,
            excluded,
        );
        let plan = FloorPlan {
            params,
            weights,
            meta: MetaComments::new(meta).unwrap(),
        };
        let candidates = all.iter().take(n).map(|(id, _)| *id).collect();
        (plan, candidates)
    }

    #[test]
    fn the_resolution_matches_the_previous_implementation_bit_for_bit() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        let (ws, input) = (src("weights"), src("participant"));
        let largest_below_one = 1.0 - f64::EPSILON / 2.0;
        let mut seen = [0usize; 8];
        let cases = 1400;
        for case in 0..cases {
            let n = match case {
                0 => 0,
                1 => 1,
                _ if case % 20 == 0 => rng.below(3001) as usize,
                _ => rng.below(300) as usize,
            };
            let mode = case as u64 % 7;
            let (plan, ids) = constructed_case(&mut rng, n, mode);
            let Ok(candidates) = Candidates::new(ids) else {
                assert_eq!(n, 0, "only an empty list is refused here");
                seen[0] += 1;
                continue;
            };
            let new = plan.resolve(&candidates);
            let old = previous_resolve(&plan, &candidates);
            assert_eq!(
                new.as_ref().map(|(b, m)| (bits(b), *m)),
                old.as_ref().map(|(b, m)| (bits(b), *m)),
                "case {case}: the resolution"
            );
            match &old {
                Err(DrawRefusal::ExcludedCandidate(_)) => seen[1] += 1,
                Err(DrawRefusal::NeedsBaseline(_)) => seen[2] += 1,
                Err(_) => {}
                Ok((b, mapped)) => {
                    seen[3] += 1;
                    if *mapped > 0 {
                        seen[4] += 1;
                    }
                    if b.iter().all(|w| *w == 0.0) {
                        seen[5] += 1;
                    }
                    if mode == 6 && plan.weights.excluded().count() >= n / 10 {
                        seen[7] += 1;
                    }
                }
            }
            assert_eq!(
                plan.probabilities(&candidates).as_ref().map(marginal_bits),
                previous_probabilities(&plan, &candidates)
                    .as_ref()
                    .map(marginal_bits),
                "case {case}: the probabilities"
            );
            let units = [0.0, largest_below_one, rng.unit(), rng.unit(), rng.unit()];
            for x in units {
                let u = Unit::new(x).unwrap();
                let new = plan.draw(&candidates, u, &ws, &input);
                let old = previous_draw(&plan, &candidates, u, &ws, &input);
                if old.is_ok() {
                    seen[6] += 1;
                }
                assert_eq!(
                    new.as_ref().map(drawn_bits),
                    old.as_ref().map(drawn_bits),
                    "case {case}: the draw at {x:?}"
                );
            }
        }
        // Every kind of case was met: an empty list, a refusal for an
        // excluded and for an unknown candidate, resolutions with unscored
        // candidates, with no mass in the weighted lane and beside a large
        // excluded set, and draws.
        assert!(seen.iter().all(|s| *s > 0), "coverage {seen:?}");
    }

    /// The plan's own exclusion filter against the caller's old one (a
    /// retained copy of the meta set the build read, applied under
    /// `exclude`): the same rows in the same order, and every probability,
    /// draw and receipt bit for bit, on many seeded constructed cases; and
    /// `excludes` is exactly the draw's first refusal, id by id.
    #[test]
    fn the_plans_exclusion_filter_matches_the_callers_meta_copy_bit_for_bit() {
        let mut rng = XorShift(0x5851_f42d_4c95_7f2d);
        let (ws, input) = (src("weights"), src("participant"));
        let largest_below_one = 1.0 - f64::EPSILON / 2.0;
        // filtered something, drew, refused after filtering, empty after it
        let mut seen = [0usize; 4];
        for case in 0..1400 {
            let n = if case % 20 == 0 {
                rng.below(3001) as usize
            } else {
                rng.below(300) as usize
            };
            let (plan, rows) = constructed_case(&mut rng, n, case as u64 % 7);
            let copy = plan.meta.clone();
            let exclude = plan.params.base().base().meta_policy() == MetaPolicy::Exclude;
            let old: Vec<CommentId> = rows
                .iter()
                .copied()
                .filter(|id| !(exclude && copy.contains(*id)))
                .collect();
            let new: Vec<CommentId> = rows
                .iter()
                .copied()
                .filter(|id| !plan.excludes(*id))
                .collect();
            assert_eq!(new, old, "case {case}: the filtered rows, in order");
            if new.len() < rows.len() {
                seen[0] += 1;
            }
            for id in &rows {
                let one = Candidates::new(vec![*id]).unwrap();
                assert_eq!(
                    plan.excludes(*id),
                    matches!(plan.resolve(&one), Err(DrawRefusal::ExcludedCandidate(_))),
                    "case {case}: {id:?}"
                );
            }
            let (Ok(a), Ok(b)) = (Candidates::new(old), Candidates::new(new)) else {
                seen[3] += 1;
                continue;
            };
            assert_eq!(a.order_digest(), b.order_digest());
            assert_eq!(
                plan.probabilities(&a).as_ref().map(marginal_bits),
                plan.probabilities(&b).as_ref().map(marginal_bits),
                "case {case}: the probabilities"
            );
            for x in [0.0, largest_below_one, rng.unit(), rng.unit(), rng.unit()] {
                let u = Unit::new(x).unwrap();
                let (da, db) = (plan.draw(&a, u, &ws, &input), plan.draw(&b, u, &ws, &input));
                assert_eq!(
                    da.as_ref().map(drawn_bits),
                    db.as_ref().map(drawn_bits),
                    "case {case}: the draw at {x:?}"
                );
                assert!(
                    !matches!(db, Err(DrawRefusal::ExcludedCandidate(_))),
                    "case {case}: nothing excluded is left"
                );
                if db.is_ok() {
                    seen[1] += 1;
                } else {
                    seen[2] += 1;
                }
            }
        }
        assert!(seen.iter().all(|s| *s > 0), "coverage {seen:?}");
    }

    // ---- The count of key comparisons. ----

    /// A comment id that counts every comparison made with it.
    #[derive(Clone, Copy, Debug)]
    struct Counted<'a> {
        id: u32,
        comparisons: &'a Cell<u64>,
    }

    impl PartialEq for Counted<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.comparisons.set(self.comparisons.get() + 1);
            self.id == other.id
        }
    }
    impl Eq for Counted<'_> {}
    impl PartialOrd for Counted<'_> {
        fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
            Some(self.cmp(other))
        }
    }
    impl Ord for Counted<'_> {
        fn cmp(&self, other: &Self) -> std::cmp::Ordering {
            self.comparisons.set(self.comparisons.get() + 1);
            self.id.cmp(&other.id)
        }
    }

    /// The comparisons the resolution makes for n candidates: all unscored,
    /// or all scored with as many excluded comments that are not candidates.
    /// `previous` runs the previous implementation's linear scans instead.
    fn comparisons(n: u32, all_unscored: bool, previous: bool) -> u64 {
        let count = Cell::new(0u64);
        let key = |id: u32| Counted {
            id,
            comparisons: &count,
        };
        // Candidates in a scrambled order (multiplying by a number coprime
        // to n permutes 0..n).
        let ids: Vec<Counted> = (0..n)
            .map(|i| key(((u64::from(i) * 7919) % u64::from(n)) as u32 * 2))
            .collect();
        let others: BTreeSet<Counted> = (0..n).map(|i| key(i * 2 + 1)).collect();
        let (scored, unscored, excluded): (BTreeMap<Counted, f64>, BTreeSet<Counted>, _) =
            if all_unscored {
                (
                    BTreeMap::new(),
                    ids.iter().copied().collect(),
                    BTreeSet::new(),
                )
            } else {
                (
                    ids.iter().map(|k| (*k, 1.0)).collect(),
                    BTreeSet::new(),
                    others,
                )
            };
        let excluded_list: Vec<Counted> = excluded.iter().copied().collect();
        let unscored_list: Vec<Counted> = unscored.iter().copied().collect();
        count.set(0);
        let mapped = if previous {
            let mut mapped = 0;
            for id in &ids {
                assert!(!excluded_list.contains(id));
                if !scored.contains_key(id) {
                    assert!(unscored_list.contains(id));
                    mapped += 1;
                }
            }
            mapped
        } else {
            let (_, mapped) =
                resolve_ids(&ids, None, &excluded, &scored, |w| *w, &unscored).unwrap();
            mapped
        };
        assert_eq!(mapped, if all_unscored { n as usize } else { 0 });
        count.get()
    }

    #[test]
    fn the_resolution_makes_n_log_n_comparisons_not_n_squared() {
        // From n to 8n, n log n grows about 10.4 times at n = 1000 and n^2
        // 64 times; the bound is 16. Each candidate is also held to at most
        // 4 (log2 n + 2) comparisons per lookup, three lookups.
        let (small, large) = (1000u32, 8000u32);
        for all_unscored in [true, false] {
            let (a, b) = (
                comparisons(small, all_unscored, false),
                comparisons(large, all_unscored, false),
            );
            assert!(
                b <= 16 * a,
                "{a} -> {b} comparisons from {small} to {large}"
            );
            let per_lookup = |n: u32| 4 * (u64::from(n.ilog2()) + 2);
            assert!(b <= u64::from(large) * 3 * per_lookup(large), "{b}");
            // The previous implementation's scans fail the same bound, so
            // the test can see the quadratic shape.
            let (pa, pb) = (
                comparisons(small, all_unscored, true),
                comparisons(large, all_unscored, true),
            );
            assert!(pb > 16 * pa, "the previous shape: {pa} -> {pb}");
        }
    }
}
