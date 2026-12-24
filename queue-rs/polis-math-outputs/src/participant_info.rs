//! What the Python engine stores as `participant_info`
//! (`delphi/polismath/conversation/conversation.py`,
//! `_compute_participant_info` and `_compute_participant_info_optimized`):
//! for each participant with an agree or a disagree, its counts, its group,
//! and the Pearson correlation of its votes with each group's mean vote.
//!
//! The engine's steps, reproduced in its order of operations:
//!
//! 1. **The matrix** is the moderated one (`rating_mat`: a moderated-out
//!    comment's column is 0.0 in every row), with every NaN replaced by 0.0
//!    (`np.nan_to_num`). So a comment a participant has not voted on, and a
//!    moderated-out comment, count as a pass (see the notes below).
//! 2. **The groups** are the unfolded group clusters (`_unfolded_group_clusters`:
//!    each group's members are the participants of its base clusters, in the
//!    order the group names them), in their order. A participant's `group`
//!    is the id of the last group that names it; one that no group names has
//!    `null`.
//! 3. **Each group of three or more members found in the matrix** has a mean
//!    vote per comment (`np.mean(rows, axis=0)`: the members' values added in
//!    member order from 0.0, an exact integer, divided by their number) and a
//!    set of valid comments, those with at least three members' non-zero
//!    values.
//! 4. **Counts per participant**: `n_agree` the cells above 0.0, `n_disagree`
//!    below, `n_pass` equal to 0.0, `n_votes` the agrees and disagrees. A
//!    participant with `n_votes` 0 has no entry.
//! 5. **Each correlation** with group `g` over its valid comments (`P` the
//!    participant's values there, `G` the group's means there, `n` their
//!    number): 0.0 when the group has fewer than three members, fewer than
//!    three valid comments, or a constant mean (`std(G) == 0`). Otherwise
//!    `mean(P)`, `mean(G)` and the standard deviations (`std`, `ddof=0`:
//!    the mean, the centred values squared, their sum divided by `n`, the
//!    square root) are NumPy's, each division by `n` one IEEE division. `G`
//!    is contiguous, and its sums are `np.add.reduce` along a contiguous axis:
//!    NumPy's pairwise summation (`pairwise_sum`) of each block of 8,192
//!    values (NumPy's buffer size, `np.getbufsize()`, the most its reduction
//!    hands one inner loop), each block's sum added in order to a running value
//!    from the identity 0.0. Below 8,193 values that is one pairwise sum.
//!    `P` is a row of `matrix_values[:, valid_mask]`, which NumPy makes
//!    Fortran-ordered, so `P.mean(axis=1)` and `P.std(axis=1)` reduce along a
//!    strided axis: NumPy adds column after column into each row's running
//!    value, a sequential sum from 0.0, at any width (checked in the Delphi
//!    image against both orders, on 6,648 rows: the sequential sum gave every
//!    one; and `P` is Fortran-ordered whatever the layout of the frame it came
//!    from, with three rows or more, as every group needs). A C-ordered row, or
//!    a matrix of one row, would be contiguous and summed in blocks as `G` is;
//!    the engine never has one here. The members' sums per comment
//!    (`np.mean(rows, axis=0)`) add values of -1, 0 and 1: exact integers in
//!    any order. The
//!    covariance is `(P - mean(P)) · (G - mean(G)) / n` and the correlation
//!    `cov / (std(P) * std(G))`, 0.0 where `std(P)` is 0 (a constant
//!    participant), a NaN read as 0.0 (`np.nan_to_num`).
//!
//! **The dot product is in plain written order, not the engine's BLAS
//! kernel's.** The engine computes every participant's covariance at once as
//! a matrix-vector product (`P_centered @ g_centered`: the Fortran-ordered
//! float64 matrix of the participants' centred values on the valid comments,
//! by the group's centred means). NumPy's `matmul` hands a Fortran-ordered
//! matrix by a vector to BLAS: `DOUBLE_gemv`
//! (`numpy/core/src/umath/matmul.c.src`) calls `cblas_dgemv` row-major and
//! transposed, which is column-major and not transposed, with alpha 1 and
//! beta 0. Which kernel answers is the platform's: NumPy's own OpenBLAS
//! (0.3.23.dev) picks `dgemv_n_ARMV8` in the Delphi image on Linux aarch64,
//! where the engine's documents were recorded (column by column
//! `y[i] = fma(g[j], P[i, j], y[i])` from 0.0), and another kernel on x86.
//! This crate carries no port of any of them. It adds the same products in
//! the same order, column by column from 0.0, each product rounded and then
//! added (`y[i] = y[i] + g[j] * P[i, j]`, `covariance_sums`): one written
//! order, the same on every CPU, with no fused multiply-add. So a correlation
//! here can differ from the engine's in its last bits, on the recording
//! platform as on any other, and is compared with the engine's within
//! [`DOT_PRODUCT_ROUNDOFF`], never by its bits. That bound is for this
//! product's rounding and nothing else: the product feeds the correlations
//! (`group_correlations`) and no other value, so no other field is given it,
//! and every count, group, key and order is still compared exactly
//! (`tests/stored_fields_witness.rs`, which prints the largest difference it
//! saw).
//!
//! **BLAS threads.** With more than one BLAS thread the engine's own values
//! change with the thread count: OpenBLAS then splits some products by
//! columns between threads and adds the partial sums in another order
//! (`dgemv_thread_n`: for M participants, K valid comments and T threads,
//! when M × K is above 9,216, M is at most 4(T − 1) and M × T is at most
//! 1,024). The repository's compose file sets one thread for the math engine
//! (`docker-compose.yml`, service `math-python`: `OMP_NUM_THREADS=1`,
//! `OPENBLAS_NUM_THREADS=1` and `MKL_NUM_THREADS=1`), and every recording
//! was made with one. Neither split is reproduced, and nothing here can tell
//! which thread count an engine ran with: the differences are of the same
//! kind as the kernel's (the last bits of those correlations) and fall under
//! the same tolerance. Measured in the Delphi image: 20 participants by 461
//! valid comments at 12 threads, 40 of 40 of the engine's correlations
//! differ in their bits from its own one-thread values
//! (`tests/python_bytes.rs`).
//!
//! **Notes (reproduced, not corrected).** `n_pass` counts every 0.0 of the
//! row after step 1: a pass, a comment the participant never saw, and a
//! moderated-out comment alike. A participant who agrees with one comment of
//! a conversation of ten, and has voted on nothing else, has `n_pass` 9. A
//! constant participant (every valid value the same, a pass on each of them
//! included) has correlation 0.0, not NaN, and is not left out.
//!
//! Pure: no database, no clock, no randomness, and no fused multiply-add (the
//! crate's clippy configuration refuses `f64::mul_add`).

use std::collections::BTreeMap;

use crate::document::{Json, Object};
use polis_pca_kmeans::kmeans::{BaseCluster, ClusterId, GroupCluster};
use polis_pca_kmeans::{Matrix, Pid};

/// How far a correlation here may be from the engine's: the rounding of the
/// one dot product, and nothing wider. Both sides add the same `K` products
/// (`K` the group's valid comments) in the same order; the engine's kernel
/// may fuse each step, or order them otherwise on another platform or thread
/// count, and this crate rounds each product and then adds. Each sum is
/// within `K` units of rounding (`K * 2^-53`, to first order) of the exact
/// sum of the products, times the sum of their sizes. That sum of sizes is at
/// most `K * std(P) * std(G)` (Cauchy-Schwarz on the centred values), which
/// is what the covariance is divided by. So each correlation is within about
/// `K * 1.1e-16` of the exact one and two of them within `K * 2.2e-16` of
/// each other: `1e-9` holds for a group with four million valid comments,
/// and is far below any difference in a vote (the largest seen on the
/// recordings is printed by `tests/stored_fields_witness.rs`). It is an
/// absolute bound because a correlation is at most 1 in size.
pub const DOT_PRODUCT_ROUNDOFF: f64 = 1e-9;

/// Whether the correlation `rust` is the engine's `python` within
/// [`DOT_PRODUCT_ROUNDOFF`]. A value that is not finite, on either side,
/// never is. For `group_correlations` only.
pub fn correlation_within_roundoff(rust: f64, python: f64) -> bool {
    rust.is_finite() && python.is_finite() && (rust - python).abs() <= DOT_PRODUCT_ROUNDOFF
}

/// A group needs this many members found in the matrix, and this many valid
/// comments, for its correlations to be computed (the engine's `>= 3`).
pub const MIN_GROUP: usize = 3;

/// One participant's entry.
#[derive(Clone, Debug, PartialEq)]
pub struct ParticipantInfo {
    pub pid: Pid,
    pub n_agree: u64,
    pub n_disagree: u64,
    /// Every 0.0 of the participant's row once a NaN is read as 0.0.
    pub n_pass: u64,
    /// `n_agree + n_disagree`.
    pub n_votes: u64,
    /// The last group that names the participant; None for none.
    pub group: Option<ClusterId>,
    /// Per group, in the groups' order.
    pub group_correlations: Vec<(ClusterId, f64)>,
}

/// NumPy's `pairwise_sum` for float64 (`numpy/core/src/umath/loops_utils.h.src`,
/// `DOUBLE_pairwise_sum`): fewer than eight values added in order from 0.0;
/// up to 128 in eight running sums of every eighth value, combined
/// `((r0 + r1) + (r2 + r3)) + ((r4 + r5) + (r6 + r7))`, then the rest added
/// in order; more, split in two at half the count less its remainder by
/// eight, each half summed so, and the two added.
pub fn pairwise_sum(a: &[f64]) -> f64 {
    const BLOCK: usize = 128;
    let n = a.len();
    if n < 8 {
        let mut res = 0.0;
        for x in a {
            res += *x;
        }
        res
    } else if n <= BLOCK {
        let mut r = [0.0_f64; 8];
        r.copy_from_slice(&a[..8]);
        let whole = n - n % 8;
        let mut i = 8;
        while i < whole {
            for (k, rk) in r.iter_mut().enumerate() {
                *rk += a[i + k];
            }
            i += 8;
        }
        let mut res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]));
        for x in &a[whole..] {
            res += *x;
        }
        res
    } else {
        let mut n2 = n / 2;
        n2 -= n2 % 8;
        pairwise_sum(&a[..n2]) + pairwise_sum(&a[n2..])
    }
}

/// NumPy's buffer size (`np.getbufsize()`): the most values its reduction
/// hands one inner loop.
pub const REDUCE_BLOCK: usize = 8192;

/// `np.add.reduce` of a contiguous run of float64 values: from the identity
/// 0.0, the pairwise sum of each block of [`REDUCE_BLOCK`] values added in
/// order (NumPy's add loop for a reduction adds the pairwise sum of what it
/// is handed to the running value). Measured in the Delphi image on widths
/// from 7 to 40,000: every sum, mean and standard deviation of a contiguous
/// run is this; one pairwise sum of the whole run is not, from 8,193 values.
fn reduce_sum(a: &[f64]) -> f64 {
    a.chunks(REDUCE_BLOCK)
        .fold(0.0, |sum, block| sum + pairwise_sum(block))
}

/// `a.mean()`: the reduction divided by the count.
fn mean(a: &[f64]) -> f64 {
    reduce_sum(a) / a.len() as f64
}

/// `a.std()` with `ddof=0` (NumPy's `_var`, then `sqrt`): the mean, each
/// value less it, squared, the reduction of the squares divided by the
/// count, the square root.
fn std(a: &[f64], scratch: &mut Vec<f64>) -> f64 {
    let m = mean(a);
    scratch.clear();
    scratch.extend(a.iter().map(|x| {
        let d = *x - m;
        d * d
    }));
    (reduce_sum(scratch) / a.len() as f64).sqrt()
}

/// `np.add.reduce` along axis 1 of a Fortran-ordered matrix, one row: the
/// axis is not contiguous, so NumPy's reduction adds column after column into
/// the row's running value from the identity 0.0, a sequential sum.
fn row_sum(a: &[f64]) -> f64 {
    let mut s = 0.0;
    for x in a {
        s += *x;
    }
    s
}

/// `P.mean(axis=1)` of the Fortran-ordered `P`, one row.
fn row_mean(a: &[f64]) -> f64 {
    row_sum(a) / a.len() as f64
}

/// `P.std(axis=1)` (`ddof=0`) of the Fortran-ordered `P`, one row: as
/// [`std`], with sequential sums.
fn row_std(a: &[f64], scratch: &mut Vec<f64>) -> f64 {
    let m = row_mean(a);
    scratch.clear();
    scratch.extend(a.iter().map(|x| {
        let d = *x - m;
        d * d
    }));
    (row_sum(scratch) / a.len() as f64).sqrt()
}

/// `np.nan_to_num` of one value: NaN to 0.0, an infinity to the largest
/// finite value of its sign.
fn nan_to_num(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else if x == f64::INFINITY {
        f64::MAX
    } else if x == f64::NEG_INFINITY {
        f64::MIN
    } else {
        x
    }
}

/// `P_centered @ g_centered` in plain written order: `p` is the
/// column-major matrix of `n` participants by `g.len()` valid comments, and
/// each participant's sum is taken column by column from 0.0, each product
/// rounded and then added. The engine's BLAS kernel fuses each step on the
/// recording platform and orders or fuses them otherwise elsewhere; this is
/// the one order written here, so the sums can differ from the engine's in
/// their last bits (the module's note on the dot product).
fn covariance_sums(n: usize, p: &[f64], g: &[f64]) -> Vec<f64> {
    let mut y = vec![0.0_f64; n];
    for (column, gj) in p.chunks_exact(n.max(1)).zip(g) {
        for (yi, pij) in y.iter_mut().zip(column) {
            *yi += *gj * *pij;
        }
    }
    y
}

/// The groups unfolded to participants: each group's id and the
/// participants of the base clusters it names, in its order (a base cluster
/// not given adds nobody), as the engine's `_unfolded_group_clusters`.
fn unfold(groups: &[GroupCluster], base: &[BaseCluster]) -> Vec<(ClusterId, Vec<Pid>)> {
    groups
        .iter()
        .map(|g| {
            let members = g
                .members
                .iter()
                .filter_map(|b| base.iter().find(|c| c.id == *b))
                .flat_map(|c| c.members.iter().copied())
                .collect();
            (g.id, members)
        })
        .collect()
}

/// The engine's `participant_info` for the moderated matrix and the update's
/// group and base clusters. None when there is no group (the engine's `{}`
/// before `_compute_participant_info_optimized` runs).
pub fn participant_info(
    matrix: &Matrix,
    groups: &[GroupCluster],
    base: &[BaseCluster],
) -> Option<Vec<ParticipantInfo>> {
    if groups.is_empty() {
        return None;
    }
    let (n, m) = (matrix.n_rows(), matrix.n_cols());
    let x: Vec<f64> = matrix.values().iter().map(|v| nan_to_num(*v)).collect();
    let row = |i: usize| &x[i * m..(i + 1) * m];
    let unfolded = unfold(groups, base);
    let rows_of: BTreeMap<Pid, usize> = matrix
        .rows()
        .iter()
        .enumerate()
        .map(|(i, p)| (*p, i))
        .collect();
    let index_of = |p: &Pid| rows_of.get(p).copied();
    // ptpt_group_map: the last group naming a participant wins.
    let mut group_of: Vec<Option<ClusterId>> = vec![None; n];
    // group_member_indices: a dict by id, in the groups' order; a repeated id
    // keeps its first place and its last members.
    let mut member_rows: Vec<(ClusterId, Vec<usize>)> = Vec::new();
    for (gid, members) in &unfolded {
        for p in members {
            if let Some(i) = index_of(p) {
                group_of[i] = Some(*gid);
            }
        }
        let rows: Vec<usize> = members.iter().filter_map(index_of).collect();
        match member_rows.iter_mut().find(|(g, _)| g == gid) {
            Some(slot) => slot.1 = rows,
            None => member_rows.push((*gid, rows)),
        }
    }
    let mut scratch = Vec::new();
    let mut correlations: Vec<Vec<f64>> = Vec::with_capacity(member_rows.len());
    for (_, rows) in &member_rows {
        let zeros = vec![0.0; n];
        if rows.len() < MIN_GROUP {
            correlations.push(zeros);
            continue;
        }
        // The group's mean per comment: its rows added in member order from
        // 0.0, divided by their number; and the valid comments.
        let mut sums = vec![0.0_f64; m];
        let mut nonzero = vec![0_usize; m];
        for &i in rows {
            for (j, v) in row(i).iter().enumerate() {
                sums[j] += *v;
                if *v != 0.0 {
                    nonzero[j] += 1;
                }
            }
        }
        let k = rows.len() as f64;
        let valid: Vec<usize> = (0..m).filter(|j| nonzero[*j] >= MIN_GROUP).collect();
        if valid.len() < MIN_GROUP {
            correlations.push(zeros);
            continue;
        }
        let nv = valid.len() as f64;
        let g: Vec<f64> = valid.iter().map(|j| sums[*j] / k).collect();
        let g_mean = mean(&g);
        let g_std = std(&g, &mut scratch);
        if g_std == 0.0 {
            correlations.push(zeros);
            continue;
        }
        let g_centered: Vec<f64> = g.iter().map(|v| *v - g_mean).collect();
        // P_centered, Fortran-ordered as the engine's is: column j (valid
        // comment j) holds every participant's centred value.
        let mut p = vec![0.0_f64; valid.len()];
        let mut p_std = vec![0.0_f64; n];
        let mut centred = vec![0.0_f64; n * valid.len()];
        for i in 0..n {
            let r = row(i);
            for (slot, j) in p.iter_mut().zip(&valid) {
                *slot = r[*j];
            }
            let p_mean = row_mean(&p);
            p_std[i] = row_std(&p, &mut scratch);
            for (c, v) in p.iter().enumerate() {
                centred[c * n + i] = *v - p_mean;
            }
        }
        let cov = covariance_sums(n, &centred, &g_centered);
        let corr = cov
            .iter()
            .zip(&p_std)
            .map(|(cov, p_std)| {
                let cov = *cov / nv;
                let c = if *p_std > 0.0 {
                    cov / (*p_std * g_std)
                } else {
                    0.0
                };
                nan_to_num(c)
            })
            .collect();
        correlations.push(corr);
    }
    let mut out = Vec::new();
    for (i, pid) in matrix.rows().iter().enumerate() {
        let (mut agree, mut disagree, mut pass) = (0_u64, 0_u64, 0_u64);
        for v in row(i) {
            if *v > 0.0 {
                agree += 1;
            } else if *v < 0.0 {
                disagree += 1;
            } else if *v == 0.0 {
                pass += 1;
            }
        }
        if agree + disagree == 0 {
            continue;
        }
        out.push(ParticipantInfo {
            pid: *pid,
            n_agree: agree,
            n_disagree: disagree,
            n_pass: pass,
            n_votes: agree + disagree,
            group: group_of[i],
            group_correlations: member_rows
                .iter()
                .zip(&correlations)
                .map(|((gid, _), c)| (*gid, c[i]))
                .collect(),
        });
    }
    Some(out)
}

fn count(n: u64) -> Json {
    Json::Int(i64::try_from(n).unwrap_or(i64::MAX))
}

/// The value the engine stores: `{pid: {n_agree, n_disagree, n_pass, n_votes,
/// group, group_correlations: {gid: r}}}`, ids as text, in row order.
pub fn to_json(info: &[ParticipantInfo]) -> Json {
    let mut o = Object::new();
    for p in info {
        let mut e = Object::new();
        e.set("n_agree", count(p.n_agree));
        e.set("n_disagree", count(p.n_disagree));
        e.set("n_pass", count(p.n_pass));
        e.set("n_votes", count(p.n_votes));
        e.set("group", p.group.map_or(Json::Null, Json::Int));
        let mut c = Object::new();
        for (gid, r) in &p.group_correlations {
            c.set(&gid.to_string(), Json::Float(*r));
        }
        e.set("group_correlations", Json::Object(c));
        o.set(&p.pid.0.to_string(), Json::Object(e));
    }
    Json::Object(o)
}

#[cfg(test)]
mod tests;
