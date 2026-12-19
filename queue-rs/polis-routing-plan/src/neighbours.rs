//! Each comment's nearest neighbours in one embedding set: exact, by cosine
//! on the renormalised vectors, ties broken by comment id.
//!
//! The vectors arrive as plain numbers (`f32`, as the set stores them,
//! row-major, `dims` per row); nothing here reads a database, a file or a
//! clock. The output is four plain vectors (ids, offsets, targets, weights)
//! in compressed-row form, the form the routing equation's neighbour lists
//! take. Nothing calls this yet.
//!
//! # The definition
//!
//! - A comment's vector `x` is widened to `f64` (exact) and divided by its
//!   `f64` Euclidean norm, the squares summed in index order. A vector whose
//!   norm is zero has no direction: it is left out of the lists, as if it had
//!   no vector, and counted in `refused_zero_norm`.
//! - The similarity of two comments is `c(j, l) = sum_d u_jd * u_ld`, every
//!   `u` computed as above, the products summed in `f64` in index order.
//! - The k nearest of `j` are the first `k` of the other comments under one
//!   total order: `c(j, l)` descending, then comment id ascending. Two
//!   comments with identical vectors are ordered by id.
//! - A set of `n <= k` comments gives each comment its `n - 1` others.
//! - A comment that is not in `ids` (no vector yet, or a zero vector) is in
//!   no list and has no list: its neighbourhood is itself alone.
//! - The weight at rank `r` (1-based) is the rank kernel `exp(-r / 10)`,
//!   never computed here: it is the `f32` constant `RANK_KERNEL_K10[r - 1]`.
//!   For `k < 10` the lists carry the table's first `k` entries. That is a
//!   choice made here, not the kernel `exp(-r / k)`: at `k = 5`, rank 5
//!   weighs `exp(-1/2)` (0.607), where `exp(-r / k)` would give `exp(-1)`
//!   (0.368). A kernel for another `k` would be its own table, written the
//!   same way, and its own rule.
//!
//! # Which comments, and whose choice
//!
//! The lists are built over exactly the comments whose vectors the caller
//! passes; nothing here filters by moderation or by anything else. The
//! intended caller passes the comments participants can be shown, so a
//! moderated-out comment is in no list and is no one's neighbour. That is
//! the caller's choice, made where it reads the vectors, and not baked in.
//!
//! An update trusts that the vectors of the comments it is paired with have
//! not changed since that build: it checks the set's identity (environment,
//! conversation, model, sequence mark, `k`) and that no comment was removed,
//! not the vectors themselves. Re-embedding under the same model id would
//! break that, and must be a full build.
//!
//! # The arithmetic, step by step, and why each width
//!
//! 1. Input: `f32`, as stored. Every value must be finite.
//! 2. Norm: each element widened to `f64` (exact), squared in `f64`, the
//!    squares added in `f64` in index order, then `f64::sqrt` (correctly
//!    rounded). An `f32` square cannot overflow or underflow to zero in
//!    `f64`, so the norm is zero exactly when every element is.
//! 3. A first pass that cannot change the answer: each renormalised vector
//!    (`f64` quotient `x / norm`, rounded once to `f32`) is scored against
//!    every other in `f32`: `f32` products, added in `f32` in index order. Its
//!    error on unit vectors is below `dims * 2^-24` (about 2.3e-5 at 384)
//!    plus the rounding of the inputs; every comment whose first-pass score
//!    is within `NEIGHBOUR_MARGIN` (1e-4, more than twice that bound) of the
//!    row's k-th first-pass score is kept, the comparison made in `f64`. So
//!    the true k nearest are always kept.
//! 4. Reference score of every kept comment: `f64`, as in the definition,
//!    each `u` recomputed from the stored `f32` row and its `f64` norm on the
//!    fly, so no `f64` copy of the set is ever held. Only these scores order
//!    the lists. `f64` addition, multiplication, division and square root are
//!    correctly rounded, so the same inputs give the same bits on arm64 and
//!    x86_64.
//! 5. Order: the definition's total order, compared exactly.
//! 6. Weights: `f32` bit patterns from the table.
//!
//! No multiply-add is fused (Rust never contracts one unless asked), nothing
//! is reassociated, nothing runs on another thread, nothing iterates a hash
//! map. Independent dot products may be computed side by side; each is still
//! its own sum in index order.
//!
//! # Bounds
//!
//! Every allocation is sized from a length checked against `max_nodes` and
//! against overflow before it is made, through `try_reserve_exact`, so a size
//! that cannot be had is a typed refusal, never an abort. The working set of
//! one build is at most `neighbour_build_bytes(n, dims, k)`.
//!
//! # Refusals
//!
//! The crate's closed `SourceRefusal` list carries them:
//! - `TooLarge { what: Limit::Comments }`: more comments than `max_nodes`.
//! - `TooLarge { what: Limit::Reservation }`: a size that does not fit in
//!   `usize` or a `u32` index, or memory that could not be reserved.
//! - `Malformed { key: Key::Projection }`: `dims` 0, `k` 0 or above
//!   `MAX_NEIGHBOUR_K`, a vector length that is not `ids.len() * dims`, or a
//!   value that is NaN or infinite.
//! - `DuplicateComment { key: Key::Tids }`: an id given twice.
//! - `Malformed { key: Key::Tids }`: ids not ascending.

use crate::limits::Limit;
use crate::refusal::{Key, SourceRefusal};
use core::cmp::Ordering;
use polis_routing_equation::CommentId;

/// The rank kernel at k = 10, `exp(-r / 10)` for r = 1..=10, as `f32` bit
/// patterns, computed once and written here; never computed at run time.
pub const RANK_KERNEL_K10: [u32; 10] = [
    0x3f67a36d, 0x3f519857, 0x3f3da643, 0x3f2b9a18, 0x3f1b4598, 0x3f0c7eeb, 0x3efe406e, 0x3ee60e72,
    0x3ed029e6, 0x3ebc5ab2,
];

/// The largest `k` the kernel table covers.
pub const MAX_NEIGHBOUR_K: u16 = 10;

/// How far below a row's k-th first-pass score a comment may score and still
/// be rescored in the reference arithmetic.
pub const NEIGHBOUR_MARGIN: f64 = 1e-4;

/// One set's neighbour lists. Row `i` (for `ids[i]`) is
/// `targets[offsets[i]..offsets[i + 1]]`, indices into `ids`, nearest first,
/// with `weights` beside them.
#[derive(Clone, Debug, PartialEq)]
pub struct NeighbourBuild {
    pub ids: Vec<CommentId>,
    pub offsets: Vec<u32>,
    pub targets: Vec<u32>,
    pub weights: Vec<f32>,
    pub refused_zero_norm: u32,
}

/// Exact cosine k nearest over renormalised vectors (row-major, `dims` per
/// row, ids strictly ascending), ties by id.
pub fn build_neighbours(
    ids: &[CommentId],
    vectors: &[f32],
    dims: u16,
    k: u16,
    max_nodes: u32,
) -> Result<NeighbourBuild, SourceRefusal> {
    let set = UnitSet::new(ids, vectors, dims, k, max_nodes)?;
    let mut work = Work::new(&set)?;
    let mut out = Output::new(&set)?;
    for a in 0..set.m {
        work.rank(&set, a, Pool::All)?;
        out.push_row(&work.chosen)?;
    }
    out.finish(&set)
}

impl NeighbourBuild {
    /// An upper bound, in bytes, on what the lists hold for as long as they
    /// live, with one `Arc` around them: the struct inline and each vector's
    /// capacity. Checked arithmetic; an overflow charges `usize::MAX`.
    pub fn charged_bytes(&self) -> usize {
        self.charge()
            .and_then(|c| usize::try_from(c).ok())
            .unwrap_or(usize::MAX)
    }

    fn charge(&self) -> Option<u64> {
        let mut total = sz::<usize>()
            .checked_mul(2)?
            .checked_add(sz::<NeighbourBuild>())?;
        total = total.checked_add(cap(self.ids.capacity(), sz::<CommentId>())?)?;
        total = total.checked_add(cap(self.offsets.capacity(), sz::<u32>())?)?;
        total = total.checked_add(cap(self.targets.capacity(), sz::<u32>())?)?;
        total.checked_add(cap(self.weights.capacity(), sz::<f32>())?)
    }

    /// How many lists each comment is in (its reverse neighbours), beside
    /// `ids`. The mean is the row length; the tail is what a later choice
    /// about hubs reads. A target out of range is refused as malformed.
    pub fn in_degrees(&self) -> Result<Vec<u32>, SourceRefusal> {
        let n = self.ids.len();
        let mut degrees: Vec<u32> = reserve(n)?;
        degrees.resize(n, 0);
        for &t in &self.targets {
            let slot = usize::try_from(t)
                .ok()
                .and_then(|i| degrees.get_mut(i))
                .ok_or(MALFORMED)?;
            *slot = slot.checked_add(1).ok_or(MALFORMED)?;
        }
        Ok(degrees)
    }
}

/// An upper bound, in bytes, on the working set and output of one build or
/// update over `n` comments: the renormalised `f32` copy, the norms (twice:
/// every row's, then the kept rows'), the kept rows' slices and ids, one row
/// of first-pass scores, the candidate buffer, one `f64` row, the `k`-sized
/// buffers, the index maps and pool of an update and the output. `None`
/// when it does not fit in 64 bits.
pub fn neighbour_build_bytes(n: u32, dims: u16, k: u16) -> Option<u64> {
    let n = u64::from(n);
    let d = u64::from(dims);
    let row = u64::from(k).min(n.saturating_sub(1));
    let parts = [
        n.checked_mul(d)?.checked_mul(sz::<f32>())?,
        n.checked_mul(sz::<f64>())?.checked_mul(2)?,
        n.checked_mul(sz::<&[f32]>())?,
        n.checked_mul(sz::<CommentId>())?.checked_mul(2)?,
        n.checked_mul(sz::<f32>())?,
        n.checked_mul(sz::<(f64, u32)>())?,
        d.checked_mul(sz::<f64>())?,
        u64::from(k).checked_mul(sz::<u32>())?.checked_mul(4)?,
        n.checked_mul(sz::<u32>())?.checked_mul(4)?,
        n.checked_add(1)?.checked_mul(sz::<u32>())?,
        n.checked_mul(row)?.checked_mul(sz::<u32>() + sz::<f32>())?,
    ];
    parts.iter().try_fold(0u64, |acc, p| acc.checked_add(*p))
}

/// What the previous graph was built from, as the caller read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetKey {
    /// The env the set was read from (served or shadow), as named there.
    pub env: String,
    pub zid: u64,
    /// The embedding model's id in the set's row.
    pub model: i32,
    /// The set's highest row sequence number.
    pub seq_mark: i64,
}

/// A previous build, and what the caller knows about its set.
#[derive(Clone, Copy, Debug)]
pub struct PreviousGraph<'a> {
    pub build: &'a NeighbourBuild,
    pub set: &'a SetKey,
    pub k: u16,
    /// Whether the previous graph's set row (env, batch, model) still exists.
    /// A prune deletes rows and sets together, so without it the old rows
    /// may not be in the new set.
    pub set_still_exists: bool,
}

/// Why an update was a full build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rebuilt {
    NoPrevious,
    SetPruned,
    OtherEnv,
    OtherConversation,
    OtherModel,
    SeqMarkLower,
    OtherK,
    /// A comment of the previous lists is not in the new set with a vector.
    NotAnAppend,
    /// The previous lists are not the shape a build gives for their k.
    PreviousMalformed,
}

/// How an update was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildKind {
    Full(Rebuilt),
    /// `appended`: comments in the new lists that were not in the previous
    /// ones. `changed`: previous comments whose list changed.
    Incremental {
        appended: u32,
        changed: u32,
    },
}

/// The pairing rule: an update may merge into the previous graph only when
/// its set still exists, the new set has the same env, conversation and
/// model, its `seq_mark` is at least the old one's, and `k` is the same.
pub fn pairing(previous: &PreviousGraph<'_>, current: &SetKey, k: u16) -> Result<(), Rebuilt> {
    if !previous.set_still_exists {
        return Err(Rebuilt::SetPruned);
    }
    // `ne`, not the operator: the crate's source scan would read this field's
    // name followed by the operator as the environment macro.
    if previous.set.env.ne(&current.env) {
        return Err(Rebuilt::OtherEnv);
    }
    if previous.set.zid != current.zid {
        return Err(Rebuilt::OtherConversation);
    }
    if previous.set.model != current.model {
        return Err(Rebuilt::OtherModel);
    }
    if current.seq_mark < previous.set.seq_mark {
        return Err(Rebuilt::SeqMarkLower);
    }
    if previous.k != k {
        return Err(Rebuilt::OtherK);
    }
    Ok(())
}

/// The lists for the current set, merged from the previous graph when the
/// pairing rule holds, built in full otherwise. Either way the result is
/// `build_neighbours` of the same arguments, bit for bit: for a previous
/// comment the k nearest over the new set are the k nearest of its previous
/// list and the appended comments together; an appended comment is ranked
/// against everything. The rule rests on the set being append-only (no
/// vector replaced), which the caller's pairing facts stand for.
pub fn update_neighbours(
    previous: Option<PreviousGraph<'_>>,
    current: &SetKey,
    ids: &[CommentId],
    vectors: &[f32],
    dims: u16,
    k: u16,
    max_nodes: u32,
) -> Result<(NeighbourBuild, BuildKind), SourceRefusal> {
    let full = |why: Rebuilt| {
        build_neighbours(ids, vectors, dims, k, max_nodes).map(|b| (b, BuildKind::Full(why)))
    };
    let Some(prev) = previous else {
        return full(Rebuilt::NoPrevious);
    };
    if let Err(why) = pairing(&prev, current, k) {
        return full(why);
    }
    let set = UnitSet::new(ids, vectors, dims, k, max_nodes)?;
    let old = prev.build;
    if !previous_well_formed(old, k) {
        return full(Rebuilt::PreviousMalformed);
    }
    // Old index -> new index, by a merge of the two ascending id lists.
    let Some(old_to_new) = map_previous(&set, &old.ids)? else {
        return full(Rebuilt::NotAnAppend);
    };
    let mut is_old: Vec<bool> = reserve(set.m)?;
    is_old.resize(set.m, false);
    for &a in &old_to_new {
        if let Some(slot) = usize::try_from(a).ok().and_then(|i| is_old.get_mut(i)) {
            *slot = true;
        }
    }
    let appended_count = set.m.saturating_sub(old_to_new.len());
    let mut appended: Vec<u32> = reserve(appended_count)?;
    for (a, &was) in is_old.iter().enumerate() {
        if !was {
            appended.push(index(a)?);
        }
    }
    let mut work = Work::new(&set)?;
    let mut out = Output::new(&set)?;
    // The pool of a previous comment: its previous list, mapped, then every
    // appended comment. At most k + appended entries.
    let pool_len = usize::from(k)
        .checked_add(appended.len())
        .ok_or(RESERVATION)?;
    let mut pool: Vec<u32> = reserve(pool_len)?;
    let mut old_row: Vec<u32> = reserve(usize::from(k))?;
    let mut changed: u32 = 0;
    let mut next_old = 0usize;
    for a in 0..set.m {
        if is_old.get(a).copied().unwrap_or(false) {
            pool.clear();
            old_row.clear();
            let start = old.offsets.get(next_old).copied().ok_or(MALFORMED)?;
            let end = old.offsets.get(next_old + 1).copied().ok_or(MALFORMED)?;
            let row = old
                .targets
                .get(
                    usize::try_from(start).map_err(|_| MALFORMED)?
                        ..usize::try_from(end).map_err(|_| MALFORMED)?,
                )
                .ok_or(MALFORMED)?;
            for &t in row {
                let mapped = usize::try_from(t)
                    .ok()
                    .and_then(|i| old_to_new.get(i))
                    .copied()
                    .ok_or(MALFORMED)?;
                old_row.push(mapped);
                pool.push(mapped);
            }
            pool.extend_from_slice(&appended);
            work.rank(&set, a, Pool::List(&pool))?;
            if work.chosen != old_row {
                changed = changed.saturating_add(1);
            }
            next_old += 1;
        } else {
            work.rank(&set, a, Pool::All)?;
        }
        out.push_row(&work.chosen)?;
    }
    let build = out.finish(&set)?;
    let appended = u32::try_from(appended.len()).map_err(|_| RESERVATION)?;
    Ok((build, BuildKind::Incremental { appended, changed }))
}

const MALFORMED: SourceRefusal = SourceRefusal::Malformed {
    key: Key::Projection,
};
const RESERVATION: SourceRefusal = SourceRefusal::TooLarge {
    what: Limit::Reservation,
};

fn sz<T>() -> u64 {
    size_of::<T>() as u64
}

fn cap(capacity: usize, each: u64) -> Option<u64> {
    u64::try_from(capacity).ok()?.checked_mul(each)
}

fn index(i: usize) -> Result<u32, SourceRefusal> {
    u32::try_from(i).map_err(|_| RESERVATION)
}

/// An empty vector with room for exactly `len`, or a refusal.
fn reserve<T>(len: usize) -> Result<Vec<T>, SourceRefusal> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| RESERVATION)?;
    Ok(v)
}

/// The checked, renormalised set: the comments with a direction, their
/// norms, and their unit vectors rounded once to `f32` for the first pass.
struct UnitSet<'a> {
    dims: usize,
    k: usize,
    /// Comments kept (nonzero norm).
    m: usize,
    ids: Vec<CommentId>,
    /// The stored rows of the kept comments, by kept index.
    rows: Vec<&'a [f32]>,
    norms: Vec<f64>,
    unit32: Vec<f32>,
    refused_zero_norm: u32,
    /// Whether the first pass is sound at this width: twice its error bound,
    /// `(dims + 3) * 2^-24` with room for the rounding of the inputs, is below
    /// `NEIGHBOUR_MARGIN`. True up to 835 dimensions (384 is well inside);
    /// above, every comment is rescored, slower and still exact.
    prefilter: bool,
}

impl<'a> UnitSet<'a> {
    fn new(
        ids: &[CommentId],
        vectors: &'a [f32],
        dims: u16,
        k: u16,
        max_nodes: u32,
    ) -> Result<Self, SourceRefusal> {
        if dims == 0 || k == 0 || k > MAX_NEIGHBOUR_K {
            return Err(MALFORMED);
        }
        let n = ids.len();
        if u64::try_from(n).map_err(|_| RESERVATION)? > u64::from(max_nodes) {
            return Err(SourceRefusal::TooLarge {
                what: Limit::Comments,
            });
        }
        index(n)?;
        let d = usize::from(dims);
        if n.checked_mul(d).ok_or(RESERVATION)? != vectors.len() {
            return Err(MALFORMED);
        }
        for pair in ids.windows(2) {
            if let [a, b] = pair {
                match a.cmp(b) {
                    Ordering::Less => {}
                    Ordering::Equal => {
                        return Err(SourceRefusal::DuplicateComment { key: Key::Tids });
                    }
                    Ordering::Greater => return Err(SourceRefusal::Malformed { key: Key::Tids }),
                }
            }
        }
        if vectors.iter().any(|x| !x.is_finite()) {
            return Err(MALFORMED);
        }
        // Norms first, to count the kept rows before reserving for them.
        let mut all_norms: Vec<f64> = reserve(n)?;
        for row in vectors.chunks_exact(d) {
            let mut s = 0.0f64;
            for &x in row {
                let w = f64::from(x);
                s += w * w;
            }
            all_norms.push(s.sqrt());
        }
        let m = all_norms.iter().filter(|&&s| s > 0.0).count();
        let refused_zero_norm = index(n - m)?;
        let mut kept_ids: Vec<CommentId> = reserve(m)?;
        let mut rows: Vec<&'a [f32]> = reserve(m)?;
        let mut norms: Vec<f64> = reserve(m)?;
        let mut unit32: Vec<f32> = reserve(m.checked_mul(d).ok_or(RESERVATION)?)?;
        for ((&id, row), &norm) in ids.iter().zip(vectors.chunks_exact(d)).zip(&all_norms) {
            if norm > 0.0 {
                kept_ids.push(id);
                rows.push(row);
                norms.push(norm);
                for &x in row {
                    unit32.push((f64::from(x) / norm) as f32);
                }
            }
        }
        Ok(Self {
            dims: d,
            k: usize::from(k),
            m,
            ids: kept_ids,
            rows,
            norms,
            unit32,
            refused_zero_norm,
            prefilter: 2.0 * (f64::from(dims) + 3.0) * (f64::from(f32::EPSILON) / 2.0)
                < NEIGHBOUR_MARGIN,
        })
    }

    fn unit(&self, a: usize) -> Option<&[f32]> {
        let start = a.checked_mul(self.dims)?;
        self.unit32.get(start..start.checked_add(self.dims)?)
    }

    /// The reference similarity of `a` (its unit row in `ua`, `f64`) and
    /// `b`, whose unit row is recomputed from its stored row on the fly.
    fn reference(&self, ua: &[f64], b: usize) -> Option<f64> {
        let row = self.rows.get(b)?;
        let norm = *self.norms.get(b)?;
        let mut s = 0.0f64;
        for (&x, &y) in ua.iter().zip(row.iter()) {
            let v = f64::from(y) / norm;
            s += x * v;
        }
        Some(s)
    }
}

/// The first-pass score: `f32` products added in `f32` in index order.
fn dot32(a: &[f32], b: &[f32]) -> f32 {
    let mut s = 0.0f32;
    for (&x, &y) in a.iter().zip(b) {
        s += x * y;
    }
    s
}

/// Eight first-pass scores side by side: eight independent sums, each in
/// index order, the same bits as eight calls of `dot32`.
fn dot32x8(q: &[f32], block: &[f32], dims: usize, out: &mut [f32; 8]) -> bool {
    let mut it = block.chunks_exact(dims);
    let (Some(r0), Some(r1), Some(r2), Some(r3), Some(r4), Some(r5), Some(r6), Some(r7)) = (
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
        it.next(),
    ) else {
        return false;
    };
    let mut acc = [0.0f32; 8];
    let lanes = q
        .iter()
        .zip(r0)
        .zip(r1)
        .zip(r2)
        .zip(r3)
        .zip(r4)
        .zip(r5)
        .zip(r6)
        .zip(r7);
    for ((((((((&x, &y0), &y1), &y2), &y3), &y4), &y5), &y6), &y7) in lanes {
        let [a0, a1, a2, a3, a4, a5, a6, a7] = &mut acc;
        *a0 += x * y0;
        *a1 += x * y1;
        *a2 += x * y2;
        *a3 += x * y3;
        *a4 += x * y4;
        *a5 += x * y5;
        *a6 += x * y6;
        *a7 += x * y7;
    }
    *out = acc;
    true
}

enum Pool<'p> {
    /// Every other comment of the set.
    All,
    /// These kept indices (never the row itself), each once.
    List(&'p [u32]),
}

/// Buffers reused across rows, each sized once from checked lengths.
struct Work {
    scores: Vec<f32>,
    top: Vec<f32>,
    cand: Vec<(f64, u32)>,
    ua: Vec<f64>,
    chosen: Vec<u32>,
}

impl Work {
    fn new(set: &UnitSet<'_>) -> Result<Self, SourceRefusal> {
        let mut scores: Vec<f32> = reserve(set.m)?;
        scores.resize(set.m, 0.0);
        Ok(Self {
            scores,
            top: reserve(set.k)?,
            cand: reserve(set.m)?,
            ua: reserve(set.dims)?,
            chosen: reserve(set.k)?,
        })
    }

    /// Ranks row `a` over `pool`; leaves its list, nearest first, in
    /// `chosen`.
    fn rank(&mut self, set: &UnitSet<'_>, a: usize, pool: Pool<'_>) -> Result<(), SourceRefusal> {
        let Work {
            scores,
            top,
            cand,
            ua,
            chosen,
        } = self;
        let q = set.unit(a).ok_or(MALFORMED)?;
        let d = set.dims;
        let k = set.k;
        // The first pass. For the whole set, `scores[b]` is b's score (the
        // row's own slot is skipped); for a list, `scores[i]` is `list[i]`'s.
        let scored = match pool {
            Pool::All => {
                let block_len = d.checked_mul(8).ok_or(RESERVATION)?;
                let mut blocks = set.unit32.chunks_exact(block_len);
                let (outs, rest) = scores.as_chunks_mut::<8>();
                for (block, out) in (&mut blocks).zip(outs.iter_mut()) {
                    if !dot32x8(q, block, d, out) {
                        return Err(MALFORMED);
                    }
                }
                for (row, out) in blocks.remainder().chunks_exact(d).zip(rest.iter_mut()) {
                    *out = dot32(q, row);
                }
                set.m.saturating_sub(1)
            }
            Pool::List(list) => {
                if list.len() > scores.len() {
                    return Err(MALFORMED);
                }
                for (&b, out) in list.iter().zip(scores.iter_mut()) {
                    let b = usize::try_from(b).map_err(|_| MALFORMED)?;
                    if b == a {
                        return Err(MALFORMED);
                    }
                    *out = dot32(q, set.unit(b).ok_or(MALFORMED)?);
                }
                list.len()
            }
        };
        let scores: &[f32] = scores;
        // The k-th first-pass score, when there are more than k to choose
        // from; otherwise every one is a candidate.
        let threshold = if scored > k && set.prefilter {
            top.clear();
            each_scored(&pool, a, scores, |_, s| {
                insert_top(top, k, s);
                Ok(())
            })?;
            let kth = top.last().copied().ok_or(MALFORMED)?;
            Some(f64::from(kth) - NEIGHBOUR_MARGIN)
        } else {
            None
        };
        // The reference row of `a`, then every kept candidate rescored.
        ua.clear();
        let row_a = set.rows.get(a).ok_or(MALFORMED)?;
        let norm_a = *set.norms.get(a).ok_or(MALFORMED)?;
        for &x in row_a.iter() {
            ua.push(f64::from(x) / norm_a);
        }
        let ua: &[f64] = ua;
        cand.clear();
        each_scored(&pool, a, scores, |b, s| {
            if threshold.is_none_or(|t| f64::from(s) >= t) {
                let c = set.reference(ua, b).ok_or(MALFORMED)?;
                if cand.len() == cand.capacity() {
                    return Err(RESERVATION);
                }
                cand.push((c, index(b)?));
            }
            Ok(())
        })?;
        let take = k.min(cand.len());
        if take < cand.len() {
            cand.select_nth_unstable_by(take, rank_order);
            cand.truncate(take);
        }
        cand.sort_unstable_by(rank_order);
        chosen.clear();
        for &(_, b) in cand.iter() {
            chosen.push(b);
        }
        Ok(())
    }
}

/// Calls `f` with each pooled comment and its first-pass score, in index
/// order for the whole set and in list order for a list.
fn each_scored(
    pool: &Pool<'_>,
    a: usize,
    scores: &[f32],
    mut f: impl FnMut(usize, f32) -> Result<(), SourceRefusal>,
) -> Result<(), SourceRefusal> {
    match pool {
        Pool::All => {
            for (b, &s) in scores.iter().enumerate() {
                if b != a {
                    f(b, s)?;
                }
            }
        }
        Pool::List(list) => {
            for (&b, &s) in list.iter().zip(scores) {
                f(usize::try_from(b).map_err(|_| MALFORMED)?, s)?;
            }
        }
    }
    Ok(())
}

/// Keeps the `k` largest scores seen, descending.
fn insert_top(top: &mut Vec<f32>, k: usize, s: f32) {
    if top.len() == k {
        match top.last() {
            Some(&last) if s > last => {
                top.pop();
            }
            _ => return,
        }
    }
    let at = top.iter().position(|&t| s > t).unwrap_or(top.len());
    top.insert(at, s);
}

/// The definition's total order: reference similarity descending, then
/// index (so id) ascending. The similarities are finite, so `partial_cmp`
/// always answers; `-0.0` and `0.0` compare equal and fall to the id.
fn rank_order(x: &(f64, u32), y: &(f64, u32)) -> Ordering {
    match y.0.partial_cmp(&x.0) {
        Some(Ordering::Equal) | None => x.1.cmp(&y.1),
        Some(o) => o,
    }
}

/// The output, sized once: every row holds `min(k, m - 1)` entries.
struct Output {
    offsets: Vec<u32>,
    targets: Vec<u32>,
    weights: Vec<f32>,
}

impl Output {
    fn new(set: &UnitSet<'_>) -> Result<Self, SourceRefusal> {
        let row = set.k.min(set.m.saturating_sub(1));
        let total = set.m.checked_mul(row).ok_or(RESERVATION)?;
        index(total)?;
        let mut offsets: Vec<u32> = reserve(set.m.checked_add(1).ok_or(RESERVATION)?)?;
        offsets.push(0);
        Ok(Self {
            offsets,
            targets: reserve(total)?,
            weights: reserve(total)?,
        })
    }

    fn push_row(&mut self, chosen: &[u32]) -> Result<(), SourceRefusal> {
        if self.targets.len() + chosen.len() > self.targets.capacity() {
            return Err(RESERVATION);
        }
        for (rank, &b) in chosen.iter().enumerate() {
            let bits = RANK_KERNEL_K10.get(rank).copied().ok_or(MALFORMED)?;
            self.targets.push(b);
            self.weights.push(f32::from_bits(bits));
        }
        self.offsets.push(index(self.targets.len())?);
        Ok(())
    }

    fn finish(self, set: &UnitSet<'_>) -> Result<NeighbourBuild, SourceRefusal> {
        let mut ids: Vec<CommentId> = reserve(set.ids.len())?;
        ids.extend_from_slice(&set.ids);
        Ok(NeighbourBuild {
            ids,
            offsets: self.offsets,
            targets: self.targets,
            weights: self.weights,
            refused_zero_norm: set.refused_zero_norm,
        })
    }
}

/// Whether `old` has the shape a build with this `k` gives: offsets from 0,
/// every row `min(k, n - 1)` long, targets in range, weights beside them.
fn previous_well_formed(old: &NeighbourBuild, k: u16) -> bool {
    let n = old.ids.len();
    let row = usize::from(k).min(n.saturating_sub(1));
    if old.offsets.len() != n + 1 || old.weights.len() != old.targets.len() {
        return false;
    }
    if old.ids.windows(2).any(|w| matches!(w, [a, b] if a >= b)) {
        return false;
    }
    let mut expect = 0usize;
    for &o in &old.offsets {
        if usize::try_from(o).ok() != Some(expect) {
            return false;
        }
        expect += row;
    }
    expect - row == old.targets.len()
        && old
            .targets
            .iter()
            .all(|&t| usize::try_from(t).is_ok_and(|t| t < n))
}

/// Each previous id's index in the new kept ids, or `None` when one is
/// missing.
fn map_previous(
    set: &UnitSet<'_>,
    old_ids: &[CommentId],
) -> Result<Option<Vec<u32>>, SourceRefusal> {
    let mut map: Vec<u32> = reserve(old_ids.len())?;
    let mut new_iter = set.ids.iter().enumerate();
    for id in old_ids {
        loop {
            match new_iter.next() {
                Some((i, nid)) if nid == id => {
                    map.push(index(i)?);
                    break;
                }
                Some((_, nid)) if nid < id => {}
                _ => return Ok(None),
            }
        }
    }
    Ok(Some(map))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_vectors_are_self_only_and_ties_use_comment_ids_at_the_cutoff()
    -> Result<(), SourceRefusal> {
        // A zero row between identical directions must occupy no rank.
        let ids = [2, 7, 11, 30, 41].map(CommentId::new);
        let mut vectors = Vec::new();
        for x in [1.0, 0.0, 2.0, 3.0, 4.0] {
            vectors.push(x);
            vectors.extend([0.0; 383]);
        }
        let lists = build_neighbours(&ids, &vectors, 384, 2, 5)?;
        assert_eq!(lists.ids, [2, 11, 30, 41].map(CommentId::new));
        assert_eq!(lists.refused_zero_norm, 1);
        assert_eq!(lists.offsets, [0, 2, 4, 6, 8]);
        assert_eq!(lists.targets, [1, 2, 0, 2, 0, 1, 0, 1]);
        let bits: Vec<_> = lists.weights.iter().map(|w| w.to_bits()).collect();
        assert_eq!(bits, [0x3f67a36d, 0x3f519857].repeat(4));
        Ok(())
    }

    #[test]
    fn removing_a_hidden_nearest_comment_promotes_the_next_at_full_rank()
    -> Result<(), SourceRefusal> {
        let visible = [2, 13, 19].map(CommentId::new);
        let vectors = [1.0, 0.0, 0.0, 1.0, -1.0, 0.0];
        let wider = build_neighbours(
            &[2, 4, 13, 19].map(CommentId::new),
            &[1.0, 0.0, 1.0, 0.0, 0.0, 1.0, -1.0, 0.0],
            2,
            1,
            4,
        )?;
        let set = SetKey {
            env: "shadow-test".into(),
            zid: 7,
            model: 2,
            seq_mark: 9,
        };
        let previous = PreviousGraph {
            build: &wider,
            set: &set,
            k: 1,
            set_still_exists: true,
        };
        let (updated, kind) = update_neighbours(Some(previous), &set, &visible, &vectors, 2, 1, 4)?;
        assert_eq!(kind, BuildKind::Full(Rebuilt::NotAnAppend));
        assert_eq!(updated, build_neighbours(&visible, &vectors, 2, 1, 4)?);
        assert_eq!(updated.ids, visible);
        assert_eq!(updated.targets, [1, 0, 1]);
        assert!(updated.weights.iter().all(|w| w.to_bits() == 0x3f67a36d));
        Ok(())
    }
}
