//! The PCA: imputation, centring, the power iteration with deflation, the
//! cold-start draws, and the participants' projections.
//!
//! This is the main math's PCA in one written order of arithmetic, so the
//! same matrix and start vectors give the same bits on every machine. Each
//! step follows the Python engine's arithmetic-ordered PCA (the order that
//! commit 7699a207a introduced into `delphi/polismath/pca_kmeans_rep/pca.py`;
//! commit 89268496c later put BLAS back into its power step) operation for
//! operation:
//!
//! 1. **Imputation.** A missing vote (NaN) is replaced by its column's mean
//!    over the observed cells, `sum / count`, one IEEE division; a column
//!    with no observed cell has mean 0.0. The observed values are the fold's
//!    −1.0, 0.0 and +1.0, so the sum is an exact integer in any order.
//! 2. **Centre.** `center[j] = ((D[0,j] + D[1,j]) + ... + D[n-1,j]) * (1.0 / n)`:
//!    seeded with row 0 (not +0.0), then multiplied by the reciprocal. The
//!    centred matrix is `D[i,j] - center[j]`.
//! 3. **Components.** `max(1, min(2, rows, columns))` of them, each by power
//!    iteration: `product = Xᵀ(X·v)` (each row's dot with `v`, then each
//!    column's dot with those, both sequential from +0.0), the eigenvalue
//!    `sqrt(product·product)`; a zero eigenvalue returns the product itself;
//!    otherwise `normed = product * (1.0 / eigval)`, returned after at most
//!    101 products or as soon as the eigenvalue equals the previous one
//!    exactly. No sign is normalised.
//! 4. **Deflation** before the second component:
//!    `X[i,j] - (row_dot(X_i, pc1) * (1.0 / pc1·pc1)) * pc1[j]`, or `X`
//!    unchanged when `pc1·pc1` is 0.0.
//! 5. **Start vectors.** Component `k` starts from `start_vectors[k]` (the
//!    previous update's components) when it exists and is not all zero; a
//!    shorter one is padded with 1.0 for the columns added since, a longer
//!    one is cut. Otherwise it is cold: `Generator(PCG64(SeedSequence(42)))`
//!    created fresh for each call, `random(m)` for each cold component in
//!    component order (so if both are cold the second takes draws m..2m−1;
//!    if only the second is cold it takes draws 0..m−1).
//! 6. **Projections** ([`project`]): for participant `i`, the dot of
//!    `x[i,j] - center[j]` (or +0.0 where `i` did not vote on `j`) with each
//!    component, sequential from +0.0, times `sqrt(m / seen)`, where `seen`
//!    is the number of cells `i` has a value in (passes and moderated-out
//!    zeros count; at least 1) and `m / seen` is first rounded to 16
//!    significant decimal digits, half to even, then to the nearest f64.
//!
//! Every product is rounded before it is added (no fused multiply-add),
//! nothing is threaded, nothing calls BLAS. The only function from outside
//! this crate's arithmetic is `f64::sqrt`, which IEEE 754 requires to be
//! correctly rounded. The decimal rounding and its conversion to f64 are
//! integer arithmetic in this file.
//!
//! The matrix holds semantic votes (agree +1.0), as the fold makes it; this
//! module reads no stored vote and compares no value with a vote's sign.

use crate::fold::Matrix;
use crate::order;

/// The number of components the main math computes.
pub const N_COMPS: usize = 2;

/// The power iteration's budget: up to `ITERS + 1` products.
pub const ITERS: u32 = 100;

/// The seed of the cold-start generator (`np.random.default_rng(42)`).
pub const COLD_SEED: u32 = 42;

/// A PCA result: the column means and the unit components, each one value
/// per column of the matrix, in the matrix's column order.
///
/// It carries only the centre and the components. The column order (which
/// comment each value belongs to) stays with the [`Matrix`] they were
/// computed from (`matrix.cols()`, and `matrix.order()` for the next fold);
/// whoever stores or serves a result takes the two together. The axis is
/// the semantic one, agree = +1, with no sign normalised. When the Python
/// engine writes its document (`delphi/polismath/conversation/conversation.py`,
/// through `emit_axis`) it negates the centre, the comment projections, the
/// base clusters' `x` and `y` and the group clusters' centres, and it writes
/// the components unchanged; reading a document back, it restores the
/// centre's sign only. Whoever serialises this result does the same, through
/// polis-contracts' vote module, never here.
///
/// The next update's start vectors are these components exactly as
/// returned. Never negate them, and never seed a warm start from negated
/// components: the power iteration is odd in its start vector and negation
/// is exact, so negated start vectors give negated components bit for bit,
/// mirrored projections, and carried clusters on the wrong side.
///
/// They must also be carried exactly to the bit. The power iteration stops
/// when its eigenvalue estimate repeats exactly (`==`), and the estimate
/// settles in its last bit while the vector is still about 1e-8 from its
/// limit; so one bit changed in a start vector can change the step at which
/// it stops, and the components then differ in about the eighth digit, not
/// only the last. Components that pass through JSON must be read back
/// correctly rounded (serde_json's `float_roundtrip`, which this crate
/// enables).
#[derive(Clone, Debug, PartialEq)]
pub struct Pca {
    /// The column means of the imputed matrix.
    pub center: Vec<f64>,
    /// `max(1, min(2, rows, columns))` components, one row each. They are
    /// the next update's start vectors.
    pub comps: Vec<Vec<f64>>,
}

/// The PCA of `matrix`, warm-started from `start_vectors` (the previous
/// update's [`Pca::comps`], in the previous update's column order, which
/// the fold keeps as a prefix of this one's; empty for a cold start).
///
/// A matrix with no row or no column gives the engine's empty result: a
/// centre of `max(columns, 1)` zeros and two components of as many zeros.
pub fn pca(matrix: &Matrix, start_vectors: &[Vec<f64>]) -> Pca {
    let (n, m) = (matrix.n_rows(), matrix.n_cols());
    if n == 0 || m == 0 {
        let width = m.max(1);
        return Pca {
            center: vec![0.0; width],
            comps: vec![vec![0.0; width]; N_COMPS],
        };
    }
    let mut data = impute(matrix.values(), n, m);
    let center = center_from_first_row(&data, n, m);
    for row in data.chunks_exact_mut(m) {
        for (value, c) in row.iter_mut().zip(&center) {
            *value -= *c;
        }
    }
    let n_comps = n.min(m).clamp(1, N_COMPS);
    let mut draws = Pcg64::numpy_default_rng(COLD_SEED);
    let mut comps: Vec<Vec<f64>> = Vec::with_capacity(n_comps);
    for k in 0..n_comps {
        let start = match start_vectors.get(k) {
            Some(previous) if previous.iter().any(|x| *x != 0.0) => fit_start(previous, m),
            _ => draws.random(m),
        };
        let pc = power_iteration(&data, m, start);
        if k + 1 < n_comps {
            deflate(&mut data, m, &pc);
        }
        comps.push(pc);
    }
    Pca { center, comps }
}

/// Each participant's position on the two components, in the matrix's row
/// order (step 6 above). `pca` must be [`pca`]'s result for this matrix.
/// With fewer than two components (a matrix of one row or one column), or
/// no row or column, every position is `[0.0, 0.0]`.
pub fn project(matrix: &Matrix, pca: &Pca) -> Vec<[f64; 2]> {
    let (n, m) = (matrix.n_rows(), matrix.n_cols());
    if n == 0 || m == 0 || pca.comps.len() < N_COMPS {
        return vec![[0.0, 0.0]; n];
    }
    let mut centred = vec![0.0_f64; m];
    let mut out = Vec::with_capacity(n);
    for row in matrix.values().chunks_exact(m) {
        let mut seen: usize = 0;
        for ((c, x), mean) in centred.iter_mut().zip(row).zip(&pca.center) {
            if x.is_nan() {
                *c = 0.0;
            } else {
                *c = *x - *mean;
                seen += 1;
            }
        }
        let p1 = order::dot(&centred, &pca.comps[0]);
        let p2 = order::dot(&centred, &pca.comps[1]);
        let scale = sixteen_digit_ratio(m, seen.max(1)).sqrt();
        out.push([p1 * scale, p2 * scale]);
    }
    out
}

/// Row-major copy of `values` with each NaN replaced by its column's mean
/// over the observed cells (0.0 for a column with none).
fn impute(values: &[f64], n: usize, m: usize) -> Vec<f64> {
    let mut sums = vec![0.0_f64; m];
    let mut counts = vec![0_usize; m];
    for row in values.chunks_exact(m) {
        for ((sum, count), x) in sums.iter_mut().zip(counts.iter_mut()).zip(row) {
            if !x.is_nan() {
                *sum += *x;
                *count += 1;
            }
        }
    }
    let means: Vec<f64> = sums
        .iter()
        .zip(&counts)
        .map(|(sum, count)| {
            if *count == 0 {
                0.0
            } else {
                *sum / count_as_f64(*count)
            }
        })
        .collect();
    let mut data = Vec::with_capacity(n * m);
    for row in values.chunks_exact(m) {
        for (x, mean) in row.iter().zip(&means) {
            data.push(if x.is_nan() { *mean } else { *x });
        }
    }
    data
}

/// The column means as the engine takes them: row 0, plus row 1, ..., plus
/// row n−1, in order, then times `1.0 / n`.
fn center_from_first_row(data: &[f64], n: usize, m: usize) -> Vec<f64> {
    let mut center = data[..m].to_vec();
    for row in data.chunks_exact(m).skip(1) {
        for (c, x) in center.iter_mut().zip(row) {
            *c += *x;
        }
    }
    let reciprocal = 1.0 / count_as_f64(n);
    for c in &mut center {
        *c *= reciprocal;
    }
    center
}

/// A previous component as this update's start vector: padded with 1.0 for
/// columns added since, or cut to `m` (columns are never removed, so the
/// cut is defensive).
fn fit_start(previous: &[f64], m: usize) -> Vec<f64> {
    let mut start: Vec<f64> = previous.iter().take(m).copied().collect();
    start.resize(m, 1.0);
    start
}

/// `r[i] = row_i · v`, sequential from +0.0.
fn row_dot(data: &[f64], m: usize, v: &[f64]) -> Vec<f64> {
    data.chunks_exact(m).map(|row| order::dot(row, v)).collect()
}

/// `Xᵀ(X·v)`: the row dots, then for each column `j` the chain
/// `((+0.0 + r[0]*x[0,j]) + r[1]*x[1,j]) + ...` in row order.
fn xtxr(data: &[f64], m: usize, v: &[f64]) -> Vec<f64> {
    let r = row_dot(data, m, v);
    let mut out = vec![0.0_f64; m];
    for (row, ri) in data.chunks_exact(m).zip(&r) {
        for (o, x) in out.iter_mut().zip(row) {
            let product = *ri * *x;
            *o += product;
        }
    }
    out
}

/// The first eigenvector of `XᵀX` by power iteration from `start` (not
/// normalised first).
fn power_iteration(data: &[f64], m: usize, start: Vec<f64>) -> Vec<f64> {
    let mut vec = start;
    let mut remaining = ITERS;
    let mut last = 0.0_f64;
    loop {
        let product = xtxr(data, m, &vec);
        let eigval = order::dot(&product, &product).sqrt();
        if eigval == 0.0 {
            return product;
        }
        let reciprocal = 1.0 / eigval;
        let normed: Vec<f64> = product.iter().map(|p| *p * reciprocal).collect();
        if remaining == 0 || eigval == last {
            return normed;
        }
        remaining -= 1;
        vec = normed;
        last = eigval;
    }
}

/// Removes the direction `pc` from every row of `data`, in place:
/// `x[i,j] - (row_dot(x_i, pc) * (1.0 / pc·pc)) * pc[j]`; nothing when
/// `pc·pc` is 0.0.
fn deflate(data: &mut [f64], m: usize, pc: &[f64]) {
    let denom = order::dot(pc, pc);
    if denom == 0.0 {
        return;
    }
    let reciprocal = 1.0 / denom;
    for row in data.chunks_exact_mut(m) {
        let coeff = order::dot(row, pc) * reciprocal;
        for (x, p) in row.iter_mut().zip(pc) {
            let product = coeff * *p;
            *x -= product;
        }
    }
}

/// A count as f64: exact, since every count here is far below 2^53.
fn count_as_f64(count: usize) -> f64 {
    match u32::try_from(count) {
        Ok(small) => f64::from(small),
        Err(_) => u64_as_f64(count as u64),
    }
}

/// u64 to f64, round to nearest; exact below 2^53.
#[allow(clippy::cast_precision_loss)]
fn u64_as_f64(value: u64) -> f64 {
    value as f64
}

/// `m / s`, rounded to 16 significant decimal digits, half to even (the
/// Clojure engine's ratio-to-double through Java's DECIMAL64, which the
/// Python engine reproduces with `decimal`), then to the nearest f64 (as
/// Python's `float(Decimal)` does). Integer arithmetic throughout.
///
/// Domain: `1 <= s <= m < 2^53`, so the quotient is in `[1, 2^53)`. Outside
/// it (which `project` never asks for) the plain quotient `m / s` is given.
pub fn sixteen_digit_ratio(m: usize, s: usize) -> f64 {
    let (m, s) = (m as u64, s as u64);
    if s == 0 || s > m || m >= 1 << 53 {
        return u64_as_f64(m) / u64_as_f64(s);
    }
    // Scale the numerator by 10^k until the quotient has 16 digits:
    // 10^15 <= (m * 10^k) / s < 10^16. The quotient is at least 1 and
    // below 2^53 < 10^16, so k is between 0 and 15.
    let (digits, pow10) = sixteen_digits(m, s);
    nearest_f64(digits, pow10)
}

/// `m / s` as `digits / pow10`: `digits` the quotient's 16 significant
/// decimal digits, rounded half to even, and `pow10` a power of ten, for
/// `1 <= s <= m < 2^53`.
fn sixteen_digits(m: u64, s: u64) -> (u128, u128) {
    const LOW: u128 = 1_000_000_000_000_000; // 10^15
    let (mut num, den) = (u128::from(m), u128::from(s));
    let mut pow10: u128 = 1;
    while num / den < LOW {
        num *= 10;
        pow10 *= 10;
    }
    let mut digits = num / den;
    let rest = num % den;
    if 2 * rest > den || (2 * rest == den && digits % 2 == 1) {
        digits += 1;
    }
    (digits, pow10)
}

/// The f64 nearest to `n / d` (ties to even), for `1 <= n / d < 2^53`,
/// `n <= 10^16` and `d <= 10^15`.
fn nearest_f64(n: u128, d: u128) -> f64 {
    const TOP: u128 = 1 << 53;
    // The largest e in 0..=52 with floor(n * 2^e / d) < 2^53; that quotient
    // is then at least 2^52, a 53-bit significand.
    let mut e: u32 = 52;
    let mut q = (n << e) / d;
    while q >= TOP && e > 0 {
        e -= 1;
        q = (n << e) / d;
    }
    let r = (n << e) % d;
    if 2 * r > d || (2 * r == d && q % 2 == 1) {
        q += 1;
    }
    let mut scale = f64::from_bits(u64::from(1023 - e) << 52); // 2^-e, exact
    if q == TOP {
        q = TOP / 2;
        scale *= 2.0;
    }
    // q < 2^53 and the scale is a power of two: both exact, so the product
    // is exact.
    u64_as_f64(q as u64) * scale
}

/// numpy's default generator, `Generator(PCG64(SeedSequence(seed)))`, for
/// the one thing the PCA draws from it: `random()`, uniform in [0, 1).
///
/// The seed is mixed into 128 bits of state and 128 of increment exactly as
/// numpy's `SeedSequence` does (a pool of four 32-bit words), and the
/// generator is PCG64: a 128-bit linear congruential step, then XSL-RR to
/// 64 bits. `random()` is `(next_u64 >> 11) * 2^-53`. All integer
/// arithmetic, wrapping, as numpy's C code does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pcg64 {
    state: u128,
    inc: u128,
}

/// PCG64's 128-bit multiplier.
const PCG_MULTIPLIER: u128 = 0x2360_ED05_1FC6_5DA4_4385_DF64_9FCC_F645;

// numpy's SeedSequence constants (numpy/random/bit_generator.pyx).
const INIT_A: u32 = 0x43b0_d7e5;
const MULT_A: u32 = 0x931e_8875;
const INIT_B: u32 = 0x8b51_f9dd;
const MULT_B: u32 = 0x58f3_8ded;
const MIX_MULT_L: u32 = 0xca01_f9dd;
const MIX_MULT_R: u32 = 0x4973_f715;
const XSHIFT: u32 = 16;
const POOL_SIZE: usize = 4;

fn hashmix(value: u32, hash_const: &mut u32) -> u32 {
    let mut value = value ^ *hash_const;
    *hash_const = hash_const.wrapping_mul(MULT_A);
    value = value.wrapping_mul(*hash_const);
    value ^ (value >> XSHIFT)
}

fn mix(x: u32, y: u32) -> u32 {
    let result = MIX_MULT_L
        .wrapping_mul(x)
        .wrapping_sub(MIX_MULT_R.wrapping_mul(y));
    result ^ (result >> XSHIFT)
}

/// `SeedSequence(seed).generate_state(4, np.uint64)` for a seed below 2^32
/// (one entropy word, no spawn key).
fn seed_sequence_words(seed: u32) -> [u64; 4] {
    let entropy = [seed];
    let mut pool = [0_u32; POOL_SIZE];
    let mut hash_const = INIT_A;
    for (i, slot) in pool.iter_mut().enumerate() {
        let word = entropy.get(i).copied().unwrap_or(0);
        *slot = hashmix(word, &mut hash_const);
    }
    for i_src in 0..POOL_SIZE {
        for i_dst in 0..POOL_SIZE {
            if i_src != i_dst {
                let h = hashmix(pool[i_src], &mut hash_const);
                pool[i_dst] = mix(pool[i_dst], h);
            }
        }
    }
    let mut hash_const = INIT_B;
    let mut state32 = [0_u32; 8];
    for (i, slot) in state32.iter_mut().enumerate() {
        let mut value = pool[i % POOL_SIZE] ^ hash_const;
        hash_const = hash_const.wrapping_mul(MULT_B);
        value = value.wrapping_mul(hash_const);
        *slot = value ^ (value >> XSHIFT);
    }
    let mut words = [0_u64; 4];
    for (k, word) in words.iter_mut().enumerate() {
        *word = u64::from(state32[2 * k]) | (u64::from(state32[2 * k + 1]) << 32);
    }
    words
}

impl Pcg64 {
    /// `np.random.default_rng(seed)` for a seed below 2^32.
    pub fn numpy_default_rng(seed: u32) -> Self {
        let w = seed_sequence_words(seed);
        let initstate = (u128::from(w[0]) << 64) | u128::from(w[1]);
        let initseq = (u128::from(w[2]) << 64) | u128::from(w[3]);
        let mut rng = Pcg64 {
            state: 0,
            inc: (initseq << 1) | 1,
        };
        rng.step();
        rng.state = rng.state.wrapping_add(initstate);
        rng.step();
        rng
    }

    fn step(&mut self) {
        self.state = self
            .state
            .wrapping_mul(PCG_MULTIPLIER)
            .wrapping_add(self.inc);
    }

    /// The next 64 bits (`pcg64_next64`): step, then XSL-RR.
    pub fn next_u64(&mut self) -> u64 {
        self.step();
        let high = (self.state >> 64) as u64;
        let low = self.state as u64;
        let rotation = (self.state >> 122) as u32;
        (high ^ low).rotate_right(rotation)
    }

    /// One `Generator.random()` draw: `(next_u64 >> 11) * 2^-53`, exact.
    pub fn next_f64(&mut self) -> f64 {
        const TWO_POW_MINUS_53: f64 = 1.0 / 9_007_199_254_740_992.0;
        u64_as_f64(self.next_u64() >> 11) * TWO_POW_MINUS_53
    }

    /// `Generator.random(len)`: `len` draws in order.
    pub fn random(&mut self, len: usize) -> Vec<f64> {
        (0..len).map(|_| self.next_f64()).collect()
    }
}

#[cfg(test)]
mod tests;
