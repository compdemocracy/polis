//! What polis-contracts' vote module (`queue-rs/polis-contracts/src/votes.rs`)
//! holds against the server's vote-declaration fixtures, run on the module as
//! this crate reaches it (`polis_math_parity::votes`, polis-pca-kmeans'
//! copy of the module, re-exported), over checksummed copies of those fixtures
//! read at run time (`tests/fixtures/vote-declaration/`; `tests/copies.rs`
//! holds each copy to its original).
//!
//! Why here: that module's own unit tests read the three fixtures by
//! `include_str!` from outside this crate; they run where the module is its
//! own crate or compiled in by path with tests on (polis-contracts, polis-api,
//! polis-pca-kmeans); the two below are their fixture comparisons, kept for
//! the module as this crate reaches it. The sign arithmetic itself is not
//! restated here: it is in those tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use polis_math_parity::votes::{
    EXPORT_DECLARATION, EXPORT_FORMAT_JSON, SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE,
    WIRE_DECLARATION, declaration,
};
use support::fixtures::text;

#[test]
fn the_server_import_fixtures_open_with_the_module_s_declarations() {
    let declared = text("vote-declaration/import-declared.csv");
    assert_eq!(declared.lines().next(), Some(EXPORT_DECLARATION));
    let other = text("vote-declaration/import-mismatch-sign.csv");
    assert_eq!(other.lines().next(), Some(WIRE_DECLARATION));
    assert_eq!(declaration(SOURCE_AGREE_EXPORT), Some(EXPORT_DECLARATION));
    assert_eq!(declaration(SOURCE_AGREE_WIRE), Some(WIRE_DECLARATION));
}

#[test]
fn the_export_sidecar_is_the_server_s_format_fixture() {
    assert_eq!(EXPORT_FORMAT_JSON, text("vote-declaration/format.json"));
}
