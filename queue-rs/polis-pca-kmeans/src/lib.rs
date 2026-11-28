//! The main math's vote matrix, and (to come) its PCA and k-means, as a pure
//! library: every result is a function of the arguments alone, computed in
//! one fixed order of arithmetic, so the same inputs give the same bits on
//! every machine.
//!
//! No database, no async runtime, no network, no files, no clock, no
//! threads, no randomness from the operating system. Votes enter as the
//! typed choice of `polis_contracts::votes::VoteChoice`; the one conversion
//! into the matrix's number is `VoteChoice::semantic_value` in that crate.
//!
//! Nothing calls this crate yet.

pub mod fold;
pub mod kmeans;
pub mod order;
pub mod pca;
pub mod silhouette;
pub mod smoother;

pub use fold::{Matrix, Order, Vote, fold};
pub use polis_contracts::votes::VoteChoice;

/// A participant's number in one conversation (`participants.pid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pid(pub i32);

/// A comment's number in one conversation (`comments.tid`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tid(pub i32);
