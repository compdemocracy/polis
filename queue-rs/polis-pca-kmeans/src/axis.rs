//! The served axis: the one place this crate turns geometry between the
//! engine's axis and the axis the Python engine writes its document in.
//!
//! The engine computes on semantic votes (agree = +1, the matrix the fold
//! makes). The Python engine writes the geometry that comes from means and
//! projections (the PCA centre, the comment projections, the base clusters'
//! `x` and `y` and the group clusters' centres) on the axis of a matrix
//! whose agree is the wire value, and writes the components unchanged
//! (`emit_axis` in `delphi/polismath/utils/vote_convention.py`, called from
//! `Conversation._apply_legacy_blob_shape`); reading its document back it
//! calls `restore_axis`, the same factor. The factor is the wire's agree
//! value times the math's semantic agree, both read from the contracts file
//! (`queue-rs/polis-contracts/src/votes.rs`, compiled in here as
//! [`crate::votes`]); this file states no sign of its own.
//!
//! The factor is plus or minus one, so the two directions are the same
//! multiplication and each is the other's inverse, exactly (negation is
//! exact, the sign of zero included). The components are never put through
//! it: they are covariance directions, written as computed and read as
//! stored, and a flipped start vector would mirror the next update's map.

use crate::kmeans::Point;
use crate::votes::VoteChoice;

/// The served axis's factor: the wire's agree value times the math's
/// semantic agree, as the Python engine's `_axis_factor` makes it.
pub fn axis_factor() -> f64 {
    f64::from(VoteChoice::Agree.wire()) * VoteChoice::Agree.semantic_value()
}

/// A value of the served document (a centre, a base cluster's `x` or `y`,
/// a group centre) back on the engine's axis: Python's `restore_axis`.
pub fn restore_axis(served: f64) -> f64 {
    served * axis_factor()
}

/// An engine value onto the served axis: Python's `emit_axis`. The same
/// factor as [`restore_axis`], so either undoes the other to the bit.
pub fn emit_axis(engine: f64) -> f64 {
    engine * axis_factor()
}

/// [`restore_axis`] on both coordinates of a point.
pub fn restore_point(served: Point) -> Point {
    [restore_axis(served[0]), restore_axis(served[1])]
}

/// [`emit_axis`] on both coordinates of a point.
pub fn emit_point(engine: Point) -> Point {
    [emit_axis(engine[0]), emit_axis(engine[1])]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_and_restore_undo_each_other_to_the_bit() {
        for x in [0.0, -0.0, 1.5, -2.25e-300, f64::MAX, f64::MIN_POSITIVE] {
            assert_eq!(restore_axis(emit_axis(x)).to_bits(), x.to_bits());
            assert_eq!(emit_axis(restore_axis(x)).to_bits(), x.to_bits());
        }
    }

    #[test]
    fn the_served_axis_is_the_wire_agree_times_the_semantic_agree() {
        // An agreed comment's mean on the engine's axis is the semantic agree
        // value; on the served axis it is the wire's agree value.
        let agreed = VoteChoice::Agree.semantic_value();
        assert_eq!(emit_axis(agreed), f64::from(VoteChoice::Agree.wire()));
        assert_eq!(restore_axis(f64::from(VoteChoice::Agree.wire())), agreed);
    }
}
