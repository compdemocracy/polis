//! k-means (the in-conversation set, the base clusters, every grouping
//! tried, the silhouettes, the k smoother, the chosen k and groups, with
//! the projections and vote counts they read) on the parity harness:
//! polis-pca-kmeans' chain over every short case, against the Python
//! engine's recording of each (`tests/fixtures/kmeans/`), judged by the
//! rule table of `tests/chain.rs` (the replay witnesses' comparison):
//! every discrete value exact, ids and members included; every projection,
//! centre and silhouette within `Tolerance::REPLAY`
//! (`1e-6 + 1e-4 * max(|rust|, |python|)`). See `three_outputs/mod.rs` for
//! the cases and the chain.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod three_outputs;

use polis_math_parity::rule::{Rule, RuleTable, Tolerance};
use three_outputs::{Named, every_case_by_the_rule_table, kmeans_value};

fn rules() -> RuleTable {
    let float = Rule::Float(Tolerance::REPLAY);
    RuleTable::new("kmeans", Rule::Exact)
        .unwrap()
        .with("/proj/*/*", float.clone())
        .unwrap()
        .with("/base_clusters/*/center/*", float.clone())
        .unwrap()
        .with("/group_clusterings/*/*/center/*", float.clone())
        .unwrap()
        .with("/silhouettes/*", float)
        .unwrap()
}

/// The differences named on the generated hard shapes, each brought back,
/// none loosened.
const NAMED: &[Named] = &[];

#[test]
fn every_short_case_agrees_with_python_by_the_rule_table() {
    every_case_by_the_rule_table("kmeans", &rules(), kmeans_value, NAMED);
}
