//! The math outputs beyond the three math steps, over polis-pca-kmeans'
//! vote matrix, PCA, k-means and representativeness: what the Python engine
//! writes into its document beyond those steps, and the parts of an update
//! read from the conversation's rows.
//!
//! - [`tallies`]: the group votes, votes-base and user vote counts, counted on
//!   the matrix before moderation ([`raw`]).
//! - [`priorities`]: the comment priorities.
//! - [`companions`]: the participants' stats and the base-cluster map.
//! - [`comment_geometry`]: the comments' projections and extremities.
//! - [`document`]: the stored document, written and read back.
//! - [`moderation`]: the moderation state from the comment rows.
//! - [`atoms`]: the capture from the atoms, the document fields that name an
//!   update, from rows of `votes` and `comments`.
//! - [`vote_stats`]: the vote counts the engine stores as `vote_stats`.
//! - [`projection`]: the participants' projections as the engine stores
//!   them (`proj`).
//! - [`participant_info`]: each participant's counts and its correlation
//!   with each group's mean vote (`participant_info`).
//!
//! Every function is pure, as in polis-pca-kmeans: no database, no async
//! runtime, no network, no files, no clock, no threads. polis-queue-adapter
//! names this crate as a dependency and calls nothing of it yet
//! (`make check-polis-math-outputs` holds which packages depend on it). The
//! `math-chain-outputs` binary is polis-pca-kmeans' `math-chain` with these
//! outputs as further outputs.
//!
//! Votes enter through polis-pca-kmeans' typed `VoteChoice` and its storage
//! convention (`polis_pca_kmeans::votes`); nothing here writes a sign.

pub mod atoms;
pub mod comment_geometry;
pub mod companions;
pub mod document;
pub mod moderation;
pub mod participant_info;
pub mod priorities;
pub mod projection;
pub mod raw;
pub mod tallies;
pub mod vote_stats;

#[cfg(test)]
mod test_fixtures;
