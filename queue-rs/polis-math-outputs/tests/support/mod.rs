//! Test support shared by the recorded-witness tests: the tie namer and the
//! chain runner. Each test file uses part of it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod fixtures;
pub mod recorded;
pub mod sha256;
pub mod tie_namer;

/// Whether a participant's correlation (`participant_info`'s
/// `group_correlations`, and no other field) is the engine's within the
/// rounding of its one dot product
/// (`polis_math_outputs::participant_info::DOT_PRODUCT_ROUNDOFF`, which says
/// where the bound comes from). The engine's BLAS kernel fuses and orders
/// that product as its platform does; the crate adds it in one written
/// order, so the two can differ in their last bits and are not compared by
/// them.
pub fn correlation_within_roundoff(rust: f64, python: f64) -> bool {
    polis_math_outputs::participant_info::correlation_within_roundoff(rust, python)
}
