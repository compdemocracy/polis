//! The vote counts the Python engine stores as `vote_stats`
//! (`delphi/polismath/conversation/conversation.py`, `_compute_vote_stats`):
//! over the whole matrix, per comment and per participant, the number of
//! votes, agrees and disagrees, and an agree ratio; over the whole matrix
//! also a count the engine names `n_pass`.
//!
//! - **On the matrix before moderation** ([`RawMatrix`], the engine's
//!   `raw_rating_mat` restricted to the moderated matrix's rows, which are
//!   the same rows: participants are never removed), so a moderated-out
//!   comment reports the votes cast on it.
//! - **A cell** is a vote when it holds one (agree, disagree or pass), an
//!   agree when it is the typed choice's agree value, a disagree when it is
//!   the disagree value; no vote (NaN) is none of them. The engine tests
//!   `abs(v - 1) < 0.001` and `abs(v + 1) < 0.001`; on a matrix the fold
//!   made, whose cells are only the three choices and NaN, the two rules count
//!   the same cells. The values come from `VoteChoice::semantic_value`; this
//!   module states no sign.
//! - **`n_pass` counts the cells with no vote**, not the passes: the engine's
//!   `int(np.sum(~non_null_mask))`. A matrix of two participants and two
//!   comments with one agree, one pass and two empty cells has `n_votes` 2
//!   and `n_pass` 2. Reproduced as the engine computes it; the per-comment
//!   and per-participant entries carry no `n_pass`.
//! - **`agree_ratio`** is `n_agree / max(n_votes, 1)`, one IEEE division of
//!   two exact integers, as NumPy divides two `int64` arrays: the same bits.
//! - **Order.** The comments in the matrix's column order, the participants
//!   in its row order (the engine iterates `clean_mat.columns` and
//!   `clean_mat.index`); the keys are the ids written as text, as the
//!   engine's encoder writes an `int` key.
//! - **Before any update** the engine holds `{}`: it computes the counts in
//!   `update_votes` and `update_moderation`, and nowhere else, so a
//!   conversation that has had neither (no vote, no moderation poll) writes
//!   an empty object. [`VoteStats::to_json`] writes the counts; whether they
//!   were computed is the document writer's to decide
//!   (`crate::document`).
//!
//! Pure: no database, no clock, no randomness; integer counts and one
//! division per entry.

use crate::document::{Json, Object};
use crate::raw::RawMatrix;
use polis_pca_kmeans::{Pid, Tid, VoteChoice};

/// One comment's or one participant's counts.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    /// Cells with a vote (agree, disagree or pass).
    pub n_votes: u64,
    pub n_agree: u64,
    pub n_disagree: u64,
    /// `n_agree / max(n_votes, 1)`.
    pub agree_ratio: f64,
}

impl Counts {
    fn of(n_votes: u64, n_agree: u64, n_disagree: u64) -> Self {
        Self {
            n_votes,
            n_agree,
            n_disagree,
            agree_ratio: ratio(n_agree, n_votes),
        }
    }
}

/// The engine's `vote_stats`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoteStats {
    /// Cells with a vote, over the whole matrix.
    pub n_votes: u64,
    pub n_agree: u64,
    pub n_disagree: u64,
    /// The engine's `n_pass`: the cells with **no** vote (see the module's
    /// notes), not the passes.
    pub n_pass: u64,
    /// Per comment, in the matrix's column order.
    pub comment_stats: Vec<(Tid, Counts)>,
    /// Per participant, in the matrix's row order.
    pub participant_stats: Vec<(Pid, Counts)>,
}

/// `n / max(d, 1)` as NumPy divides two `int64` arrays: both to float64
/// (exact below 2^53), one IEEE division.
fn ratio(n: u64, d: u64) -> f64 {
    n as f64 / d.max(1) as f64
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cell {
    Agree,
    Disagree,
    /// A vote that is neither: a pass.
    Other,
    Missing,
}

fn classify(v: f64) -> Cell {
    if v.is_nan() {
        Cell::Missing
    } else if v == VoteChoice::Agree.semantic_value() {
        Cell::Agree
    } else if v == VoteChoice::Disagree.semantic_value() {
        Cell::Disagree
    } else {
        Cell::Other
    }
}

#[derive(Clone, Copy, Default)]
struct Tally {
    votes: u64,
    agree: u64,
    disagree: u64,
}

impl Tally {
    fn add(&mut self, cell: Cell) {
        match cell {
            Cell::Agree => {
                self.votes += 1;
                self.agree += 1;
            }
            Cell::Disagree => {
                self.votes += 1;
                self.disagree += 1;
            }
            Cell::Other => self.votes += 1,
            Cell::Missing => {}
        }
    }

    fn counts(self) -> Counts {
        Counts::of(self.votes, self.agree, self.disagree)
    }
}

/// The counts of `raw`, as `_compute_vote_stats` makes them.
pub fn vote_stats(raw: &RawMatrix) -> VoteStats {
    let m = raw.matrix();
    let (rows, cols) = (m.rows(), m.cols());
    let mut by_comment = vec![Tally::default(); cols.len()];
    let mut by_participant = vec![Tally::default(); rows.len()];
    let mut all = Tally::default();
    let mut missing: u64 = 0;
    for (r, row) in m.values().chunks_exact(cols.len().max(1)).enumerate() {
        for (c, v) in row.iter().enumerate() {
            let cell = classify(*v);
            if cell == Cell::Missing {
                missing += 1;
            }
            all.add(cell);
            if let Some(t) = by_comment.get_mut(c) {
                t.add(cell);
            }
            if let Some(t) = by_participant.get_mut(r) {
                t.add(cell);
            }
        }
    }
    VoteStats {
        n_votes: all.votes,
        n_agree: all.agree,
        n_disagree: all.disagree,
        n_pass: missing,
        comment_stats: cols
            .iter()
            .copied()
            .zip(by_comment.into_iter().map(Tally::counts))
            .collect(),
        participant_stats: rows
            .iter()
            .copied()
            .zip(by_participant.into_iter().map(Tally::counts))
            .collect(),
    }
}

fn count(n: u64) -> Json {
    // A count of cells of an in-memory matrix is far inside i64.
    Json::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

fn counts_json(c: &Counts) -> Json {
    let mut o = Object::new();
    o.set("n_votes", count(c.n_votes));
    o.set("n_agree", count(c.n_agree));
    o.set("n_disagree", count(c.n_disagree));
    o.set("agree_ratio", Json::Float(c.agree_ratio));
    Json::Object(o)
}

impl VoteStats {
    /// The value the engine stores, its keys in the engine's order.
    pub fn to_json(&self) -> Json {
        let mut o = Object::new();
        o.set("n_votes", count(self.n_votes));
        o.set("n_agree", count(self.n_agree));
        o.set("n_disagree", count(self.n_disagree));
        o.set("n_pass", count(self.n_pass));
        let mut comments = Object::new();
        for (tid, c) in &self.comment_stats {
            comments.set(&tid.0.to_string(), counts_json(c));
        }
        o.set("comment_stats", Json::Object(comments));
        let mut participants = Object::new();
        for (pid, c) in &self.participant_stats {
            participants.set(&pid.0.to_string(), counts_json(c));
        }
        o.set("participant_stats", Json::Object(participants));
        Json::Object(o)
    }
}

#[cfg(test)]
mod tests;
