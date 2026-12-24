//! The comment priorities: the weight each comment is given in the
//! next-comment draw (the document's `comment-priorities`), exactly as the
//! Python engine computes them (`delphi/polismath/conversation/conversation.py`:
//! `Conversation._compute_comment_priorities`, and its formula
//! `priority_metric` / `importance_metric`).
//!
//! - **The previous update's counts.** A comment's agree (A), disagree (D)
//!   and seen (S, a pass included) counts are summed over the groups of the
//!   *previous* update's group votes: the copy the priorities read
//!   ([`Tallies::priority_group_votes`]), held from the last update whose
//!   priorities were computed. A chain's first update has none: every
//!   comment's counts are then 0, and it still gets a priority. A comment the
//!   previous groups do not count (a new comment) has 0, 0, 0. The passes are
//!   `P = S - (A + D)`.
//! - **This update's extremity** ([`CommentGeometry::extremity`], from this
//!   update's PCA), one per column of this update's matrix, in column order.
//! - **The formula**, operation for operation in Python's order:
//!   `p = (P + 1) / (S + 2)`, `a = (A + 1) / (S + 2)`,
//!   `importance = (1 - p) * (E + 1) * a`,
//!   `inner = importance * (1 + 8 * 2 ** (-S / 5))`, the priority `inner ** 2`;
//!   a meta comment's priority is `7 ** 2 = 49`. Both powers are the C
//!   library's `pow`, called as Python's `**` calls it (see [`py_pow`]), so
//!   neither is rewritten by the compiler into `exp2` or a multiplication.
//! - **Every column gets one**, a moderated-out comment included (the
//!   engine's matrix keeps the column).
//! - **Fail closed.** No priority at all (Python's `{}`) when the matrix has
//!   no row or no column, or when the extremity is not one per column (a PCA
//!   of another column set). Python then also keeps the group votes it held,
//!   so the next update's "previous" is still the older copy
//!   ([`CommentPriorities::keeps_this_update_s_group_votes`]).
//! - **Omitted when empty**: the document carries `comment-priorities` only
//!   when there is at least one ([`CommentPriorities::written`]).
//!
//! Pure: no database, no clock, no randomness; nothing calls it yet.

use std::collections::{BTreeMap, BTreeSet};
use std::hint::black_box;

use crate::comment_geometry::CommentGeometry;
use crate::tallies::{GroupVotes, Tallies};
use polis_pca_kmeans::Tid;
use polis_pca_kmeans::fold::Matrix;
use polis_pca_kmeans::repness::GroupId;

/// The engine's `META_PRIORITY`: a meta comment's value before the square
/// (an integer there, so its square is the integer 49).
pub const META_PRIORITY: i32 = 7;

/// Why no priority was computed (Python's `{}`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skipped {
    /// The matrix has no row or no column (the engine's `rating_mat.empty`).
    EmptyMatrix,
    /// The extremity is not one per column: the PCA was of another column
    /// set (the engine logs it and skips the update's priorities).
    ExtremityLength { extremity: usize, columns: usize },
}

/// One update's comment priorities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommentPriorities {
    /// Every column's priority, or none when [`Self::skipped`] says why.
    pub values: BTreeMap<Tid, f64>,
    pub skipped: Option<Skipped>,
}

impl CommentPriorities {
    /// What the document writes as `comment-priorities`: nothing when there
    /// is no priority (the engine leaves the key out).
    pub fn written(&self) -> Option<&BTreeMap<Tid, f64>> {
        (!self.values.is_empty()).then_some(&self.values)
    }

    /// Whether this update's priorities' copy of the group votes becomes the
    /// next update's previous counts. The engine stores it only when it
    /// computed the priorities; when it skipped them it keeps the copy it
    /// already held.
    pub fn keeps_this_update_s_group_votes(&self) -> bool {
        self.skipped.is_none()
    }
}

/// Python's `x ** y` on two floats, for the finite, non-negative `x` the
/// formula gives it: the C library's `pow(x, y)`, as CPython's `float_pow`
/// calls it. The arguments go through `black_box` so that the compiler sees
/// no constant: without it the optimizer may turn `pow(2.0, y)` into
/// `exp2(y)` and `pow(x, 2.0)` into `x * x`, which the C library's `pow`
/// need not equal in the last bit. (CPython answers `x ** 0`, `1 ** y` and
/// a zero, infinite or NaN `x` before calling `pow`, with the values `pow`
/// gives them too; it negates for a negative `x`, which the formula never
/// gives; and it raises OverflowError where the result overflows, which a
/// square of a value below about 1.3e154 cannot.)
pub fn py_pow(x: f64, y: f64) -> f64 {
    black_box(x).powf(black_box(y))
}

/// The engine's `priority_metric(is_meta, A, P, S, E)` for one comment:
/// `agree`, `passed` (`S - (A + D)`, as the engine computes it) and `seen`
/// summed over the previous groups, `extremity` this update's.
///
/// The counts are integers in Python, so `(P + 1) / (S + 2)` is one
/// correctly rounded division of two exact integers; here each sum is exact
/// in `i128` and converts exactly to `f64` below 2^53, so the division is
/// the same. `-S / 5` likewise (and `-0` is the integer 0 there, `+0.0`
/// here).
pub fn priority_metric(
    is_meta: bool,
    agree: i128,
    passed: i128,
    seen: i128,
    extremity: f64,
) -> f64 {
    if is_meta {
        // `7 ** 2` in integers, then `float()`: exactly 49.0.
        return f64::from(META_PRIORITY * META_PRIORITY);
    }
    let p = (passed + 1) as f64 / (seen + 2) as f64;
    let a = (agree + 1) as f64 / (seen + 2) as f64;
    let importance = (1.0 - p) * (extremity + 1.0) * a;
    let decay = 1.0 + 8.0 * py_pow(2.0, (-seen) as f64 / 5.0);
    py_pow(importance * decay, 2.0)
}

/// A comment's `(A, D, S)` summed over the groups (0, 0, 0 where a group
/// does not count it), exact.
fn summed(previous: &BTreeMap<GroupId, GroupVotes>, tid: Tid) -> (i128, i128, i128) {
    let mut sums = (0i128, 0i128, 0i128);
    for group in previous.values() {
        if let Some(ads) = group.votes.get(&tid) {
            sums.0 += i128::from(ads.agree);
            sums.1 += i128::from(ads.disagree);
            sums.2 += i128::from(ads.seen);
        }
    }
    sums
}

/// The comment priorities of one update: from the previous update's tallies
/// (`None` on a chain's first update; its priorities' copy of the group
/// votes is read), this update's comment geometry, the meta comments and
/// this update's (moderated) matrix, for its column order and whether it is
/// empty.
pub fn comment_priorities(
    previous: Option<&Tallies>,
    geometry: &CommentGeometry,
    meta: &BTreeSet<Tid>,
    matrix: &Matrix,
) -> CommentPriorities {
    comment_priorities_of(
        previous.map(|t| &t.priority_group_votes),
        &geometry.extremity,
        meta,
        matrix.cols(),
        matrix.n_rows(),
    )
}

/// [`comment_priorities`] from the previous group votes themselves, the
/// extremity in column order, the column order and the number of rows.
pub fn comment_priorities_of(
    previous: Option<&BTreeMap<GroupId, GroupVotes>>,
    extremity: &[f64],
    meta: &BTreeSet<Tid>,
    cols: &[Tid],
    n_rows: usize,
) -> CommentPriorities {
    if n_rows == 0 || cols.is_empty() {
        return CommentPriorities {
            values: BTreeMap::new(),
            skipped: Some(Skipped::EmptyMatrix),
        };
    }
    if extremity.len() != cols.len() {
        return CommentPriorities {
            values: BTreeMap::new(),
            skipped: Some(Skipped::ExtremityLength {
                extremity: extremity.len(),
                columns: cols.len(),
            }),
        };
    }
    let none = BTreeMap::new();
    let previous = previous.unwrap_or(&none);
    let values = cols
        .iter()
        .zip(extremity)
        .map(|(tid, e)| {
            let (a, d, s) = summed(previous, *tid);
            (
                *tid,
                priority_metric(meta.contains(tid), a, s - (a + d), s, *e),
            )
        })
        .collect();
    CommentPriorities {
        values,
        skipped: None,
    }
}

#[cfg(test)]
mod tests;
