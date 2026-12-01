//! Representativeness and consensus: which comments best describe each
//! opinion group, and which comments most of the conversation agrees (or
//! disagrees) with, exactly as the Python engine computes them
//! (`delphi/polismath/pca_kmeans_rep/repness.py`, `conv_repness`, called from
//! `Conversation._compute_repness` and shaped for the served document by
//! `Conversation._legacy_repness_entry`).
//!
//! Inputs: the fold's vote matrix (each cell agree, disagree or pass as
//! `VoteChoice::semantic_value` gives them, NaN for no vote, moderated-out
//! columns pass in every row), the opinion groups with their
//! members as participant ids (`unfold_groups` builds them from k-means'
//! group and base clusters, as the engine does), and the moderated-out set the
//! fold was given. The comment order for ties is the matrix's column order
//! (the order of each comment's first vote), which is the engine's
//! `tid_arrival_order`.
//!
//! **No floating-point sum.** Every sum here is an integer count. Every float
//! is a short chain of IEEE operations on those counts, written in Python's
//! order of evaluation, with the square root the only function beyond the
//! four operations. So the same matrix and groups give the same bits on every
//! machine. The engine they are certified against was recorded on arm64: an
//! x86 Python may order exactly tied consensus entries differently when five
//! or fewer qualify, and a difference only in that order is that named case.
//!
//! **The vote sign.** A cell is classified by exact equality with
//! `VoteChoice::semantic_value` of agree, disagree and pass (polis-contracts'
//! vote module, the one place the signs are stated); this module states no
//! sign of its own.
//!
//! **Failure.** The function is total over valid input. Invalid input (a
//! group id twice, a member in no row of the matrix or in two groups, a cell
//! that is not a vote, a moderated-out column that is not zeroed) is a typed
//! error, never an empty list: an empty group list and an empty consensus are
//! both valid outputs and would hide a defect. (The engine catches errors in
//! one group's selection, or in consensus, and writes an empty list; that is
//! not ported.) A job must unfold the groups from one k-means output (its
//! group and base clusters, through `unfold_groups`) and pass the fold's own
//! moderated-out set; given anything else, these errors are the right answer.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Map, Value, json};

use crate::kmeans::{BaseCluster, ClusterId, GroupCluster};
use crate::{Matrix, Pid, Tid, VoteChoice};

/// The one-sided 90% significance threshold (`repness.py` `Z_90`); every
/// test is strict: `z > Z_90`.
pub const Z_90: f64 = 1.2816;
/// The pseudocount of `pa` and `pd`: `(n + PSEUDO_COUNT / 2) / (ns + PSEUDO_COUNT)`.
pub const PSEUDO_COUNT: f64 = 2.0;
/// The most comments a group's list holds, the best-agree entry included.
pub const REP_CAP: usize = 5;
/// The most comments each consensus list holds.
pub const CONSENSUS_CAP: usize = 5;

/// An opinion group's id (k-means' group cluster id).
pub type GroupId = ClusterId;

/// An opinion group with its members as participant ids.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    pub members: Vec<Pid>,
}

/// Which side a comment represents a group on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Agree,
    Disagree,
}

impl Side {
    /// The engine's spelling, `'agree'` or `'disagree'`.
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Agree => "agree",
            Side::Disagree => "disagree",
        }
    }
}

/// The integer counts of one (group, comment): the group's agrees, disagrees
/// and votes (pass included), and the same for every clustered participant
/// outside the group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub na: u64,
    pub nd: u64,
    pub ns: u64,
    pub other_agree: u64,
    pub other_disagree: u64,
    pub other_votes: u64,
}

/// The statistics of one (group, comment), as `_comment_stats_from_counts`
/// computes them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommentStats {
    pub tid: Tid,
    pub group_id: GroupId,
    pub na: u64,
    pub nd: u64,
    pub ns: u64,
    pub pa: f64,
    pub pd: f64,
    pub pat: f64,
    pub pdt: f64,
    pub ra: f64,
    pub rd: f64,
    pub rat: f64,
    pub rdt: f64,
    pub agree_metric: f64,
    pub disagree_metric: f64,
    /// Agree when `rat > rdt` (strict), else disagree: a tie is disagree.
    pub repful: Side,
}

impl CommentStats {
    /// The winning side's metric (the engine's `repness` in `comment_repness`
    /// and its sort key).
    pub fn metric(&self) -> f64 {
        match self.repful {
            Side::Agree => self.agree_metric,
            Side::Disagree => self.disagree_metric,
        }
    }
}

/// One entry of a group's list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RepEntry {
    pub stats: CommentStats,
    /// The best-agree entry (it then also carries `n_agree` = `na`).
    pub best_agree: bool,
}

/// One entry of a group's list in the served document's shape
/// (`_legacy_repness_entry`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServedEntry {
    pub tid: Tid,
    pub n_success: u64,
    pub n_trials: u64,
    pub p_success: f64,
    pub p_test: f64,
    pub repness: f64,
    /// The winning side's test rounded through float32 and held as the f64
    /// of that float32, as the engine serves it.
    pub repness_test: f64,
    pub repful_for: Side,
    /// On the best-agree entry: its agree count.
    pub n_agree: Option<u64>,
}

impl RepEntry {
    pub fn served(&self) -> ServedEntry {
        let s = &self.stats;
        let (n_success, p_success, p_test, repness, test) = match s.repful {
            Side::Agree => (s.na, s.pa, s.pat, s.ra, s.rat),
            Side::Disagree => (s.nd, s.pd, s.pdt, s.rd, s.rdt),
        };
        ServedEntry {
            tid: s.tid,
            n_success,
            n_trials: s.ns,
            p_success,
            p_test,
            repness,
            repness_test: through_f32(test),
            repful_for: s.repful,
            n_agree: self.best_agree.then_some(s.na),
        }
    }
}

/// One row of `comment_repness`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommentRepness {
    pub tid: Tid,
    pub gid: GroupId,
    pub repness: f64,
    pub pa: f64,
    pub pd: f64,
}

/// The whole-conversation statistics of one comment (`consensus_stats_df`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsensusStat {
    pub tid: Tid,
    pub na: u64,
    pub nd: u64,
    pub ns: u64,
    pub pa: f64,
    pub pd: f64,
    pub pat: f64,
    pub pdt: f64,
}

/// One consensus entry: `(na or nd, ns, pa or pd, pat or pdt)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConsensusEntry {
    pub tid: Tid,
    pub n_success: u64,
    pub n_trials: u64,
    pub p_success: f64,
    pub p_test: f64,
}

/// The two consensus lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Consensus {
    pub agree: Vec<ConsensusEntry>,
    pub disagree: Vec<ConsensusEntry>,
}

/// What one update's representativeness and consensus are: the engine's
/// `repness_full` (`conv_repness`'s whole result), from which the served
/// `repness` and `consensus` are read.
#[derive(Clone, Debug, PartialEq)]
pub struct Repness {
    /// The matrix's columns, in order.
    pub comment_ids: Vec<Tid>,
    /// Each group's list, in the order the groups were given.
    pub group_repness: Vec<(GroupId, Vec<RepEntry>)>,
    /// One row per (group, comment), groups in order, comments in column
    /// order; None when there are no groups (the engine then writes no
    /// `comment_repness` key and evaluates no consensus).
    pub comment_repness: Option<Vec<CommentRepness>>,
    pub consensus: Consensus,
}

/// Invalid input. The job fails with this as its reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepnessError {
    /// Two groups with the same id.
    DuplicateGroup { group: GroupId },
    /// Two base clusters with the same id.
    DuplicateBaseCluster { base: ClusterId },
    /// A group names a base cluster that is not given.
    UnknownBaseCluster { group: GroupId, base: ClusterId },
    /// A group member with no row in the matrix.
    MemberNotInMatrix { group: GroupId, pid: Pid },
    /// A participant in two groups (or twice in one).
    MemberInTwoGroups {
        pid: Pid,
        first: GroupId,
        second: GroupId,
    },
    /// A cell that is not agree, disagree, pass or no vote (its bits).
    InvalidCell { pid: Pid, tid: Tid, bits: u64 },
    /// A moderated-out comment whose column is not pass in every row.
    ModeratedOutNotZeroed { tid: Tid, pid: Pid },
}

impl fmt::Display for RepnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateGroup { group } => write!(f, "group {group} is given twice"),
            Self::DuplicateBaseCluster { base } => {
                write!(f, "base cluster {base} is given twice")
            }
            Self::UnknownBaseCluster { group, base } => {
                write!(
                    f,
                    "group {group} names base cluster {base}, which is not given"
                )
            }
            Self::MemberNotInMatrix { group, pid } => write!(
                f,
                "participant {} of group {group} has no row in the vote matrix",
                pid.0
            ),
            Self::MemberInTwoGroups { pid, first, second } => write!(
                f,
                "participant {} is in group {first} and in group {second}",
                pid.0
            ),
            Self::InvalidCell { pid, tid, bits } => write!(
                f,
                "the vote matrix cell of participant {} and comment {} is not a vote (bits {bits:#018x})",
                pid.0, tid.0
            ),
            Self::ModeratedOutNotZeroed { tid, pid } => write!(
                f,
                "comment {} is moderated out but participant {}'s cell is not pass",
                tid.0, pid.0
            ),
        }
    }
}

impl std::error::Error for RepnessError {}

/// The groups with their members as participant ids: each group's base
/// clusters' members, concatenated in the group's member order
/// (`Conversation._unfolded_group_clusters`). A base cluster that is not
/// given is an error (the engine would silently take it as empty).
pub fn unfold_groups(
    groups: &[GroupCluster],
    base: &[BaseCluster],
) -> Result<Vec<Group>, RepnessError> {
    let mut by_id: BTreeMap<ClusterId, &BaseCluster> = BTreeMap::new();
    for b in base {
        if by_id.insert(b.id, b).is_some() {
            return Err(RepnessError::DuplicateBaseCluster { base: b.id });
        }
    }
    groups
        .iter()
        .map(|g| {
            let mut members = Vec::new();
            for bid in &g.members {
                let b = by_id.get(bid).ok_or(RepnessError::UnknownBaseCluster {
                    group: g.id,
                    base: *bid,
                })?;
                members.extend_from_slice(&b.members);
            }
            Ok(Group { id: g.id, members })
        })
        .collect()
}

/// A cell, decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Agree,
    Disagree,
    Pass,
    Missing,
}

/// Decodes a cell by exact equality with the typed choice's matrix value.
fn classify(v: f64) -> Option<Cell> {
    if v.is_nan() {
        Some(Cell::Missing)
    } else if v == VoteChoice::Agree.semantic_value() {
        Some(Cell::Agree)
    } else if v == VoteChoice::Disagree.semantic_value() {
        Some(Cell::Disagree)
    } else if v == VoteChoice::Pass.semantic_value() {
        Some(Cell::Pass)
    } else {
        None
    }
}

/// Every cell decoded, row-major; checks every cell is a vote and every
/// moderated-out column is pass in every row.
fn decode(matrix: &Matrix, moderated_out: &BTreeSet<Tid>) -> Result<Vec<Cell>, RepnessError> {
    let mut cells = Vec::with_capacity(matrix.values().len());
    for (r, pid) in matrix.rows().iter().enumerate() {
        let row = matrix.row(r).unwrap_or(&[]);
        for (v, tid) in row.iter().zip(matrix.cols()) {
            let cell = classify(*v).ok_or(RepnessError::InvalidCell {
                pid: *pid,
                tid: *tid,
                bits: v.to_bits(),
            })?;
            if cell != Cell::Pass && moderated_out.contains(tid) {
                return Err(RepnessError::ModeratedOutNotZeroed {
                    tid: *tid,
                    pid: *pid,
                });
            }
            cells.push(cell);
        }
    }
    Ok(cells)
}

/// The float64 of the float32 nearest to `x` (numpy's `float(np.float32(x))`).
pub fn through_f32(x: f64) -> f64 {
    f64::from(x as f32)
}

/// `(n + 1) / (ns + 2)`; exactly 0.5 when `ns == 0`.
fn smoothed(n: u64, ns: u64) -> f64 {
    if ns == 0 {
        0.5
    } else {
        (n as f64 + PSEUDO_COUNT / 2.0) / (ns as f64 + PSEUDO_COUNT)
    }
}

/// The one-proportion test on raw counts (`prop_test_vectorized`):
/// `(2 * sqrt(n + 1)) * ((succ + 1) / (n + 1) - 0.5)`; NaN is 0.
pub fn prop_test(succ: u64, n: u64) -> f64 {
    let succ_pc = (succ + 1) as f64;
    let n_pc = (n + 1) as f64;
    let z = (2.0 * n_pc.sqrt()) * (succ_pc / n_pc - 0.5);
    if z.is_nan() { 0.0 } else { z }
}

/// The two-proportion test with +1 on every count
/// (`two_prop_test_vectorized`); NaN and infinities are 0 (so `pi_hat == 1`
/// gives 0).
pub fn two_prop_test(succ_in: u64, succ_out: u64, pop_in: u64, pop_out: u64) -> f64 {
    let (s1, s2, p1, p2) = (succ_in + 1, succ_out + 1, pop_in + 1, pop_out + 1);
    let pi1 = s1 as f64 / p1 as f64;
    let pi2 = s2 as f64 / p2 as f64;
    let pi_hat = (s1 + s2) as f64 / (p1 + p2) as f64;
    let se = ((pi_hat * (1.0 - pi_hat)) * (1.0 / p1 as f64 + 1.0 / p2 as f64)).sqrt();
    let z = (pi1 - pi2) / se;
    if z.is_finite() { z } else { 0.0 }
}

/// `p / other`, with a non-finite result read as 1.
fn ratio(p: f64, other: f64) -> f64 {
    let r = p / other;
    if r.is_finite() { r } else { 1.0 }
}

/// The statistics of one (group, comment) from its counts, in the engine's
/// order of evaluation.
pub fn comment_stats(tid: Tid, group_id: GroupId, c: Counts) -> CommentStats {
    let pa = smoothed(c.na, c.ns);
    let pd = smoothed(c.nd, c.ns);
    let other_pa = smoothed(c.other_agree, c.other_votes);
    let other_pd = smoothed(c.other_disagree, c.other_votes);
    let pat = prop_test(c.na, c.ns);
    let pdt = prop_test(c.nd, c.ns);
    let ra = ratio(pa, other_pa);
    let rd = ratio(pd, other_pd);
    let rat = two_prop_test(c.na, c.other_agree, c.ns, c.other_votes);
    let rdt = two_prop_test(c.nd, c.other_disagree, c.ns, c.other_votes);
    CommentStats {
        tid,
        group_id,
        na: c.na,
        nd: c.nd,
        ns: c.ns,
        pa,
        pd,
        pat,
        pdt,
        ra,
        rd,
        rat,
        rdt,
        agree_metric: ((ra * rat) * pa) * pat,
        disagree_metric: ((rd * rdt) * pd) * pdt,
        repful: if rat > rdt {
            Side::Agree
        } else {
            Side::Disagree
        },
    }
}

fn passes_by_test(s: &CommentStats) -> bool {
    (s.rat > Z_90 && s.pat > Z_90) || (s.rdt > Z_90 && s.pdt > Z_90)
}

/// The fallback: no best yet, or `max(rat, rdt)` above the previous
/// winner's value rounded through float32.
fn beats_best_by_test(s: &CommentStats, best_max_rt: Option<f64>) -> bool {
    best_max_rt.is_none_or(|best| s.rat.max(s.rdt) > best)
}

fn beats_best_agr(s: &CommentStats, current: Option<&CommentStats>) -> bool {
    if s.na == 0 && s.nd == 0 {
        return false;
    }
    match current {
        Some(c) if c.ra > 1.0 => ((s.ra * s.rat) * s.pa) * s.pat > ((c.ra * c.rat) * c.pa) * c.pat,
        Some(c) => s.pa * s.pat > c.pa * c.pat,
        None => s.pat > Z_90 || (s.ra > 1.0 && s.pa > 0.5),
    }
}

/// Agrees first, then disagrees, each in its order (a stable partition).
fn agrees_first(entries: Vec<RepEntry>) -> Vec<RepEntry> {
    let (mut agrees, disagrees): (Vec<RepEntry>, Vec<RepEntry>) = entries
        .into_iter()
        .partition(|e| e.stats.repful == Side::Agree);
    agrees.extend(disagrees);
    agrees
}

/// Descending by `key`, equal keys in their order (a stable sort; -0 and +0
/// are equal, as in Python).
fn sort_descending<T>(items: &mut [T], key: impl Fn(&T) -> f64) {
    items.sort_by(|a, b| key(b).partial_cmp(&key(a)).unwrap_or(Ordering::Equal));
}

/// One group's list from its rows in comment order (`select_rep_comments_df`
/// with `preserve_order`, then `_assemble_rep_comments`).
pub fn select_rep_comments(rows: &[CommentStats], moderated_out: &BTreeSet<Tid>) -> Vec<RepEntry> {
    let mut sufficient: Vec<CommentStats> = Vec::new();
    let mut best: Option<CommentStats> = None;
    let mut best_max_rt: Option<f64> = None;
    let mut best_agree: Option<CommentStats> = None;
    for row in rows {
        if moderated_out.contains(&row.tid) {
            continue;
        }
        if passes_by_test(row) {
            sufficient.push(*row);
        }
        if sufficient.is_empty() && beats_best_by_test(row, best_max_rt) {
            best = Some(*row);
            best_max_rt = Some(through_f32(if row.rat > row.rdt {
                row.rat
            } else {
                row.rdt
            }));
        }
        if beats_best_agr(row, best_agree.as_ref()) {
            best_agree = Some(*row);
        }
    }
    let head = best_agree.map(|stats| RepEntry {
        stats,
        best_agree: true,
    });
    let combined: Vec<RepEntry> = if sufficient.is_empty() {
        match (head, best) {
            (Some(h), _) => vec![h],
            (None, Some(stats)) => vec![RepEntry {
                stats,
                best_agree: false,
            }],
            (None, None) => Vec::new(),
        }
    } else {
        let head_tid = head.map(|h| h.stats.tid);
        let mut rest: Vec<CommentStats> = sufficient
            .into_iter()
            .filter(|s| Some(s.tid) != head_tid)
            .collect();
        sort_descending(&mut rest, CommentStats::metric);
        rest.truncate(REP_CAP - usize::from(head.is_some()));
        let rest = agrees_first(
            rest.into_iter()
                .map(|stats| RepEntry {
                    stats,
                    best_agree: false,
                })
                .collect(),
        );
        head.into_iter().chain(rest).collect()
    };
    agrees_first(combined)
}

/// Whole-conversation statistics per comment in column order, every row of
/// the matrix counted, moderated-out comments dropped (`consensus_stats_df`).
pub fn consensus_stats(
    matrix: &Matrix,
    moderated_out: &BTreeSet<Tid>,
) -> Result<Vec<ConsensusStat>, RepnessError> {
    let cells = decode(matrix, moderated_out)?;
    Ok(consensus_stats_of(&cells, matrix.cols(), moderated_out))
}

fn consensus_stats_of(
    cells: &[Cell],
    cols: &[Tid],
    moderated_out: &BTreeSet<Tid>,
) -> Vec<ConsensusStat> {
    let n_cols = cols.len();
    let mut counts = vec![(0u64, 0u64, 0u64); n_cols];
    if n_cols > 0 {
        for row in cells.chunks(n_cols) {
            for (cell, c) in row.iter().zip(counts.iter_mut()) {
                match cell {
                    Cell::Agree => {
                        c.0 += 1;
                        c.2 += 1;
                    }
                    Cell::Disagree => {
                        c.1 += 1;
                        c.2 += 1;
                    }
                    Cell::Pass => c.2 += 1,
                    Cell::Missing => {}
                }
            }
        }
    }
    cols.iter()
        .zip(counts)
        .filter(|(tid, _)| !moderated_out.contains(tid))
        .map(|(&tid, (na, nd, ns))| ConsensusStat {
            tid,
            na,
            nd,
            ns,
            pa: smoothed(na, ns),
            pd: smoothed(nd, ns),
            pat: prop_test(na, ns),
            pdt: prop_test(nd, ns),
        })
        .collect()
}

/// The two lists (`select_consensus_comments_df`): agree, `pa > 0.5` and
/// `pat > Z_90`, by `pa * pat`; disagree, `pd > 0.5` and `pdt > Z_90`, by
/// `pd * pdt`; each descending, exact ties in row order, the first five.
pub fn select_consensus(stats: &[ConsensusStat]) -> Consensus {
    let pick = |side: Side| {
        let mut rows: Vec<(f64, ConsensusEntry)> = stats
            .iter()
            .filter_map(|s| {
                let (n, p, t) = match side {
                    Side::Agree => (s.na, s.pa, s.pat),
                    Side::Disagree => (s.nd, s.pd, s.pdt),
                };
                (p > 0.5 && t > Z_90).then_some((
                    p * t,
                    ConsensusEntry {
                        tid: s.tid,
                        n_success: n,
                        n_trials: s.ns,
                        p_success: p,
                        p_test: t,
                    },
                ))
            })
            .collect();
        sort_descending(&mut rows, |r| r.0);
        rows.truncate(CONSENSUS_CAP);
        rows.into_iter().map(|r| r.1).collect()
    };
    Consensus {
        agree: pick(Side::Agree),
        disagree: pick(Side::Disagree),
    }
}

/// Representativeness and consensus for one update.
///
/// `groups` in the order k-means gave them (the order of the result's
/// lists); `moderated_out` the set the fold was given. With no groups, the
/// engine's no-group shape: no lists, no `comment_repness`, consensus empty
/// (whether consensus should be evaluated then is an open question; this
/// matches the engine). With groups but no vote from any of their members,
/// the engine's empty result: an empty list per group, consensus empty,
/// `comment_repness` empty.
pub fn repness(
    matrix: &Matrix,
    groups: &[Group],
    moderated_out: &BTreeSet<Tid>,
) -> Result<Repness, RepnessError> {
    let cells = decode(matrix, moderated_out)?;
    let cols = matrix.cols();
    let n_cols = cols.len();
    let comment_ids = cols.to_vec();
    if groups.is_empty() {
        return Ok(Repness {
            comment_ids,
            group_repness: Vec::new(),
            comment_repness: None,
            consensus: Consensus::default(),
        });
    }

    let row_of: BTreeMap<Pid, usize> = matrix
        .rows()
        .iter()
        .enumerate()
        .map(|(r, pid)| (*pid, r))
        .collect();
    let mut seen_group: BTreeSet<GroupId> = BTreeSet::new();
    let mut group_of: BTreeMap<Pid, GroupId> = BTreeMap::new();
    let mut group_rows: Vec<Vec<usize>> = Vec::with_capacity(groups.len());
    for g in groups {
        if !seen_group.insert(g.id) {
            return Err(RepnessError::DuplicateGroup { group: g.id });
        }
        let mut rows = Vec::with_capacity(g.members.len());
        for pid in &g.members {
            if let Some(first) = group_of.insert(*pid, g.id) {
                return Err(RepnessError::MemberInTwoGroups {
                    pid: *pid,
                    first,
                    second: g.id,
                });
            }
            let r = row_of.get(pid).ok_or(RepnessError::MemberNotInMatrix {
                group: g.id,
                pid: *pid,
            })?;
            rows.push(*r);
        }
        group_rows.push(rows);
    }

    // The group's agrees, disagrees and votes per column.
    let mut counts: Vec<Vec<(u64, u64, u64)>> = Vec::with_capacity(groups.len());
    for rows in &group_rows {
        let mut per_col = vec![(0u64, 0u64, 0u64); n_cols];
        for &r in rows {
            let row = cells.get(r * n_cols..(r + 1) * n_cols).unwrap_or(&[]);
            for (cell, c) in row.iter().zip(per_col.iter_mut()) {
                match cell {
                    Cell::Agree => {
                        c.0 += 1;
                        c.2 += 1;
                    }
                    Cell::Disagree => {
                        c.1 += 1;
                        c.2 += 1;
                    }
                    Cell::Pass => c.2 += 1,
                    Cell::Missing => {}
                }
            }
        }
        counts.push(per_col);
    }

    // The comment universe: every column with a vote from anyone, clustered
    // or not, in column order.
    let mut voted = vec![false; n_cols];
    if n_cols > 0 {
        for row in cells.chunks(n_cols) {
            for (cell, v) in row.iter().zip(voted.iter_mut()) {
                *v |= *cell != Cell::Missing;
            }
        }
    }
    let universe: Vec<usize> = (0..n_cols).filter(|&c| voted[c]).collect();
    let clustered_votes = counts.iter().flatten().any(|c| c.2 > 0);
    if universe.is_empty() || !clustered_votes {
        return Ok(Repness {
            comment_ids,
            group_repness: groups.iter().map(|g| (g.id, Vec::new())).collect(),
            comment_repness: Some(Vec::new()),
            consensus: Consensus::default(),
        });
    }

    // Totals over clustered participants only.
    let mut totals = vec![(0u64, 0u64, 0u64); n_cols];
    for per_col in &counts {
        for (t, c) in totals.iter_mut().zip(per_col) {
            t.0 += c.0;
            t.1 += c.1;
            t.2 += c.2;
        }
    }

    let mut comment_repness = Vec::with_capacity(groups.len() * universe.len());
    let mut group_repness = Vec::with_capacity(groups.len());
    for (g, per_col) in groups.iter().zip(&counts) {
        let rows: Vec<CommentStats> = universe
            .iter()
            .map(|&c| {
                let (na, nd, ns) = per_col[c];
                let (ta, td, tv) = totals[c];
                comment_stats(
                    cols[c],
                    g.id,
                    Counts {
                        na,
                        nd,
                        ns,
                        other_agree: ta - na,
                        other_disagree: td - nd,
                        other_votes: tv - ns,
                    },
                )
            })
            .collect();
        comment_repness.extend(rows.iter().map(|s| CommentRepness {
            tid: s.tid,
            gid: s.group_id,
            repness: s.metric(),
            pa: s.pa,
            pd: s.pd,
        }));
        group_repness.push((g.id, select_rep_comments(&rows, moderated_out)));
    }

    let consensus = select_consensus(&consensus_stats_of(&cells, cols, moderated_out));
    Ok(Repness {
        comment_ids,
        group_repness,
        comment_repness: Some(comment_repness),
        consensus,
    })
}

fn tid_json(t: Tid) -> Value {
    json!(t.0)
}

fn consensus_json(c: &Consensus) -> Value {
    let list = |entries: &[ConsensusEntry]| -> Value {
        entries
            .iter()
            .map(|e| {
                json!({
                    "tid": e.tid.0,
                    "n-success": e.n_success,
                    "n-trials": e.n_trials,
                    "p-success": e.p_success,
                    "p-test": e.p_test,
                })
            })
            .collect()
    };
    json!({ "agree": list(&c.agree), "disagree": list(&c.disagree) })
}

fn full_entry_json(e: &RepEntry) -> Value {
    let s = &e.stats;
    let mut m = Map::new();
    m.insert("comment_id".into(), tid_json(s.tid));
    m.insert("group_id".into(), json!(s.group_id));
    m.insert("na".into(), json!(s.na));
    m.insert("nd".into(), json!(s.nd));
    m.insert("ns".into(), json!(s.ns));
    for (k, v) in [
        ("pa", s.pa),
        ("pd", s.pd),
        ("pat", s.pat),
        ("pdt", s.pdt),
        ("ra", s.ra),
        ("rd", s.rd),
        ("rat", s.rat),
        ("rdt", s.rdt),
        ("agree_metric", s.agree_metric),
        ("disagree_metric", s.disagree_metric),
    ] {
        m.insert(k.into(), json!(v));
    }
    m.insert("repful".into(), json!(s.repful.as_str()));
    if e.best_agree {
        m.insert("best_agree".into(), json!(true));
        m.insert("n_agree".into(), json!(s.na));
    }
    Value::Object(m)
}

fn served_entry_json(e: &ServedEntry) -> Value {
    let mut m = Map::new();
    m.insert("tid".into(), tid_json(e.tid));
    m.insert("n-success".into(), json!(e.n_success));
    m.insert("n-trials".into(), json!(e.n_trials));
    m.insert("p-success".into(), json!(e.p_success));
    m.insert("p-test".into(), json!(e.p_test));
    m.insert("repness".into(), json!(e.repness));
    m.insert("repness-test".into(), json!(e.repness_test));
    m.insert("repful-for".into(), json!(e.repful_for.as_str()));
    if let Some(n) = e.n_agree {
        m.insert("best-agree".into(), json!(true));
        m.insert("n-agree".into(), json!(n));
    }
    Value::Object(m)
}

impl Repness {
    /// Each group's list in the served shape, groups in order.
    pub fn served_repness(&self) -> Vec<(GroupId, Vec<ServedEntry>)> {
        self.group_repness
            .iter()
            .map(|(g, entries)| (*g, entries.iter().map(RepEntry::served).collect()))
            .collect()
    }

    /// The three document fields with the engine's key spellings:
    /// `repness` (`{gid: [entry]}`, gid keys as strings), `consensus` and
    /// `repness_full`. Numbers are f64 or integers; an object's key order is
    /// not part of the document (the group order is `group_repness`'s).
    pub fn to_document(&self) -> Value {
        let mut served = Map::new();
        for (g, entries) in self.served_repness() {
            served.insert(
                g.to_string(),
                entries.iter().map(served_entry_json).collect(),
            );
        }
        let mut full_groups = Map::new();
        for (g, entries) in &self.group_repness {
            full_groups.insert(g.to_string(), entries.iter().map(full_entry_json).collect());
        }
        let mut full = Map::new();
        full.insert(
            "comment_ids".into(),
            self.comment_ids.iter().copied().map(tid_json).collect(),
        );
        full.insert("group_repness".into(), Value::Object(full_groups));
        if let Some(rows) = &self.comment_repness {
            full.insert(
                "comment_repness".into(),
                rows.iter()
                    .map(|r| {
                        json!({
                            "tid": r.tid.0,
                            "gid": r.gid,
                            "repness": r.repness,
                            "pa": r.pa,
                            "pd": r.pd,
                        })
                    })
                    .collect(),
            );
        }
        full.insert("consensus_comments".into(), consensus_json(&self.consensus));
        json!({
            "repness": Value::Object(served),
            "consensus": consensus_json(&self.consensus),
            "repness_full": Value::Object(full),
        })
    }
}

#[cfg(test)]
mod tests;
