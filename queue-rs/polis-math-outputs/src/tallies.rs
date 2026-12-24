//! The tallies of a conversation's votes: the group votes (in both of the
//! copies the Python engine makes), the group-informed consensus of each
//! comment, the votes of each base cluster (votes-base) and each
//! participant's vote count, exactly as the Python engine counts them
//! (`delphi/polismath/conversation/conversation.py`: `to_dict`'s
//! `group-votes`, `group-aware-consensus`, `votes-base` and
//! `user-vote-counts`, and `_compute_group_votes`, the copy the comment
//! priorities read).
//!
//! - **On the matrix before moderation.** Every tally reads the votes as
//!   cast ([`RawMatrix`], the engine's `raw_rating_mat`), so a
//!   moderated-out comment reports the votes cast on it, not the passes the
//!   moderated matrix holds in its column.
//! - **Agree, disagree, seen.** For each cell: agree when it is the typed
//!   choice's agree value, disagree when it is the disagree value, and seen
//!   (the engine's `S`) when it holds any vote, a pass included; no vote
//!   (NaN) is none of the three. The values come from
//!   `VoteChoice::semantic_value`; this module states no sign. (The engine
//!   tests `abs(v - 1) < 0.001` and `abs(v + 1) < 0.001`; on a matrix the
//!   fold made, whose cells are only the three choices and NaN, the two
//!   rules count the same cells.)
//! - **Integers exact; the consensus is one product per comment**, over the
//!   groups in ascending id, the order the engine's group votes hold them
//!   (its chosen group clusters are sorted by id), each factor
//!   `(A + 1) / (S + 2)` rounded before it is multiplied in, from a start of
//!   1.0: the engine's `consensus_value *= (agree_count + 1.0) /
//!   (total_count + 2.0)` operation for operation, so the same bits.
//!
//! Pure: no database, no clock, no randomness; nothing calls it yet.

use std::collections::BTreeMap;
use std::fmt;

use crate::raw::RawMatrix;
use polis_pca_kmeans::kmeans::{BaseCluster, ClusterId, GroupCluster, KmeansOutput};
use polis_pca_kmeans::repness::{Group, GroupId, RepnessError, unfold_groups};
use polis_pca_kmeans::{Pid, Tid, VoteChoice};

/// One comment's counts in one group or base cluster: the engine's `A`
/// (agree), `D` (disagree) and `S` (seen: any vote, a pass included).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Ads {
    pub agree: u64,
    pub disagree: u64,
    pub seen: u64,
}

/// One group's votes: the engine's `n-members` and, per comment, its
/// counts among the group's members.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupVotes {
    /// The served copy: the members found in the matrix. The priorities'
    /// copy: every member the group names.
    pub n_members: usize,
    /// Every comment of the matrix (an empty group: all zero).
    pub votes: BTreeMap<Tid, Ads>,
}

/// One comment's votes in each base cluster, the clusters in ascending id:
/// the engine's `votes-base` entry `{A: [..], D: [..], S: [..]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketAds {
    pub agree: Vec<u64>,
    pub disagree: Vec<u64>,
    pub seen: Vec<u64>,
}

/// One update's tallies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tallies {
    /// The served `group-votes` (`to_dict`): a group none of whose members
    /// has a row in the matrix is left out, and `n_members` counts the
    /// members that have one. Keyed by group id (the engine writes the key as
    /// `str(id)`).
    pub group_votes: BTreeMap<GroupId, GroupVotes>,
    /// The copy the comment priorities read (`_compute_group_votes`, kept as
    /// the next update's previous group votes): every group, its members
    /// found in the matrix or not, with `n_members` the number of members it
    /// names. Equal to `group_votes` whenever every member has a row.
    pub priority_group_votes: BTreeMap<GroupId, GroupVotes>,
    /// `group-aware-consensus` (group-informed consensus): per comment, the
    /// product over the served groups of `(A + 1) / (S + 2)`. Empty when the
    /// served group votes are.
    pub gac: BTreeMap<Tid, f64>,
    /// `votes-base`: per comment, the counts in each base cluster, the
    /// clusters in ascending id. A participant in no base cluster is counted
    /// in none.
    pub votes_base: BTreeMap<Tid, BucketAds>,
    /// `user-vote-counts`: each participant's number of votes (any choice,
    /// on any comment, moderated out or not), in the matrix's row order.
    pub user_vote_counts: Vec<(Pid, u64)>,
}

/// Why the tallies were refused: never an empty or partial result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TallyError {
    /// A group names a base cluster that is not given, or a base cluster is
    /// given twice (`unfold_groups`). The engine would take an unknown base
    /// cluster as empty.
    Unfold(RepnessError),
    /// The groups are not in strictly ascending id. The consensus product
    /// multiplies the groups in the engine's order, which is ascending id; a
    /// group given twice would also be merged under one key there.
    GroupsOutOfOrder {
        previous: ClusterId,
        next: ClusterId,
    },
}

impl fmt::Display for TallyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unfold(e) => write!(f, "the groups cannot be unfolded: {e}"),
            Self::GroupsOutOfOrder { previous, next } => write!(
                f,
                "group {next} follows group {previous}: the groups must be in strictly ascending id"
            ),
        }
    }
}

impl std::error::Error for TallyError {}

/// A cell's place in the counts.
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

/// Every cell decoded, row-major.
fn cells(raw: &RawMatrix) -> Vec<Cell> {
    raw.matrix().values().iter().map(|v| classify(*v)).collect()
}

/// The counts over `rows` (row indices, a repeated index counted again, as
/// the engine's fancy indexing counts it) for every column, in column order.
fn count_rows(cells: &[Cell], n_cols: usize, rows: &[usize]) -> Vec<Ads> {
    let mut out = vec![Ads::default(); n_cols];
    for &row in rows {
        let Some(slice) = cells.get(row * n_cols..(row + 1) * n_cols) else {
            continue;
        };
        for (ads, cell) in out.iter_mut().zip(slice) {
            match cell {
                Cell::Agree => {
                    ads.agree += 1;
                    ads.seen += 1;
                }
                Cell::Disagree => {
                    ads.disagree += 1;
                    ads.seen += 1;
                }
                Cell::Other => ads.seen += 1,
                Cell::Missing => {}
            }
        }
    }
    out
}

/// The row of each participant that has one, in the order given.
fn rows_of(row_of: &BTreeMap<Pid, usize>, members: &[Pid]) -> Vec<usize> {
    members
        .iter()
        .filter_map(|pid| row_of.get(pid).copied())
        .collect()
}

fn by_comment(cols: &[Tid], counts: Vec<Ads>) -> BTreeMap<Tid, Ads> {
    cols.iter().copied().zip(counts).collect()
}

/// The tallies of one update, from the matrix before moderation and the
/// k-means output (its base clusters and chosen groups, members unfolded to
/// participants as the engine unfolds them).
pub fn tallies(raw: &RawMatrix, kmeans: &KmeansOutput) -> Result<Tallies, TallyError> {
    tallies_of(raw, &kmeans.state.base_clusters, &kmeans.group_clusters)
}

/// [`tallies`] from the base clusters and the chosen group clusters
/// themselves (members as base cluster ids), the groups in ascending id.
pub fn tallies_of(
    raw: &RawMatrix,
    base: &[BaseCluster],
    groups: &[GroupCluster],
) -> Result<Tallies, TallyError> {
    for pair in groups.windows(2) {
        if pair[0].id >= pair[1].id {
            return Err(TallyError::GroupsOutOfOrder {
                previous: pair[0].id,
                next: pair[1].id,
            });
        }
    }
    let unfolded: Vec<Group> = unfold_groups(groups, base).map_err(TallyError::Unfold)?;

    let matrix = raw.matrix();
    let cols = matrix.cols();
    let n_cols = matrix.n_cols();
    let cells = cells(raw);
    let row_of: BTreeMap<Pid, usize> = matrix
        .rows()
        .iter()
        .enumerate()
        .map(|(i, pid)| (*pid, i))
        .collect();

    // The two copies of the group votes.
    let mut group_votes = BTreeMap::new();
    let mut priority_group_votes = BTreeMap::new();
    for group in &unfolded {
        let rows = rows_of(&row_of, &group.members);
        let counts = count_rows(&cells, n_cols, &rows);
        // to_dict: a group with no member in the matrix is skipped.
        if !rows.is_empty() {
            group_votes.insert(
                group.id,
                GroupVotes {
                    n_members: rows.len(),
                    votes: by_comment(cols, counts.clone()),
                },
            );
        }
        // _compute_group_votes (group_vote_counts): every group, n-members
        // the members it names.
        priority_group_votes.insert(
            group.id,
            GroupVotes {
                n_members: group.members.len(),
                votes: by_comment(cols, counts),
            },
        );
    }

    // Group-informed consensus: per comment, the product over the served
    // groups, in ascending id (the map's order, and the engine's).
    let mut gac = BTreeMap::new();
    if !group_votes.is_empty() {
        for tid in cols {
            let mut value = 1.0_f64;
            let mut has_data = false;
            for votes in group_votes.values() {
                if let Some(ads) = votes.votes.get(tid) {
                    // u64 counts below 2^53 convert exactly.
                    let factor = (ads.agree as f64 + 1.0) / (ads.seen as f64 + 2.0);
                    value *= factor;
                    has_data = true;
                }
            }
            if has_data {
                gac.insert(*tid, value);
            }
        }
    }

    // votes-base: the base clusters sorted by id (stable, as the engine's
    // sorted()), each its members' counts.
    let mut buckets: Vec<&BaseCluster> = base.iter().collect();
    buckets.sort_by_key(|b| b.id);
    let per_bucket: Vec<Vec<Ads>> = buckets
        .iter()
        .map(|b| count_rows(&cells, n_cols, &rows_of(&row_of, &b.members)))
        .collect();
    let votes_base = cols
        .iter()
        .enumerate()
        .map(|(j, tid)| {
            let mut entry = BucketAds::default();
            for counts in &per_bucket {
                let ads = counts.get(j).copied().unwrap_or_default();
                entry.agree.push(ads.agree);
                entry.disagree.push(ads.disagree);
                entry.seen.push(ads.seen);
            }
            (*tid, entry)
        })
        .collect();

    // user-vote-counts: the cells with a vote in each row.
    let user_vote_counts = matrix
        .rows()
        .iter()
        .enumerate()
        .map(|(r, pid)| {
            let n = cells
                .get(r * n_cols..(r + 1) * n_cols)
                .unwrap_or(&[])
                .iter()
                .filter(|c| **c != Cell::Missing)
                .count() as u64;
            (*pid, n)
        })
        .collect();

    Ok(Tallies {
        group_votes,
        priority_group_votes,
        gac,
        votes_base,
        user_vote_counts,
    })
}

#[cfg(test)]
mod tests;
