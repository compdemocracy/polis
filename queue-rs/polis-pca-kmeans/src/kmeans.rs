//! k-means: the in-conversation set, the base clusters and the group
//! clusters for each k, with the silhouette and the smoother that choose k.
//!
//! A port of the Python engine's k-means with lineage
//! (`delphi/polismath/pca_kmeans_rep/legacy_kmeans.py`), its caller
//! (`Conversation._compute_clusters` and `_get_in_conv_participants` in
//! `delphi/polismath/conversation/conversation.py`) and the Clojure hash-map
//! key order (`delphi/polismath/utils/clj_hash.py`). Every rule (seeds, ties,
//! scan order, empty clusters, stopping) is Python's; the arithmetic is one
//! written order:
//!
//! - The assignment distance (and the group level's farthest-point
//!   distance) keeps Python's expanded form
//!   `d² = (‖row‖² + ‖c‖²) − 2·(row·c)`, a negative `d²` becomes 0.0, then
//!   `sqrt`. Its cancellation to exactly 0.0 decides ties, so the form is
//!   kept. Each two-element dot product is written out, `a0*b0 + a1*b1`,
//!   each product rounded before the add: no fused multiply-add. (Python's
//!   BLAS dot may fuse the second product; that is the one place the two can
//!   differ in the last bit.)
//! - The base level's farthest-point distance and the stopping rule's centre
//!   distance are `sqrt((d0*d0) + d1*d1)` with `d = a − b`, coordinate by
//!   coordinate.
//! - Means are sums in member order from +0.0, then one true division;
//!   weighted means are `Σ x·w` in member order from +0.0 divided by `Σ w`.
//!
//! Everything carried between updates is an argument and a part of the
//! output ([`KmeansState`]); nothing is kept anywhere else.

use std::collections::{BTreeMap, BTreeSet};

use crate::fold::Vote;
use crate::silhouette::{labels_from_clusters, silhouette};
use crate::smoother::{SmootherState, advance};
use crate::{Pid, Tid};

/// A cluster's id. Ids are the lineage: stable across updates, a new id is
/// one more than the largest, a merge keeps the larger side's id.
pub type ClusterId = i64;

/// A projected point or a centre: the two PCA coordinates.
pub type Point = [f64; 2];

/// One cluster: its id, its members (participants at the base level, base
/// cluster ids at the group level) and its centre.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster<N> {
    pub id: ClusterId,
    pub members: Vec<N>,
    pub center: Point,
}

/// A base cluster: a set of participants.
pub type BaseCluster = Cluster<Pid>;
/// A group cluster: a set of base clusters, by id.
pub type GroupCluster = Cluster<ClusterId>;

/// The largest number of base clusters.
pub const BASE_K: usize = 100;
/// The base level's iteration cap (the loop runs at most one more step).
pub const BASE_ITERS: usize = 100;
/// The group level's iteration cap (the Clojure default the engine
/// effectively used).
pub const GROUP_ITERS: usize = 20;
/// The largest number of groups tried.
pub const MAX_GROUP_K: usize = 5;
/// The participant floor: below this many, the top voters are admitted.
pub const IN_CONV_GREEDY_N: usize = 15;
/// The vote threshold, capped by the number of comments.
pub const IN_CONV_MIN_VOTES: usize = 7;
/// Two clusterings are the same when every pair of sorted centres is closer
/// than this.
pub const SAME_CLUSTERING_THRESHOLD: f64 = 0.01;

/// Everything one k-means update hands the next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KmeansState {
    /// The in-conversation participants (carried: once in, always in).
    pub in_conv: BTreeSet<Pid>,
    /// The base clusters, sorted by id. Each cluster's members are in the
    /// order this crate gave them (the row order of the update that made
    /// them); the warm start sums the members' rows in that order, so a
    /// store that keeps this state must keep both orders as they are.
    pub base_clusters: Vec<BaseCluster>,
    /// The group clustering for every k tried, each sorted by id, members
    /// in the order given (as for the base clusters).
    pub group_clusterings: BTreeMap<usize, Vec<GroupCluster>>,
    /// The smoother's integers.
    pub smoother: SmootherState,
}

/// What one update reads besides the previous state.
#[derive(Clone, Copy, Debug)]
pub struct KmeansInput<'a> {
    /// This update's projections, in the PCA's row order.
    pub proj: &'a [(Pid, Point)],
    /// Each participant's vote count before moderation, in the matrix's row
    /// order (see [`VoteCounts`], which only the votes themselves can make).
    pub vote_counts: &'a VoteCounts,
    /// The number of comments (columns) in the matrix before moderation.
    /// The fold keeps a moderated-out comment's column, so the fold's
    /// `n_cols()` is this number; a fold that ever dropped such columns
    /// would make it wrong without any error.
    pub n_comments: usize,
}

/// Each participant's vote count before moderation, in the matrix's row
/// order: a vote on a moderated-out comment counts; a moderated-out cell
/// with no vote does not.
///
/// It is its own type so that the wrong count cannot be passed by mistake.
/// The fold writes 0.0 into a moderated-out column in every row, voted or
/// not, so counting the non-NaN cells of the matrix the PCA read would count
/// cells nobody voted in, and admit participants the Python engine (which
/// counts on its matrix before moderation) leaves out. There is no way to
/// make one from a [`crate::Matrix`]: [`vote_counts_before_moderation`]
/// counts them from the votes, and [`VoteCounts::from_engine_recording`]
/// wraps counts the Python engine recorded, for replaying its witness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoteCounts(Vec<(Pid, u64)>);

impl VoteCounts {
    /// Counts the Python engine recorded (its own count before moderation),
    /// for tests that replay its recordings. A caller with votes uses
    /// [`vote_counts_before_moderation`].
    pub fn from_engine_recording(counts: Vec<(Pid, u64)>) -> Self {
        Self(counts)
    }

    /// The counts, in row order.
    pub fn as_slice(&self) -> &[(Pid, u64)] {
        &self.0
    }
}

/// One update's result.
#[derive(Clone, Debug, PartialEq)]
pub struct KmeansOutput {
    /// The state the next update reads.
    pub state: KmeansState,
    /// The silhouette for each k tried.
    pub silhouettes: BTreeMap<usize, f64>,
    /// The chosen number of groups, when there are clusters.
    pub chosen_k: Option<usize>,
    /// The chosen group clusters, sorted by id.
    pub group_clusters: Vec<GroupCluster>,
}

/// One k-means update: the in-conversation set, the base clusters (warm
/// from the previous ones), the group clustering for each k (warm from the
/// previous one for the same k), their silhouettes, and the smoother's
/// choice of k.
///
/// As in Python: with no projections, nothing is computed and the
/// in-conversation set, group clusterings and smoother are carried
/// unchanged (the base clusters become empty, so the next update starts
/// them cold); with projections but nobody in, the same except that the
/// in-conversation set is updated.
pub fn kmeans_update(input: &KmeansInput<'_>, previous: &KmeansState) -> KmeansOutput {
    debug_assert!(
        previous.base_clusters.windows(2).all(|w| w[0].id < w[1].id),
        "the carried base clusters must be sorted by id"
    );
    debug_assert!(
        previous
            .group_clusterings
            .values()
            .all(|gc| gc.windows(2).all(|w| w[0].id < w[1].id)),
        "each carried group clustering must be sorted by id"
    );
    let carried = |in_conv: BTreeSet<Pid>| KmeansOutput {
        state: KmeansState {
            in_conv,
            base_clusters: Vec::new(),
            group_clusterings: previous.group_clusterings.clone(),
            smoother: previous.smoother,
        },
        silhouettes: BTreeMap::new(),
        chosen_k: None,
        group_clusters: Vec::new(),
    };
    if input.proj.is_empty() {
        return carried(previous.in_conv.clone());
    }
    let in_conv = in_conversation(
        input.vote_counts.as_slice(),
        input.n_comments,
        &previous.in_conv,
    );
    let feed: Vec<(Pid, Point)> = input
        .proj
        .iter()
        .filter(|(pid, _)| in_conv.contains(pid))
        .copied()
        .collect();
    if feed.is_empty() {
        return carried(in_conv);
    }
    let base_clusters = base_kmeans(&feed, &previous.base_clusters);
    let max_k = max_group_k(base_clusters.len());
    let base_ids: Vec<ClusterId> = base_clusters.iter().map(|c| c.id).collect();
    let base_centers: Vec<Point> = base_clusters.iter().map(|c| c.center).collect();
    let mut group_clusterings = BTreeMap::new();
    let mut silhouettes = BTreeMap::new();
    for k in 2..=max_k {
        let last = previous
            .group_clusterings
            .get(&k)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let gc = group_kmeans(&base_clusters, k, last);
        let labels = labels_from_clusters(&base_ids, &gc);
        silhouettes.insert(k, silhouette(&base_centers, &labels));
        group_clusterings.insert(k, gc);
    }
    let (smoother, chosen) = match advance(&previous.smoother, &silhouettes) {
        Some((state, k)) => (state, Some(k)),
        None => (previous.smoother, None),
    };
    let group_clusters = chosen
        .and_then(|k| group_clusterings.get(&k).cloned())
        .unwrap_or_default();
    KmeansOutput {
        state: KmeansState {
            in_conv,
            base_clusters,
            group_clusterings,
            smoother,
        },
        silhouettes,
        chosen_k: chosen,
        group_clusters,
    }
}

/// Each participant's vote count before moderation, in the given row order:
/// the number of distinct comments the participant has a vote on among
/// `votes`, whether or not the comment is moderated out. This is the count
/// [`KmeansInput::vote_counts`] needs (the engine's non-NaN cells of its
/// matrix before moderation); pass the matrix's rows (`matrix.rows()`) and
/// the same votes the fold read. Never count cells of a fold that had
/// comments moderated out: it holds 0.0 in those columns for every row,
/// voted or not.
pub fn vote_counts_before_moderation(rows: &[Pid], votes: &[Vote]) -> VoteCounts {
    let mut cells: BTreeSet<(Pid, Tid)> = BTreeSet::new();
    for v in votes {
        cells.insert((v.pid, v.tid));
    }
    let mut per: BTreeMap<Pid, u64> = BTreeMap::new();
    for (pid, _) in &cells {
        *per.entry(*pid).or_insert(0) += 1;
    }
    VoteCounts(
        rows.iter()
            .map(|pid| (*pid, per.get(pid).copied().unwrap_or(0)))
            .collect(),
    )
}

/// The largest k tried at the group level:
/// `max(2, min(min(5, 2 + n_base / 12), n_base))`.
pub fn max_group_k(n_base: usize) -> usize {
    let k = MAX_GROUP_K.min(2 + n_base / 12);
    2.max(k.min(n_base))
}

/// The in-conversation set: everyone with at least `min(7, n_comments)`
/// votes, unioned with the carried set (restricted to participants who have
/// a count); then, if fewer than 15 are in, the top remaining voters by
/// count, descending, ties in Clojure hash-map key order of the pids (then
/// the given order), until there are 15.
pub fn in_conversation(
    vote_counts: &[(Pid, u64)],
    n_comments: usize,
    carried: &BTreeSet<Pid>,
) -> BTreeSet<Pid> {
    let threshold = IN_CONV_MIN_VOTES.min(n_comments) as u64;
    let counted: BTreeMap<Pid, u64> = vote_counts.iter().copied().collect();
    let mut in_conv: BTreeSet<Pid> = carried
        .iter()
        .filter(|pid| counted.contains_key(pid))
        .copied()
        .collect();
    in_conv.extend(
        vote_counts
            .iter()
            .filter(|(_, count)| *count >= threshold)
            .map(|(pid, _)| *pid),
    );
    if in_conv.len() < IN_CONV_GREEDY_N {
        let keys: Vec<i64> = vote_counts
            .iter()
            .map(|(pid, _)| i64::from(pid.0))
            .collect();
        let mut candidates: Vec<(Pid, u64)> = Vec::new();
        for key in clojure_hash_map_key_order(&keys) {
            // Every key is an i32 pid widened above, so this cannot fail.
            if let Ok(raw) = i32::try_from(key) {
                let pid = Pid(raw);
                if !in_conv.contains(&pid) {
                    candidates.push((pid, counted.get(&pid).copied().unwrap_or(0)));
                }
            }
        }
        // Stable: equal counts keep the hash-map order.
        candidates.sort_by_key(|c| std::cmp::Reverse(c.1));
        let room = IN_CONV_GREEDY_N - in_conv.len();
        in_conv.extend(candidates.iter().take(room).map(|(pid, _)| *pid));
    }
    in_conv
}

/// The base clusters: k-means over the in-conversation projections with
/// `k = min(100, n)`, at most 101 assignment steps, warm from the previous
/// base clusters (matched by participant), cold (the first k distinct
/// points) when there are none. Sorted by id.
pub fn base_kmeans(points: &[(Pid, Point)], previous: &[BaseCluster]) -> Vec<BaseCluster> {
    let names: Vec<Pid> = points.iter().map(|(pid, _)| *pid).collect();
    let rows: Vec<Point> = points.iter().map(|(_, p)| *p).collect();
    let data = Named::new(&names, &rows, false);
    let k = BASE_K.min(points.len());
    let mut out = kmeans(&data, k, previous, None, BASE_ITERS);
    out.sort_by_key(|c| c.id);
    out
}

/// The group clusters for one k: k-means over the base clusters' centres
/// (in base-id order), each weighted by its member count, at most 21
/// assignment steps, warm from the previous clustering for the same k.
/// Sorted by id.
pub fn group_kmeans(
    base: &[BaseCluster],
    k: usize,
    previous: &[GroupCluster],
) -> Vec<GroupCluster> {
    let names: Vec<ClusterId> = base.iter().map(|c| c.id).collect();
    let rows: Vec<Point> = base.iter().map(|c| c.center).collect();
    let weights: BTreeMap<ClusterId, f64> = base
        .iter()
        .map(|c| (c.id, c.members.len() as f64))
        .collect();
    let data = Named::new(&names, &rows, true);
    let mut out = kmeans(&data, k, previous, Some(&weights), GROUP_ITERS);
    out.sort_by_key(|c| c.id);
    out
}

// ---------------------------------------------------------------------------
// The Clojure hash-map key order (utils/clj_hash.py).

const MURMUR_C1: u32 = 0xCC9E_2D51;
const MURMUR_C2: u32 = 0x1B87_3593;

fn mix_k1(k1: u32) -> u32 {
    k1.wrapping_mul(MURMUR_C1)
        .rotate_left(15)
        .wrapping_mul(MURMUR_C2)
}

fn mix_h1(h1: u32, k1: u32) -> u32 {
    (h1 ^ k1)
        .rotate_left(13)
        .wrapping_mul(5)
        .wrapping_add(0xE654_6B64)
}

fn fmix(mut h1: u32, length: u32) -> u32 {
    h1 ^= length;
    h1 ^= h1 >> 16;
    h1 = h1.wrapping_mul(0x85EB_CA6B);
    h1 ^= h1 >> 13;
    h1 = h1.wrapping_mul(0xC2B2_AE35);
    h1 ^= h1 >> 16;
    h1
}

/// Clojure's `hasheq` of a Long (`Murmur3.hashLong`): 0 for 0, else the
/// Murmur3 mix of the low then the high 32 bits, seed 0, length 8.
pub fn clojure_long_hash(value: i64) -> u32 {
    if value == 0 {
        return 0;
    }
    let bits = value as u64;
    let low = (bits & 0xFFFF_FFFF) as u32;
    let high = (bits >> 32) as u32;
    let h1 = mix_h1(0, mix_k1(low));
    let h1 = mix_h1(h1, mix_k1(high));
    fmix(h1, 8)
}

fn hamt_path(hash: u32) -> [u32; 7] {
    let mut path = [0; 7];
    for (i, chunk) in path.iter_mut().enumerate() {
        *chunk = (hash >> (5 * i)) & 0x1F;
    }
    path
}

/// The keys in Clojure `PersistentHashMap` iteration order: a stable sort by
/// the hash's 5-bit chunks, low chunk first (keys with equal hashes keep the
/// given order).
pub fn clojure_hash_map_key_order(keys: &[i64]) -> Vec<i64> {
    let mut keyed: Vec<([u32; 7], i64)> = keys
        .iter()
        .map(|&k| (hamt_path(clojure_long_hash(k)), k))
        .collect();
    keyed.sort_by_key(|k| k.0);
    keyed.into_iter().map(|(_, k)| k).collect()
}

// ---------------------------------------------------------------------------
// The arithmetic, in its one written order.

/// A two-element dot product, each product rounded before the add.
fn dot2(a: &Point, b: &Point) -> f64 {
    let p0 = a[0] * b[0];
    let p1 = a[1] * b[1];
    p0 + p1
}

/// The assignment distance: `sqrt((‖a‖² + ‖b‖²) − 2·(a·b))`, where a
/// negative `d²` becomes 0.0 and NaN stays NaN.
fn expanded_distance(a: &Point, b: &Point) -> f64 {
    let d2 = (dot2(a, a) + dot2(b, b)) - 2.0 * dot2(a, b);
    let d2 = if d2 < 0.0 { 0.0 } else { d2 };
    d2.sqrt()
}

/// `sqrt((+0.0 + d0*d0) + d1*d1)` with `d = a − b`. A square is never −0.0,
/// so the +0.0 start changes no bit and is left out.
fn coordinate_distance(a: &Point, b: &Point) -> f64 {
    let d0 = a[0] - b[0];
    let d1 = a[1] - b[1];
    let s0 = d0 * d0;
    let s1 = d1 * d1;
    (s0 + s1).sqrt()
}

/// The mean of the given rows, in the given order: sums from +0.0, then
/// one division; weighted: `Σ x·w` from +0.0 divided by `Σ w` (from +0.0).
fn mean_of(rows: &[Point], idx: &[usize], weights: Option<&[f64]>) -> Point {
    let mut s = [0.0_f64, 0.0_f64];
    match weights {
        None => {
            for &i in idx {
                s[0] += rows[i][0];
                s[1] += rows[i][1];
            }
            let n = idx.len() as f64;
            [s[0] / n, s[1] / n]
        }
        Some(w) => {
            let mut total = 0.0_f64;
            for (pos, &i) in idx.iter().enumerate() {
                let wi = w[pos];
                let x0 = rows[i][0] * wi;
                let x1 = rows[i][1] * wi;
                s[0] += x0;
                s[1] += x1;
                total += wi;
            }
            [s[0] / total, s[1] / total]
        }
    }
}

/// Exact row equality, NaN equal to NaN and −0.0 equal to +0.0.
fn same_row_nan_equal(a: &Point, b: &Point) -> bool {
    (0..2).all(|i| a[i] == b[i] || (a[i].is_nan() && b[i].is_nan()))
}

/// Exact centre equality (NaN never equal), −0.0 equal to +0.0.
fn same_center(a: &Point, b: &Point) -> bool {
    a[0] == b[0] && a[1] == b[1]
}

/// The indices of the first `k` distinct rows, in row order.
fn first_k_distinct(rows: &[Point], k: usize) -> Vec<usize> {
    let mut unique: Vec<usize> = Vec::new();
    if k == 0 {
        return unique;
    }
    for (i, row) in rows.iter().enumerate() {
        if unique.iter().all(|&j| !same_row_nan_equal(&rows[j], row)) {
            unique.push(i);
            if unique.len() >= k {
                break;
            }
        }
    }
    unique
}

// ---------------------------------------------------------------------------
// The named data and the k-means with lineage.

struct Named<'a, N> {
    names: &'a [N],
    rows: &'a [Point],
    index: BTreeMap<N, usize>,
    /// The group level: the farthest-point search uses the expanded
    /// distance, as the assignment does.
    matrix_backed: bool,
}

impl<'a, N: Copy + Ord> Named<'a, N> {
    fn new(names: &'a [N], rows: &'a [Point], matrix_backed: bool) -> Self {
        let mut index = BTreeMap::new();
        for (i, name) in names.iter().enumerate() {
            index.insert(*name, i);
        }
        Named {
            names,
            rows,
            index,
            matrix_backed,
        }
    }
}

type Weights<'w, N> = Option<&'w BTreeMap<N, f64>>;

fn member_weights<N: Ord>(members: &[N], weights: Weights<'_, N>) -> Option<Vec<f64>> {
    weights.map(|w| {
        members
            .iter()
            .map(|m| w.get(m).copied().unwrap_or(f64::NAN))
            .collect()
    })
}

fn init_clusters<N: Copy + Ord>(data: &Named<'_, N>, k: usize) -> Vec<Cluster<N>> {
    first_k_distinct(data.rows, k)
        .into_iter()
        .enumerate()
        .map(|(id, i)| Cluster {
            id: id as ClusterId,
            members: Vec::new(),
            center: data.rows[i],
        })
        .collect()
}

/// Python's tuple order on centres: the first coordinate that differs
/// decides, by `<`.
fn tuple_order(a: &Point, b: &Point) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for i in 0..2 {
        if a[i] != b[i] {
            return if a[i] < b[i] {
                Ordering::Less
            } else if b[i] < a[i] {
                Ordering::Greater
            } else {
                // NaN: Python's sort is ill-defined there; keep the order.
                Ordering::Equal
            };
        }
    }
    Ordering::Equal
}

fn same_clustering<N>(a: &[Cluster<N>], b: &[Cluster<N>]) -> bool {
    let mut ca: Vec<Point> = a.iter().map(|c| c.center).collect();
    let mut cb: Vec<Point> = b.iter().map(|c| c.center).collect();
    ca.sort_by(tuple_order);
    cb.sort_by(tuple_order);
    ca.iter()
        .zip(cb.iter())
        .all(|(x, y)| coordinate_distance(x, y) < SAME_CLUSTERING_THRESHOLD)
}

fn cluster_step<N: Copy + Ord>(
    data: &Named<'_, N>,
    clusters: &[Cluster<N>],
    weights: Weights<'_, N>,
) -> Vec<Cluster<N>> {
    let n = clusters.len();
    if n == 0 {
        return Vec::new();
    }
    // The scan order: list order up to 8 clusters; above, the order of the
    // ids in a Clojure hash map. A tie goes to the later cluster in it.
    let scan: Vec<usize> = if n > 8 {
        let ids: Vec<ClusterId> = clusters.iter().map(|c| c.id).collect();
        let pos: BTreeMap<ClusterId, usize> = clojure_hash_map_key_order(&ids)
            .into_iter()
            .enumerate()
            .map(|(i, id)| (id, i))
            .collect();
        let mut scan: Vec<usize> = (0..n).collect();
        scan.sort_by_key(|&j| pos.get(&clusters[j].id).copied().unwrap_or(usize::MAX));
        scan
    } else {
        (0..n).collect()
    };
    let mut best_of_row = Vec::with_capacity(data.rows.len());
    for row in data.rows {
        let mut best = scan[0];
        let mut best_d = expanded_distance(row, &clusters[best].center);
        for &j in &scan[1..] {
            let d = expanded_distance(row, &clusters[j].center);
            if d <= best_d {
                best_d = d;
                best = j;
            }
        }
        best_of_row.push(best);
    }
    let mut out = Vec::new();
    for (j, cluster) in clusters.iter().enumerate() {
        let idx: Vec<usize> = (0..data.rows.len())
            .filter(|&i| best_of_row[i] == j)
            .collect();
        if idx.is_empty() {
            continue;
        }
        let members: Vec<N> = idx.iter().map(|&i| data.names[i]).collect();
        let w = member_weights(&members, weights);
        out.push(Cluster {
            id: cluster.id,
            center: mean_of(data.rows, &idx, w.as_deref()),
            members,
        });
    }
    out
}

/// The centre of the members still in the data, in member order; None when
/// none is left.
fn recenter_center<N: Copy + Ord>(
    data: &Named<'_, N>,
    members: &[N],
    weights: Weights<'_, N>,
) -> Option<Point> {
    let surviving: Vec<N> = members
        .iter()
        .filter(|m| data.index.contains_key(m))
        .copied()
        .collect();
    if surviving.is_empty() {
        return None;
    }
    let idx: Vec<usize> = surviving
        .iter()
        .filter_map(|m| data.index.get(m).copied())
        .collect();
    let w = member_weights(&surviving, weights);
    Some(mean_of(data.rows, &idx, w.as_deref()))
}

fn safe_recenter_clusters<N: Copy + Ord>(
    data: &Named<'_, N>,
    clusters: &[Cluster<N>],
    weights: Weights<'_, N>,
) -> Vec<Cluster<N>> {
    let out: Vec<Cluster<N>> = clusters
        .iter()
        .filter_map(|c| {
            recenter_center(data, &c.members, weights).map(|center| Cluster {
                id: c.id,
                members: c.members.clone(),
                center,
            })
        })
        .collect();
    if !out.is_empty() {
        return out;
    }
    // Every cluster vanished: one cluster of all rows.
    let max_id = clusters.iter().map(|c| c.id).max().unwrap_or(-1);
    let members = data.names.to_vec();
    let center = recenter_center(data, &members, weights).unwrap_or([f64::NAN, f64::NAN]);
    vec![Cluster {
        id: max_id + 1,
        members,
        center,
    }]
}

fn recenter_clusters<N: Copy + Ord>(
    data: &Named<'_, N>,
    clusters: Vec<Cluster<N>>,
    weights: Weights<'_, N>,
) -> Vec<Cluster<N>> {
    clusters
        .into_iter()
        .map(|c| {
            let center = recenter_center(data, &c.members, weights).unwrap_or(c.center);
            Cluster { center, ..c }
        })
        .collect()
}

/// Merge two clusters: the larger member count's id (a tie keeps the
/// second's), members concatenated, the centre the member-count-weighted
/// mean of the two centres.
fn merge_clusters<N: Copy>(a: &Cluster<N>, b: &Cluster<N>) -> Cluster<N> {
    let (na, nb) = (a.members.len(), b.members.len());
    let id = if na > nb { a.id } else { b.id };
    let mut members = a.members.clone();
    members.extend(b.members.iter().copied());
    let rows = [a.center, b.center];
    let w = [na as f64, nb as f64];
    Cluster {
        id,
        members,
        center: mean_of(&rows, &[0, 1], Some(&w)),
    }
}

fn uniqify_clusters<N: Copy>(clusters: Vec<Cluster<N>>) -> Vec<Cluster<N>> {
    let mut acc: Vec<Cluster<N>> = Vec::new();
    for c in clusters {
        match acc.iter().position(|e| same_center(&e.center, &c.center)) {
            Some(i) => acc[i] = merge_clusters(&acc[i], &c),
            None => acc.push(c),
        }
    }
    acc
}

/// The row farthest from its nearest centre: (that distance, the row's
/// name). A nearest-centre tie goes to the later centre, a farthest-row tie
/// to the later row; a NaN first row wins, any other NaN never does.
fn most_distal<N: Copy + Ord>(data: &Named<'_, N>, clusters: &[Cluster<N>]) -> Option<(f64, N)> {
    if data.rows.is_empty() || clusters.is_empty() {
        return None;
    }
    let distance = |row: &Point, center: &Point| {
        if data.matrix_backed {
            expanded_distance(row, center)
        } else {
            coordinate_distance(row, center)
        }
    };
    let near: Vec<f64> = data
        .rows
        .iter()
        .map(|row| {
            let mut best = distance(row, &clusters[0].center);
            for c in &clusters[1..] {
                let d = distance(row, &c.center);
                if d <= best {
                    best = d;
                }
            }
            best
        })
        .collect();
    let mut win = 0;
    if !near[0].is_nan() {
        let mut vmax = near[0];
        for (i, &d) in near.iter().enumerate().skip(1) {
            if d >= vmax {
                vmax = d;
                win = i;
            }
        }
    }
    Some((near[win], data.names[win]))
}

fn clean_start_clusters<N: Copy + Ord>(
    data: &Named<'_, N>,
    previous: &[Cluster<N>],
    k: usize,
    weights: Weights<'_, N>,
) -> Vec<Cluster<N>> {
    if previous.is_empty() {
        return init_clusters(data, k);
    }
    let mut clusters = uniqify_clusters(safe_recenter_clusters(data, previous, weights));
    let possible = k.min(first_k_distinct(data.rows, k).len());
    loop {
        clusters = recenter_clusters(data, clusters, weights);
        if possible <= clusters.len() {
            return clusters;
        }
        let Some((dist, outlier)) = most_distal(data, &clusters) else {
            return clusters;
        };
        if dist <= 0.0 {
            return clusters;
        }
        for c in &mut clusters {
            c.members.retain(|m| *m != outlier);
        }
        let new_id = clusters.iter().map(|c| c.id).max().unwrap_or(-1) + 1;
        let center = data
            .index
            .get(&outlier)
            .map(|&i| data.rows[i])
            .unwrap_or([f64::NAN, f64::NAN]);
        clusters.push(Cluster {
            id: new_id,
            members: vec![outlier],
            center,
        });
    }
}

fn kmeans<N: Copy + Ord>(
    data: &Named<'_, N>,
    k: usize,
    previous: &[Cluster<N>],
    weights: Weights<'_, N>,
    max_iters: usize,
) -> Vec<Cluster<N>> {
    if data.rows.is_empty() {
        return Vec::new();
    }
    let mut clusters = if previous.is_empty() {
        init_clusters(data, k)
    } else {
        clean_start_clusters(data, previous, k, weights)
    };
    let mut iters = max_iters;
    loop {
        let next = cluster_step(data, &clusters, weights);
        if iters == 0 || same_clustering(&clusters, &next) {
            return next;
        }
        clusters = next;
        iters -= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid_set(v: &[i32]) -> BTreeSet<Pid> {
        v.iter().map(|&p| Pid(p)).collect()
    }

    /// The two-element dot is unfused: each product is rounded before the
    /// add. With a = (1, 1 + 2^-27) and b = (−1, 1 − 2^-27) the second
    /// product is 1 − 2^-54, which rounds to 1.0, so the written order gives
    /// exactly 0.0; a fused second product (what Python's BLAS dot did on
    /// the machine the port was specified on) gives −2^-54.
    #[test]
    fn kmeans_dot_is_unfused() {
        let e = 2.0_f64.powi(-27);
        let a = [1.0, 1.0 + e];
        let b = [-1.0, 1.0 - e];
        assert_eq!(dot2(&a, &b), 0.0);
        assert_ne!(dot2(&a, &b), -(2.0_f64.powi(-54)));
        // The expanded distance is built from that dot and no other.
        let d2 = (dot2(&a, &a) + dot2(&b, &b)) - 2.0 * dot2(&a, &b);
        assert_eq!(expanded_distance(&a, &b).to_bits(), d2.sqrt().to_bits());
    }

    #[test]
    fn in_conv_carry_unions_previous_set() {
        // 20 participants, 10 comments: pids 0..9 have 8 votes (over the
        // threshold of 7), 10..19 have 2, except 18 with 3. Carried: 15 and
        // 30 (30 has no count, so it is not in). 11 are in, so 4 more are
        // admitted: 18 by count, then three by hash-map order.
        let mut counts: Vec<(Pid, u64)> = (0..10).map(|p| (Pid(p), 8)).collect();
        counts.extend((10..20).map(|p| (Pid(p), if p == 18 { 3 } else { 2 })));
        let got = in_conversation(&counts, 10, &pid_set(&[15, 30]));
        assert!(got.contains(&Pid(15)), "the carried participant stays in");
        assert!(
            !got.contains(&Pid(30)),
            "a carried pid with no count is not in"
        );
        assert!(got.contains(&Pid(18)), "the next highest count goes first");
        assert_eq!(got.len(), IN_CONV_GREEDY_N);
        let keys: Vec<i64> = counts.iter().map(|(p, _)| i64::from(p.0)).collect();
        let by_hash: Vec<i64> = clojure_hash_map_key_order(&keys)
            .into_iter()
            .filter(|&k| (10..20).contains(&k) && k != 15 && k != 18)
            .collect();
        for (i, k) in by_hash.iter().enumerate() {
            let pid = Pid(i32::try_from(*k).unwrap_or(-1));
            assert_eq!(got.contains(&pid), i < 3, "{k} is admitted by hash order");
        }
        // Over the floor: only the threshold and the carry.
        let many: Vec<(Pid, u64)> = (0..40)
            .map(|p| (Pid(p), if p < 20 { 9 } else { 1 }))
            .collect();
        let got = in_conversation(&many, 10, &pid_set(&[33]));
        assert_eq!(got.len(), 21);
        assert!(got.contains(&Pid(33)));
        // The threshold is capped by the number of comments.
        let few = [(Pid(1), 2), (Pid(2), 1)];
        assert_eq!(in_conversation(&few, 2, &BTreeSet::new()), pid_set(&[1, 2]));
    }

    #[test]
    fn group_kmeans_weights_by_member_counts() {
        // Base clusters of 1 and 3 members in one group: its centre is
        // (1·a + 3·b) / 4, not the plain mean of the two centres.
        let base = vec![
            Cluster {
                id: 0,
                members: vec![Pid(1)],
                center: [0.0, 0.0],
            },
            Cluster {
                id: 1,
                members: vec![Pid(2), Pid(3), Pid(4)],
                center: [1.0, 2.0],
            },
            Cluster {
                id: 2,
                members: vec![Pid(5)],
                center: [10.0, 10.0],
            },
        ];
        let gc = group_kmeans(&base, 2, &[]);
        assert_eq!(gc.len(), 2);
        let both: Vec<&GroupCluster> = gc.iter().filter(|c| c.members.contains(&0)).collect();
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].members, vec![0, 1]);
        assert_eq!(both[0].center, [3.0 / 4.0, 6.0 / 4.0]);
    }

    #[test]
    fn merge_keeps_the_larger_side_and_a_tie_keeps_the_second() {
        let a = Cluster {
            id: 3,
            members: vec![1, 2],
            center: [1.0, 1.0],
        };
        let b = Cluster {
            id: 7,
            members: vec![3],
            center: [1.0, 1.0],
        };
        assert_eq!(merge_clusters(&a, &b).id, 3);
        let c = Cluster {
            id: 9,
            members: vec![4, 5],
            center: [1.0, 1.0],
        };
        assert_eq!(merge_clusters(&a, &c).id, 9);
        assert_eq!(merge_clusters(&a, &c).members, vec![1, 2, 4, 5]);
    }

    #[test]
    fn base_lineage_split_gets_the_next_id_and_vanished_clusters_drop() {
        // Previous: cluster 4 = {1, 2}, cluster 6 = {9}; 9 is gone. Now
        // three distinct points: 1, 2 and a new 3 far away. Cluster 6 is
        // dropped; the farthest point (3) is split out with id 5, then the
        // farther of 1 and 2 from their centre (a tie: the later row, 2)
        // with id 6.
        let prev = vec![
            Cluster {
                id: 4,
                members: vec![Pid(1), Pid(2)],
                center: [0.0, 0.0],
            },
            Cluster {
                id: 6,
                members: vec![Pid(9)],
                center: [5.0, 5.0],
            },
        ];
        let points = [
            (Pid(1), [0.0, 0.0]),
            (Pid(2), [0.0, 1.0]),
            (Pid(3), [8.0, 8.0]),
        ];
        let got = base_kmeans(&points, &prev);
        let ids: Vec<ClusterId> = got.iter().map(|c| c.id).collect();
        assert_eq!(ids, vec![4, 5, 6]);
        assert_eq!(got[1].members, vec![Pid(3)]);
    }

    #[test]
    fn assignment_tie_goes_to_the_later_centre() {
        let names = [Pid(1), Pid(2), Pid(3)];
        let rows = [[0.0, 0.0], [2.0, 0.0], [1.0, 0.0]];
        let data = Named::new(&names, &rows, false);
        let clusters = vec![
            Cluster {
                id: 0,
                members: vec![],
                center: [0.0, 0.0],
            },
            Cluster {
                id: 1,
                members: vec![],
                center: [2.0, 0.0],
            },
        ];
        let step = cluster_step(&data, &clusters, None);
        assert_eq!(step[1].members, vec![Pid(2), Pid(3)]);
    }

    /// Rust (unfused) and Python on a machine whose BLAS fuses a multiply and
    /// an add can assign this participant to different clusters. The test
    /// pins the case and Rust's answer; it does not claim Python's.
    ///
    /// Sixteen participants with the same coordinates x form one cluster,
    /// whose centre (their sequential mean) is x moved by one or two units
    /// in the last place; a cluster carried from the previous update holds
    /// one participant whose coordinates are now exactly x. This crate
    /// rounds each product before adding it, so the distance from x to the
    /// mean centre is 8.43e-8 and x joins the singleton (index 0). Where the
    /// Python engine's BLAS fuses the second product into the sum (as it did
    /// on the ARM machine where it was measured), that distance cancels to
    /// 0.0, ties the singleton's 0.0, and the later centre (the mean, index
    /// 1) wins.
    ///
    /// When a comparison with Python meets a case like this, the
    /// certification names it as a tie tipped by the last bit (which update,
    /// which participant, which two clusters, both distances in bits) after
    /// recomputing the distances in the fused form shows that is what tipped
    /// it. It never loosens a tolerance to make the difference pass.
    #[test]
    fn unfused_rust_and_fused_blas_python_can_assign_this_last_bit_tie_differently() {
        let x = [
            f64::from_bits(0xc007_a6e9_2c32_c062),
            f64::from_bits(0x4007_43b0_0a9e_a744),
        ];
        let mut s = [0.0_f64, 0.0_f64];
        for _ in 0..16 {
            s[0] += x[0];
            s[1] += x[1];
        }
        let mean = [s[0] / 16.0, s[1] / 16.0];
        assert_eq!(mean[0].to_bits(), 0xc007_a6e9_2c32_c061);
        assert_eq!(mean[1].to_bits(), 0x4007_43b0_0a9e_a742);
        assert_eq!(expanded_distance(&x, &x), 0.0);
        assert_eq!(expanded_distance(&x, &mean), 8.429369702178807e-8);
        let names = [Pid(1)];
        let rows = [x];
        let data = Named::new(&names, &rows, false);
        let clusters = vec![
            Cluster {
                id: 0,
                members: vec![],
                center: x,
            },
            Cluster {
                id: 1,
                members: vec![],
                center: mean,
            },
        ];
        let step = cluster_step(&data, &clusters, None);
        assert_eq!(step.len(), 1);
        assert_eq!(step[0].id, 0, "unfused: the singleton's exact 0.0 wins");
    }

    #[test]
    fn vote_counts_before_moderation_count_distinct_comments() {
        use crate::VoteChoice;
        let vote = |pid, tid, created| Vote {
            pid: Pid(pid),
            tid: Tid(tid),
            choice: VoteChoice::Pass,
            created,
        };
        // Participant 1 votes on comments 0 and 1, and votes again on 0;
        // participant 3 has a row but no vote here.
        let votes = [vote(1, 0, 1), vote(1, 1, 2), vote(1, 0, 3), vote(2, 5, 4)];
        let got = vote_counts_before_moderation(&[Pid(2), Pid(1), Pid(3)], &votes);
        assert_eq!(got.as_slice(), &[(Pid(2), 1), (Pid(1), 2), (Pid(3), 0)][..]);
        // The mistake the type is there to stop: counting the cells of a
        // fold with comment 5 moderated out gives participant 1 three (the
        // moderated-out column holds 0.0), not two.
        let moderated = crate::fold(&crate::Order::default(), &votes, &BTreeSet::from([Tid(5)]));
        let row = moderated.rows().iter().position(|p| *p == Pid(1));
        let cells = row
            .and_then(|r| moderated.row(r))
            .map(|r| r.iter().filter(|x| !x.is_nan()).count());
        assert_eq!(cells, Some(3));
    }

    #[test]
    fn max_group_k_is_two_to_five() {
        assert_eq!(max_group_k(1), 2);
        assert_eq!(max_group_k(2), 2);
        assert_eq!(max_group_k(12), 3);
        assert_eq!(max_group_k(36), 5);
        assert_eq!(max_group_k(100), 5);
    }
}
