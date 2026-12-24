//! The PCA (the rating matrix's columns, the centre, the components and the
//! participants' projections) on the parity harness: polis-pca-kmeans' fold,
//! PCA and projections over every short case, against the Python engine's
//! recording of each (`tests/fixtures/pca/`), judged by the rule table of
//! the math's parity map for these fields in replay: the columns and the
//! row order exact; the centre, the components and the projections within
//! `Tolerance::REPLAY` (`1e-6 + 1e-4 * max(|rust|, |python|)`). A
//! component of the other sign is far outside it, so the sign is judged
//! exactly. See `three_outputs/mod.rs` for the cases and the chain.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod three_outputs;

use polis_math_parity::rule::{Rule, RuleTable, Tolerance};
use three_outputs::{Named, every_case_by_the_rule_table, pca_value};

fn rules() -> RuleTable {
    let float = Rule::Float(Tolerance::REPLAY);
    RuleTable::new("pca", Rule::Exact)
        .unwrap()
        .with("/center/*", float.clone())
        .unwrap()
        .with("/comps/*/*", float.clone())
        .unwrap()
        .with("/proj/*/*", float)
        .unwrap()
}

/// The differences named on the generated hard shapes, each brought back,
/// none loosened.
const NAMED: &[Named] = &[Named {
    case: "generated-zero-votes",
    why: "no vote: the PCA function gives the empty result, a centre of one \
          zero and two components of one zero each, where the engine holds no \
          PCA at all (its document then writes the centre [] and the \
          components [[0.0], [0.0]], the empty contract); whoever writes the \
          document writes the contract's values there, not the function's",
    at: &[(0, "/center"), (0, "/comps")],
}];

#[test]
fn every_short_case_agrees_with_python_by_the_rule_table() {
    every_case_by_the_rule_table("pca", &rules(), pca_value, NAMED);
}
