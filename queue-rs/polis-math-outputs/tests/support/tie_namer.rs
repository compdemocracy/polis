//! The tie namer: tells whether a difference between this crate's k-means
//! assignment and a recording of the Python engine is exactly a last-bit tie
//! between two cluster centres, or anything else.
//!
//! The crate computes every two-element dot product unfused: each product
//! rounded, then the add (`src/kmeans.rs`, `dot2`). The Python engine computes
//! the same dot products through BLAS, which on some machines fuses the second
//! product into the add (one rounding). The assignment distance is
//! `sqrt((|row|^2 + |centre|^2) - 2 (row . centre))` with a negative square
//! floored to 0.0, and in a cancellation that floor can turn a last-bit
//! difference into an exact 0.0. So a row whose two nearest centres are that
//! close can go to a different centre in the two arithmetics.
//!
//! The fused form here (`f64::mul_add`) is in this test support only. The
//! library never contains it, and its source scan refuses it.
//!
//! A difference is named a tie only when all of these hold: the unfused
//! replay gives this crate's choice; the fused replay gives the recording's
//! choice; and the two centres' unfused distances differ by no more than the
//! fused-versus-unfused difference of either distance. Anything else is not a
//! tie, and a test that meets it fails.

use std::fmt;

use polis_pca_kmeans::kmeans::{ClusterId, Point, clojure_hash_map_key_order};

/// How a two-element dot product is rounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arithmetic {
    /// Each product rounded, then the add: the library's order.
    Unfused,
    /// The first product rounded, the second fused into the add.
    Fused,
}

/// The crate's clippy configuration refuses `f64::mul_add` everywhere; this
/// test helper is the one place it is allowed, because naming the fused
/// arithmetic is its whole purpose.
#[allow(clippy::disallowed_methods)]
pub fn dot2(a: &Point, b: &Point, arithmetic: Arithmetic) -> f64 {
    let p0 = a[0] * b[0];
    match arithmetic {
        Arithmetic::Unfused => p0 + a[1] * b[1],
        Arithmetic::Fused => a[1].mul_add(b[1], p0),
    }
}

/// The assignment distance in the given arithmetic.
pub fn distance(a: &Point, b: &Point, arithmetic: Arithmetic) -> f64 {
    let d2 = (dot2(a, a, arithmetic) + dot2(b, b, arithmetic)) - 2.0 * dot2(a, b, arithmetic);
    let d2 = if d2 < 0.0 { 0.0 } else { d2 };
    d2.sqrt()
}

/// The order the centres are scanned in: list order up to 8, above that the
/// order of the ids in a Clojure hash map. Indices into `ids`.
pub fn scan_order(ids: &[ClusterId]) -> Vec<usize> {
    if ids.len() <= 8 {
        return (0..ids.len()).collect();
    }
    clojure_hash_map_key_order(ids)
        .into_iter()
        .map(|id| ids.iter().position(|x| *x == id).unwrap())
        .collect()
}

/// The centre a row joins: the nearest, a tie going to the later centre in
/// the scan order, a NaN distance never winning.
pub fn nearest(row: &Point, centres: &[(ClusterId, Point)], arithmetic: Arithmetic) -> ClusterId {
    let ids: Vec<ClusterId> = centres.iter().map(|c| c.0).collect();
    let scan = scan_order(&ids);
    let mut best = scan[0];
    let mut best_d = distance(row, &centres[best].1, arithmetic);
    for &j in &scan[1..] {
        let d = distance(row, &centres[j].1, arithmetic);
        if d <= best_d {
            best_d = d;
            best = j;
        }
    }
    centres[best].0
}

/// One candidate centre and the row's distance to it in both arithmetics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub id: ClusterId,
    pub centre: Point,
    pub unfused: f64,
    pub fused: f64,
}

impl Candidate {
    fn of(row: &Point, id: ClusterId, centre: Point) -> Self {
        Candidate {
            id,
            centre,
            unfused: distance(row, &centre, Arithmetic::Unfused),
            fused: distance(row, &centre, Arithmetic::Fused),
        }
    }
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "centre {} ({:e}, {:e}; bits {:#018x}, {:#018x}): unfused {:e} (bits {:#018x}), fused {:e} (bits {:#018x})",
            self.id,
            self.centre[0],
            self.centre[1],
            self.centre[0].to_bits(),
            self.centre[1].to_bits(),
            self.unfused,
            self.unfused.to_bits(),
            self.fused,
            self.fused.to_bits()
        )
    }
}

/// What a difference is.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// The unfused replay gives the recorded choice: no difference.
    Agrees,
    /// A last-bit tie: the fused replay gives the recording's choice, and the
    /// two distances differ by no more than the arithmetics do.
    Tie {
        unfused_choice: Candidate,
        recorded_choice: Candidate,
    },
    /// Anything else: a defect to find, never accepted.
    NotATie {
        reason: String,
        unfused_choice: Candidate,
        recorded_choice: Candidate,
    },
}

impl Verdict {
    pub fn is_tie(&self) -> bool {
        matches!(self, Verdict::Tie { .. })
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::Agrees => write!(f, "agrees"),
            Verdict::Tie {
                unfused_choice,
                recorded_choice,
            } => write!(
                f,
                "tie tipped by the fused-versus-unfused low bit: unfused takes {unfused_choice}; the recording takes {recorded_choice}"
            ),
            Verdict::NotATie {
                reason,
                unfused_choice,
                recorded_choice,
            } => write!(
                f,
                "NOT a tie ({reason}): unfused takes {unfused_choice}; the recording takes {recorded_choice}"
            ),
        }
    }
}

/// Names the difference, if any, between the unfused assignment of `row`
/// over `centres` (in the clustering's order) and `recorded`, the centre a
/// recording gave it.
pub fn name(row: &Point, centres: &[(ClusterId, Point)], recorded: ClusterId) -> Verdict {
    let unfused = nearest(row, centres, Arithmetic::Unfused);
    if unfused == recorded {
        return Verdict::Agrees;
    }
    let centre_of = |id: ClusterId| centres.iter().find(|c| c.0 == id).map(|c| c.1);
    let unfused_choice = Candidate::of(row, unfused, centre_of(unfused).unwrap());
    let Some(recorded_centre) = centre_of(recorded) else {
        return Verdict::NotATie {
            reason: format!("the recorded centre {recorded} is not among the centres"),
            unfused_choice,
            recorded_choice: Candidate {
                id: recorded,
                centre: [f64::NAN, f64::NAN],
                unfused: f64::NAN,
                fused: f64::NAN,
            },
        };
    };
    let recorded_choice = Candidate::of(row, recorded, recorded_centre);
    let fused = nearest(row, centres, Arithmetic::Fused);
    if fused != recorded {
        return Verdict::NotATie {
            reason: format!("the fused replay takes centre {fused}, not the recording's"),
            unfused_choice,
            recorded_choice,
        };
    }
    let gap = (unfused_choice.unfused - recorded_choice.unfused).abs();
    let arithmetic_gap = (unfused_choice.fused - unfused_choice.unfused)
        .abs()
        .max((recorded_choice.fused - recorded_choice.unfused).abs());
    if gap <= arithmetic_gap {
        Verdict::Tie {
            unfused_choice,
            recorded_choice,
        }
    } else {
        Verdict::NotATie {
            reason: format!(
                "the distances differ by {gap:e}, more than the arithmetics' {arithmetic_gap:e}"
            ),
            unfused_choice,
            recorded_choice,
        }
    }
}
