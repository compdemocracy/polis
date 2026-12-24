//! The two companion documents the Python poller's writer publishes beside
//! the main document, in the same transaction (`math_bidtopid` and
//! `math_ptptstats`), computed as the writer derives them
//! (`delphi/polismath/poller/math_writer.py`: `derive_bidtopid` and
//! `derive_ptptstats`, ports of Clojure's `prep-bidToPid` and
//! `repness/participant-stats`).
//!
//! - **bidToPid**: the members of each base cluster, the clusters in
//!   ascending id (a stable sort, as the engine's `sorted`), each cluster's
//!   members in the order it holds them. The server indexes it by the
//!   position of a base cluster's id in the main document's
//!   `base-clusters.id`, which is in the same order. Exact: no arithmetic.
//! - **ptptstats**, columnar (`pid`, `gid`, `n-votes`, `centricness`,
//!   `coreness`, `extremeness`, positionally aligned): for each opinion
//!   group (its base clusters unfolded to participants), for each member
//!   that has a projection, its distance from the global centre and from its
//!   group's centre (each taken from 1), and how far it lies beyond its
//!   group's centre in the direction from the global centre to the group's
//!   centre; and its vote count. The ids and counts are exact; the three
//!   floats are geometry, compared with the engine within the crate's
//!   tolerance.
//!
//! What the engine does that is reproduced here, as it does it:
//!
//! - **The global centre is the mean of every projection given**, whether
//!   the participant is in the conversation (in any group) or not. The
//!   engine's docstring says "all in-conv participants"; its code takes
//!   every entry of `conv.proj`, which holds a row for every participant of
//!   the matrix. A participant in no group moves the global centre and has
//!   no row.
//! - **The groups are visited in the order given when there are at most
//!   eight, and in Clojure `PersistentHashMap` order (the order
//!   [`clojure_hash_map_key_order`] gives for their ids) when there are
//!   more** (`_group_iteration_order`): Clojure built this map as an
//!   array map up to eight entries and a hash map above. The k-means here
//!   makes at most [`polis_pca_kmeans::kmeans::MAX_GROUP_K`] groups, so the hash order
//!   is reached only by a caller that gives more.
//! - **A member with no projection is left out**, and a group none of whose
//!   members has one has no rows. A participant with no vote count has
//!   `n-votes` none (the engine's `None`, written `null`).
//! - **A group whose centre is the global centre** (one group of everyone)
//!   has a zero direction, which is used as it is, so its `extremeness` is
//!   0.
//! - **With no group or no projection there are no rows**, and the engine
//!   writes `{}`, not six empty columns ([`Ptptstats::is_empty`]).
//!
//! The arithmetic, in the engine's order: each mean is the sum of the
//! points in the order given, from the first point, each coordinate divided
//! by the count (numpy's `mean(axis=0)` on an `(n, 2)` array); each norm is
//! `sqrt(x0 * x0 + x1 * x1)` ([`crate::comment_geometry::norm_2`]); the dot product is
//! added from +0.0 ([`polis_pca_kmeans::order::dot`]). The engine's norm and dot
//! product go through BLAS (`ndarray.dot`), which may fuse a multiply and
//! an add into one rounding; that, the one source of float difference the
//! certification allows, can change a last bit.
//!
//! Where the input breaks a rule the engine does not check, this refuses it
//! (a typed [`CompanionError`], never an empty result) where the engine
//! would quietly take one reading: a group naming a base cluster that is not
//! given (the engine: an empty one), a base cluster, a group, a projection
//! or a vote count given twice (the engine: the last one). The k-means
//! output never holds any of these.
//!
//! Pure: no database, no clock, no randomness; nothing calls it yet.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::comment_geometry::norm_2;
use polis_pca_kmeans::Pid;
use polis_pca_kmeans::kmeans::{
    BaseCluster, ClusterId, GroupCluster, KmeansOutput, Point, clojure_hash_map_key_order,
};
use polis_pca_kmeans::order::dot;
use polis_pca_kmeans::repness::{Group, RepnessError, unfold_groups};

/// Above this many groups the engine visits them in Clojure hash-map order
/// (an array map holds at most eight entries).
pub const ARRAY_MAP_MAX_GROUPS: usize = 8;

/// The column names of ptptstats, in the engine's order.
pub const PTPTSTATS_KEYS: [&str; 6] = [
    "pid",
    "gid",
    "n-votes",
    "centricness",
    "coreness",
    "extremeness",
];

/// `bidToPid`: each base cluster's members, the clusters in ascending id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BidToPid(pub Vec<Vec<Pid>>);

/// `ptptstats`, columnar: entry `i` of every column is one row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ptptstats {
    pub pid: Vec<Pid>,
    /// The row's group id.
    pub gid: Vec<ClusterId>,
    /// The participant's vote count (`user-vote-counts`); none when it has
    /// no count.
    pub n_votes: Vec<Option<u64>>,
    /// `1 - |p - global centre|`.
    pub centricness: Vec<f64>,
    /// `1 - |p - group centre|`.
    pub coreness: Vec<f64>,
    /// `(p - group centre) . unit(group centre - global centre)`.
    pub extremeness: Vec<f64>,
}

impl Ptptstats {
    /// The number of rows.
    pub fn len(&self) -> usize {
        self.pid.len()
    }

    /// No rows: the engine then writes `{}` (no columns at all), as
    /// Clojure's `columnize` did on an empty list.
    pub fn is_empty(&self) -> bool {
        self.pid.is_empty()
    }
}

/// Why a companion was refused: never an empty or partial result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompanionError {
    /// A group names a base cluster that is not given, or a base cluster is
    /// given twice (`unfold_groups`).
    Unfold(RepnessError),
    /// Two groups with the same id.
    DuplicateGroup { group: ClusterId },
    /// Two projections for one participant.
    DuplicateProjection { pid: Pid },
    /// Two vote counts for one participant.
    DuplicateVoteCount { pid: Pid },
}

impl fmt::Display for CompanionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unfold(e) => write!(f, "the groups cannot be unfolded: {e}"),
            Self::DuplicateGroup { group } => write!(f, "group {group} is given twice"),
            Self::DuplicateProjection { pid } => {
                write!(f, "participant {} has two projections", pid.0)
            }
            Self::DuplicateVoteCount { pid } => {
                write!(f, "participant {} has two vote counts", pid.0)
            }
        }
    }
}

impl std::error::Error for CompanionError {}

/// `bidToPid` of one update, from the k-means output's base clusters.
pub fn bid_to_pid(kmeans: &KmeansOutput) -> BidToPid {
    bid_to_pid_of(&kmeans.state.base_clusters)
}

/// [`bid_to_pid`] from the base clusters themselves, in any order: sorted
/// by id, stably (two clusters with one id keep the order given, as the
/// engine's `sorted` keeps them).
pub fn bid_to_pid_of(base: &[BaseCluster]) -> BidToPid {
    let mut ordered: Vec<&BaseCluster> = base.iter().collect();
    ordered.sort_by_key(|b| b.id);
    BidToPid(ordered.into_iter().map(|b| b.members.clone()).collect())
}

/// The order the engine visits groups in, as indices into `ids`: as given
/// for at most [`ARRAY_MAP_MAX_GROUPS`], else Clojure hash-map order of the
/// ids. The ids must be distinct.
pub fn group_visit_order(ids: &[ClusterId]) -> Vec<usize> {
    if ids.len() <= ARRAY_MAP_MAX_GROUPS {
        return (0..ids.len()).collect();
    }
    let position: BTreeMap<ClusterId, usize> =
        ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    clojure_hash_map_key_order(ids)
        .into_iter()
        .filter_map(|id| position.get(&id).copied())
        .collect()
}

/// `ptptstats` of one update, from the projections (every participant
/// the PCA placed, in its row order), the k-means output (its base clusters
/// and chosen groups) and the user vote counts (the tallies'
/// `user_vote_counts`).
pub fn ptptstats(
    proj: &[(Pid, Point)],
    kmeans: &KmeansOutput,
    user_vote_counts: &[(Pid, u64)],
) -> Result<Ptptstats, CompanionError> {
    ptptstats_of(
        proj,
        &kmeans.state.base_clusters,
        &kmeans.group_clusters,
        user_vote_counts,
    )
}

/// [`ptptstats`] from the base clusters and the chosen group clusters
/// themselves (members as base cluster ids), the groups in the order the
/// engine holds them (ascending id, as the k-means gives them).
pub fn ptptstats_of(
    proj: &[(Pid, Point)],
    base: &[BaseCluster],
    groups: &[GroupCluster],
    user_vote_counts: &[(Pid, u64)],
) -> Result<Ptptstats, CompanionError> {
    let mut at: BTreeMap<Pid, Point> = BTreeMap::new();
    for (pid, point) in proj {
        if at.insert(*pid, *point).is_some() {
            return Err(CompanionError::DuplicateProjection { pid: *pid });
        }
    }
    let mut counts: BTreeMap<Pid, u64> = BTreeMap::new();
    for (pid, n) in user_vote_counts {
        if counts.insert(*pid, *n).is_some() {
            return Err(CompanionError::DuplicateVoteCount { pid: *pid });
        }
    }
    let mut seen: BTreeSet<ClusterId> = BTreeSet::new();
    for g in groups {
        if !seen.insert(g.id) {
            return Err(CompanionError::DuplicateGroup { group: g.id });
        }
    }
    let unfolded: Vec<Group> = unfold_groups(groups, base).map_err(CompanionError::Unfold)?;
    let ids: Vec<ClusterId> = unfolded.iter().map(|g| g.id).collect();

    let mut out = Ptptstats::default();
    if unfolded.is_empty() || proj.is_empty() {
        return Ok(out);
    }
    let global = mean(proj.iter().map(|(_, p)| *p));
    for index in group_visit_order(&ids) {
        let group = &unfolded[index];
        let members: Vec<(Pid, Point)> = group
            .members
            .iter()
            .filter_map(|pid| at.get(pid).map(|p| (*pid, *p)))
            .collect();
        if members.is_empty() {
            continue;
        }
        let center = mean(members.iter().map(|(_, p)| *p));
        let direction = sub(center, global);
        let norm = norm_2(direction);
        let extreme = if norm > 0.0 {
            [direction[0] / norm, direction[1] / norm]
        } else {
            direction
        };
        for (pid, point) in members {
            let from_center = sub(point, center);
            out.pid.push(pid);
            out.gid.push(group.id);
            out.n_votes.push(counts.get(&pid).copied());
            out.centricness.push(1.0 - norm_2(sub(point, global)));
            out.coreness.push(1.0 - norm_2(from_center));
            out.extremeness.push(dot(&from_center, &extreme));
        }
    }
    Ok(out)
}

fn sub(a: Point, b: Point) -> Point {
    [a[0] - b[0], a[1] - b[1]]
}

/// numpy's `mean(axis=0)` of `(n, 2)` points: the points summed in order
/// from the first, each coordinate divided by `n`. Never called with none.
fn mean(points: impl Iterator<Item = Point>) -> Point {
    let mut total = [0.0_f64; 2];
    let mut n = 0_usize;
    for p in points {
        if n == 0 {
            total = p;
        } else {
            total[0] += p[0];
            total[1] += p[1];
        }
        n += 1;
    }
    // usize counts below 2^53 convert exactly.
    let n = n as f64;
    [total[0] / n, total[1] / n]
}

#[cfg(test)]
mod tests;
