//! The fold: a conversation's votes and its moderated-out comments into the
//! vote matrix the PCA and k-means read, exactly as the Python engine builds
//! it (`delphi/polismath/conversation/conversation.py`, `update_votes` and
//! `_apply_moderation`).
//!
//! - **Order is carried.** The rows (participants) and columns (comments) of
//!   the matrix before keep their places; the fold takes that order as an
//!   input (`Order::default()` for a first fold) and returns the new one. A
//!   participant or comment that is new appends after them: rows in the order
//!   of the participant's first vote in the input, columns in the order of the
//!   comment's first vote in the input. Nothing is ever removed or reordered.
//!   Python: `all_rows = list(existing_rows) + new_rows_ordered` and
//!   `all_cols.extend(... tid_arrival_order ...)`.
//! - **The latest vote wins.** For each participant and comment the vote with
//!   the greatest `created` wins; votes with equal `created` are resolved by
//!   input order, the later one winning. Python: a stable sort by `created`,
//!   then `drop_duplicates(keep='last')`.
//! - **Missing is NaN.** A participant who has not voted on a comment has NaN
//!   there; a pass is 0.0.
//! - **Agree is +1.0 inside the matrix**, disagree -1.0, through
//!   `VoteChoice::semantic_value` in `polis-contracts`, the one place that
//!   states it. This crate holds no sign of its own.
//! - **Moderated-out comments are zeroed, not removed.** Their column stays,
//!   with 0.0 in every row, including rows with no vote there.
//!
//! The input is the whole snapshot of the conversation's votes, in the order
//! the reader fixed (the caller's, not this function's). Because every vote
//! is folded again, a vote can never be lost between two folds.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use crate::{Pid, Tid, VoteChoice};

/// One vote, already decoded from storage into the typed choice.
///
/// The type cannot hold anything but agree, disagree or pass. A stored vote
/// outside those three (the column has no check, so 2 or -2 can exist) must
/// be refused by whoever reads storage, failing the whole read with the
/// count of such rows, never skipped: skipping one can drop a participant's
/// only vote, and with it their row, which moves every later row and so
/// every result after it. (The Python engine reads such a value by its sign,
/// so stored 2 counts there as a disagree.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vote {
    pub pid: Pid,
    pub tid: Tid,
    pub choice: VoteChoice,
    /// `votes.created`, milliseconds since the epoch.
    pub created: i64,
}

/// The matrix's row and column order: what one fold hands the next.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Order {
    /// Participants, one per row, in row order.
    pub rows: Vec<Pid>,
    /// Comments, one per column, in column order.
    pub cols: Vec<Tid>,
}

/// The vote matrix: float64, row-major, NaN where there is no vote.
#[derive(Clone, Debug, PartialEq)]
pub struct Matrix {
    order: Order,
    values: Vec<f64>,
}

impl Matrix {
    /// The row and column order, to hand to the next fold.
    pub fn order(&self) -> &Order {
        &self.order
    }

    pub fn into_order(self) -> Order {
        self.order
    }

    pub fn rows(&self) -> &[Pid] {
        &self.order.rows
    }

    pub fn cols(&self) -> &[Tid] {
        &self.order.cols
    }

    pub fn n_rows(&self) -> usize {
        self.order.rows.len()
    }

    pub fn n_cols(&self) -> usize {
        self.order.cols.len()
    }

    /// The cell at `row`, `col`; None outside the matrix.
    pub fn get(&self, row: usize, col: usize) -> Option<f64> {
        if row >= self.n_rows() || col >= self.n_cols() {
            return None;
        }
        self.values.get(row * self.n_cols() + col).copied()
    }

    /// One row, a slice of `n_cols` values; None outside the matrix.
    pub fn row(&self, row: usize) -> Option<&[f64]> {
        if row >= self.n_rows() {
            return None;
        }
        let n = self.n_cols();
        self.values.get(row * n..(row + 1) * n)
    }

    /// Every cell, row after row.
    pub fn values(&self) -> &[f64] {
        &self.values
    }
}

/// Folds `votes` into the matrix, keeping `previous`'s order and appending
/// the participants and comments it does not hold; then sets every column in
/// `moderated_out` to 0.0. A comment id in `moderated_out` with no column is
/// ignored, as in Python.
///
/// A participant or comment of `previous` with no vote in `votes` keeps its
/// row or column (all NaN); `previous` must not name one twice (a repeated
/// entry keeps its first place).
pub fn fold(previous: &Order, votes: &[Vote], moderated_out: &BTreeSet<Tid>) -> Matrix {
    let mut order = Order::default();
    let mut row_of: BTreeMap<Pid, usize> = BTreeMap::new();
    let mut col_of: BTreeMap<Tid, usize> = BTreeMap::new();
    let mut add_row = |pid: Pid, order: &mut Order| {
        if let Entry::Vacant(slot) = row_of.entry(pid) {
            slot.insert(order.rows.len());
            order.rows.push(pid);
        }
    };
    for &pid in &previous.rows {
        add_row(pid, &mut order);
    }
    for vote in votes {
        add_row(vote.pid, &mut order);
    }
    let mut add_col = |tid: Tid, order: &mut Order| {
        if let Entry::Vacant(slot) = col_of.entry(tid) {
            slot.insert(order.cols.len());
            order.cols.push(tid);
        }
    };
    for &tid in &previous.cols {
        add_col(tid, &mut order);
    }
    for vote in votes {
        add_col(vote.tid, &mut order);
    }

    let n_cols = order.cols.len();
    let mut values = vec![f64::NAN; order.rows.len() * n_cols];

    // The latest vote wins: write in order of `created`, keeping input order
    // among equal times (`sort_by_key` is stable), so the last write to a
    // cell is the winner.
    let mut by_time: Vec<&Vote> = votes.iter().collect();
    by_time.sort_by_key(|vote| vote.created);
    for vote in by_time {
        if let (Some(&row), Some(&col)) = (row_of.get(&vote.pid), col_of.get(&vote.tid))
            && let Some(cell) = values.get_mut(row * n_cols + col)
        {
            *cell = vote.choice.semantic_value();
        }
    }

    for tid in moderated_out {
        if let Some(&col) = col_of.get(tid) {
            for row in 0..order.rows.len() {
                if let Some(cell) = values.get_mut(row * n_cols + col) {
                    *cell = 0.0;
                }
            }
        }
    }

    Matrix { order, values }
}

#[cfg(test)]
mod tests;
