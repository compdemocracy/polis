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
//! Nothing calls this crate yet.

pub mod fold;
pub mod kmeans;
pub mod order;
pub mod pca;
pub mod repness;
pub mod silhouette;
pub mod smoother;

/// polis-contracts' vote module, the one place the vote signs are stated,
/// compiled in by path as polis-api does (polis-contracts is a member of the
/// polis-cli workspace, so it cannot be a path dependency here).
#[rustfmt::skip]
#[path = "../../polis-contracts/src/votes.rs"]
pub mod votes;

pub use fold::{Matrix, Order, Vote, fold};
pub use votes::VoteChoice;

/// A participant's number in one conversation (`participants.pid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pid(pub i32);

/// A comment's number in one conversation (`comments.tid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tid(pub i32);

/// The PCA (`pca`), its result (`Pca`) and the participants' projections (`project`).
pub use pca::{Pca, pca, project};
