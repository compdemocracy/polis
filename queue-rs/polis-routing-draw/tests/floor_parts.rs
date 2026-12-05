//! The floor's draw over stored parts, with no rule evaluated: weights given
//! by hand, the marginals and receipts they must give, and the refusals.
#![allow(clippy::unwrap_used, clippy::panic, clippy::indexing_slicing)]

use polis_routing_draw::{
    Candidates, CommentId, ConsensusForm, DrawRefusal, Drawn, FloorParams, FloorParts, FloorRule,
    GicParams, MetaPolicy, ParamSet, SourceId, SymmetricGicParams, SymmetricParams, Unit,
    WeightProvenance,
};
use std::collections::{BTreeMap, BTreeSet};

fn params(floor: f64) -> FloorParams {
    let base = SymmetricParams::new(1.0, 2.0, 1.0, 8.0, 5.0, 2, 7.0, MetaPolicy::Exclude).unwrap();
    FloorParams::new(
        SymmetricGicParams::new(base, ConsensusForm::GicGeomean1, GicParams::default()),
        floor,
    )
    .unwrap()
}

fn id(n: u32) -> CommentId {
    CommentId::new(n)
}

fn src(s: &str) -> SourceId {
    SourceId::new(s).unwrap()
}

#[test]
fn two_scored_comments_at_one_and_three_with_a_tenth_floor() {
    let p = params(0.1);
    let scored: BTreeMap<CommentId, f64> = [(id(1), 1.0), (id(2), 3.0)].into_iter().collect();
    let none = BTreeSet::new();
    let parts = FloorParts::new(FloorRule::Floor2(p), None, &none, &scored, |w| *w, &none);
    let c = Candidates::new(vec![id(1), id(2)]).unwrap();
    let m = parts.probabilities(&c).unwrap();
    let want = [0.1 * 0.5 + 0.9 * 0.25, 0.1 * 0.5 + 0.9 * 0.75];
    for (got, want) in m.draw_weights().iter().zip(want) {
        assert!((got / m.draw_weights().iter().sum::<f64>() - want).abs() < 1e-12);
    }
    let d = parts
        .draw(
            &c,
            Unit::new(0.9).unwrap(),
            &src("weights"),
            || WeightProvenance::MathEngineStored,
            &src("input"),
        )
        .unwrap();
    assert_eq!(d.comment(), id(2));
    assert_eq!(*d.rule_params(), ParamSet::SymmetricGicFloor2(p));
    assert!((d.probability() - want[1]).abs() < 1e-12);
    // A floor receipt names corrected weights; the reader refuses this one,
    // whose provenance is the math engine's.
    assert!(Drawn::from_plain(&d.to_plain()).is_err());
}

#[test]
fn an_unscored_comment_draws_at_one_and_is_counted() {
    let scored: BTreeMap<CommentId, f64> = [(id(1), 3.0)].into_iter().collect();
    let unscored: BTreeSet<CommentId> = [id(2)].into_iter().collect();
    let none = BTreeSet::new();
    let parts = FloorParts::new(
        FloorRule::Floor1(params(0.0)),
        None,
        &none,
        &scored,
        |w| *w,
        &unscored,
    );
    let c = Candidates::new(vec![id(1), id(2)]).unwrap();
    assert_eq!(parts.resolve(&c).unwrap(), (vec![3.0, 1.0], 1));
}

#[test]
fn exclusion_comes_before_scoring_and_an_unknown_comment_needs_a_baseline() {
    let scored: BTreeMap<CommentId, f64> = [(id(1), 1.0), (id(3), 2.0)].into_iter().collect();
    let meta: BTreeSet<CommentId> = [id(3)].into_iter().collect();
    let excluded: BTreeSet<CommentId> = [id(4)].into_iter().collect();
    let none = BTreeSet::new();
    let parts = FloorParts::new(
        FloorRule::Floor1(params(0.1)),
        Some(&meta),
        &excluded,
        &scored,
        |w| *w,
        &none,
    );
    let resolve = |ids: Vec<CommentId>| parts.resolve(&Candidates::new(ids).unwrap());
    assert_eq!(
        resolve(vec![id(1), id(3)]),
        Err(DrawRefusal::ExcludedCandidate(id(3)))
    );
    assert_eq!(
        resolve(vec![id(1), id(4)]),
        Err(DrawRefusal::ExcludedCandidate(id(4)))
    );
    assert_eq!(
        resolve(vec![id(1), id(5)]),
        Err(DrawRefusal::NeedsBaseline(id(5)))
    );
}
