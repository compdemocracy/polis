//! The vote matrix before moderation ([`RawMatrix`], [`fold_raw`]): the
//! tallies count on it. Moved here from polis-pca-kmeans' `fold` module; the
//! math worker does not use it.

use std::collections::BTreeSet;

use polis_pca_kmeans::Tid;
use polis_pca_kmeans::fold::{Matrix, Order, Vote, fold};

/// The vote matrix before moderation: the fold's rows, columns and cells with
/// no column zeroed. The Python engine keeps this matrix beside the moderated
/// one (`raw_rating_mat` beside `rating_mat`) and counts the tallies on it
/// (group votes, votes-base, user vote counts), so a moderated-out comment
/// reports the votes actually cast on it.
///
/// It is its own type so that the wrong matrix cannot be passed by mistake:
/// the moderated matrix holds 0.0 (a pass) in every row of a moderated-out
/// column, voted or not, and a tally of it would count passes nobody cast.
/// Only [`fold_raw`] makes one, and [`RawMatrix::moderated`] gives the
/// moderated matrix from it in the same order.
#[derive(Clone, Debug)]
pub struct RawMatrix {
    /// The fold with no column zeroed.
    matrix: Matrix,
    /// The fold's inputs, kept so that [`RawMatrix::moderated`] is the fold
    /// itself of the same order, votes and set (polis-pca-kmeans' `Matrix`
    /// has no public way to change a cell).
    previous: Order,
    votes: Vec<Vote>,
}

/// Two are equal when their matrices are (the fold's inputs are not compared).
impl PartialEq for RawMatrix {
    fn eq(&self, other: &Self) -> bool {
        self.matrix == other.matrix
    }
}

impl RawMatrix {
    /// The matrix, every cell as voted (NaN for no vote).
    pub fn matrix(&self) -> &Matrix {
        &self.matrix
    }

    /// The row and column order, to hand to the next fold.
    pub fn order(&self) -> &Order {
        self.matrix.order()
    }

    /// The moderated matrix the PCA, k-means and representativeness read:
    /// this one with every column in `moderated_out` set to 0.0: [`fold`]
    /// of the same order, votes and set.
    pub fn moderated(&self, moderated_out: &BTreeSet<Tid>) -> Matrix {
        fold(&self.previous, &self.votes, moderated_out)
    }
}

/// [`fold`] with no column zeroed: the matrix before moderation, in the order
/// `fold` would give for the same `previous` and `votes`.
pub fn fold_raw(previous: &Order, votes: &[Vote]) -> RawMatrix {
    RawMatrix {
        matrix: fold(previous, votes, &BTreeSet::new()),
        previous: previous.clone(),
        votes: votes.to_vec(),
    }
}
