//! The main math's vote matrix, its PCA, and its k-means with the silhouette
//! and the k-smoother, as a pure library: every result is a function of the
//! arguments alone, computed in one fixed order of arithmetic, so the same
//! inputs give the same bits on every machine. What one update hands the
//! next (the fold's order, the PCA's components, the k-means state) is an
//! argument and part of the result, never kept here.
//!
//! No database, no async runtime, no network, no files, no clock, no
//! threads, no randomness from the operating system. Votes enter as the
//! typed choice `VoteChoice` of polis-contracts' vote module
//! (`queue-rs/polis-contracts/src/votes.rs`, compiled in here unchanged as
//! `votes`); the one conversion into the matrix's number is
//! `VoteChoice::semantic_value` in that file.
//!
//! What one update hands the next is also kept, by whoever runs the steps,
//! in the stored form of [`state`] (versioned, deterministic bytes, every
//! float exact); a chain's first update starts from the Python engine's
//! stored document through [`seed`], which puts its geometry back on the
//! engine's axis through the one axis function in [`axis`].
//!
//! The math worker of `polis-jobs` (class `math_compute`, off unless
//! switched on) runs the PCA, k-means and representativeness steps with it,
//! one job each, keeping their outputs in these stored forms; the
//! `math-chain` binary is the certification harness's one-update path.

pub mod axis;
pub mod fold;
pub mod kmeans;
pub mod order;
pub mod pca;
pub mod repness;
pub mod seed;
pub mod silhouette;
pub mod smoother;
pub mod state;

/// polis-contracts' vote module, the one place the vote signs are stated,
/// compiled in by path as polis-api does (polis-contracts is a member of the
/// polis-cli workspace, so it cannot be a path dependency here).
#[rustfmt::skip]
#[path = "../../polis-contracts/src/votes.rs"]
pub mod votes;

pub use fold::{Matrix, Order, Vote, fold};
pub use seed::{
    Seed, carried_order_agrees, first_fold_rows, in_conv_lost, row_order_agrees, seed_from_document,
};
pub use state::PcaOutput;
pub use votes::VoteChoice;

/// A participant's number in one conversation (`participants.pid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pid(pub i32);

/// A comment's number in one conversation (`comments.tid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tid(pub i32);

/// The PCA (`pca`), its result (`Pca`) and the participants' projections (`project`).
pub use pca::{Pca, pca, project};
