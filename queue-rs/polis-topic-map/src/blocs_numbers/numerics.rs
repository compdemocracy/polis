//! Bounded arithmetic for this report only. Missing cells are NaN internally;
//! every external float is checked before reaching this module.
use super::RULE;

#[derive(Clone, Debug)]
pub(super) struct Matrix {
    pub n: usize,
    pub m: usize,
    pub x: Vec<f64>,
}
impl Matrix {
    pub fn at(&self, i: usize, j: usize) -> f64 {
        self.x[i * self.m + j]
    }
    pub fn rows(&self, rows: &[usize]) -> Self {
        Self {
            n: rows.len(),
            m: self.m,
            x: rows
                .iter()
                .flat_map(|&i| self.x[i * self.m..(i + 1) * self.m].iter().copied())
                .collect(),
        }
    }
}

/// SplitMix64 with rejection sampling, including the shuffle algorithm in the
/// versioned recipe. No platform RNG, hash-map order or thread scheduling.
pub(super) struct Random(pub u64);
impl Random {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn shuffle<T>(&mut self, a: &mut [T]) {
        for i in (1..a.len()).rev() {
            let bound = (i + 1) as u64;
            let zone = u64::MAX - u64::MAX % bound;
            let j = loop {
                let x = self.next();
                if x < zone {
                    break (x % bound) as usize;
                }
            };
            a.swap(i, j);
        }
    }
}
pub(super) fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
pub(super) fn mean(a: &[f64]) -> f64 {
    a.iter().sum::<f64>() / a.len().max(1) as f64
}
pub(super) fn stats(v: &Matrix, j: usize) -> (usize, f64, f64) {
    let a: Vec<_> = (0..v.n)
        .map(|i| v.at(i, j))
        .filter(|x| x.is_finite())
        .collect();
    let mu = mean(&a);
    (
        a.len(),
        mu,
        a.iter().map(|x| (x - mu).powi(2)).sum::<f64>() / a.len().max(1) as f64,
    )
}

#[derive(Clone, Debug)]
pub(super) struct Pca {
    pub means: Vec<f64>,
    pub axes: Vec<Vec<f64>>,
}
impl Pca {
    /// Column-mean imputation, symmetric covariance, 64 power products per
    /// component with double reorthogonalisation. Zero-rank axes stay zero.
    /// This bounded report approximation does not change the live math PCA.
    pub fn fit(v: &Matrix, k: usize) -> Self {
        let means: Vec<_> = (0..v.m).map(|j| stats(v, j).1).collect();
        let mut cov = vec![0.0; v.m * v.m];
        let mut row = vec![0.0; v.m];
        for i in 0..v.n {
            for j in 0..v.m {
                row[j] = if v.at(i, j).is_finite() {
                    v.at(i, j) - means[j]
                } else {
                    0.0
                };
            }
            for a in 0..v.m {
                for b in 0..=a {
                    cov[a * v.m + b] += row[a] * row[b];
                }
            }
        }
        for a in 0..v.m {
            for b in 0..a {
                cov[b * v.m + a] = cov[a * v.m + b];
            }
        }
        let mut axes: Vec<Vec<f64>> = Vec::new();
        let mut rng = Random(RULE.pca_seed);
        for _ in 0..k {
            let mut a: Vec<_> = (0..v.m)
                .map(|_| (rng.next() >> 11) as f64 / ((1u64 << 53) as f64) - 0.5)
                .collect();
            for _ in 0..RULE.pca_iterations {
                let mut b: Vec<_> = cov.chunks_exact(v.m).map(|r| dot(r, &a)).collect();
                for _ in 0..2 {
                    for old in &axes {
                        let p = dot(&b, old);
                        for (x, y) in b.iter_mut().zip(old) {
                            *x -= p * y;
                        }
                    }
                }
                let length = dot(&b, &b).sqrt();
                if length <= 1e-10 {
                    a.fill(0.0);
                    break;
                }
                for x in &mut b {
                    *x /= length;
                }
                a = b;
            }
            canonical_sign(&mut a);
            axes.push(a);
        }
        Self { means, axes }
    }
    /// Predictor scores exclude the target and every embedding near-copy.
    /// All centring and loadings were fitted on the training side only.
    pub fn scores(&self, v: &Matrix, excluded: &[usize]) -> Vec<Vec<f64>> {
        let mut keep = vec![true; v.m];
        for &j in excluded {
            keep[j] = false;
        }
        (0..v.n)
            .map(|i| {
                let seen = (0..v.m)
                    .filter(|&j| keep[j] && v.at(i, j).is_finite())
                    .count();
                let scale =
                    ((keep.iter().filter(|x| **x).count() as f64) / seen.max(1) as f64).sqrt();
                self.axes
                    .iter()
                    .map(|axis| {
                        (0..v.m)
                            .filter(|&j| keep[j] && v.at(i, j).is_finite())
                            .map(|j| (v.at(i, j) - self.means[j]) * axis[j])
                            .sum::<f64>()
                            * scale
                    })
                    .collect()
            })
            .collect()
    }
}
fn canonical_sign(a: &mut [f64]) {
    let anchor = a
        .iter()
        .enumerate()
        .max_by(|(i, x), (j, y)| x.abs().total_cmp(&y.abs()).then(j.cmp(i)))
        .map(|(i, _)| i);
    if anchor.is_some_and(|i| a[i] < 0.0) {
        for x in a {
            *x = -*x;
        }
    }
}

/// SPD solve, with an explicit failure instead of a non-finite output.
fn solve(a: &[f64], b: &[f64]) -> Option<Vec<f64>> {
    let n = b.len();
    let mut l = vec![0.0; n * n];
    for i in 0..n {
        for j in 0..=i {
            let x = a[i * n + j] - (0..j).map(|k| l[i * n + k] * l[j * n + k]).sum::<f64>();
            l[i * n + j] = if i == j {
                if x <= 1e-12 || !x.is_finite() {
                    return None;
                }
                x.sqrt()
            } else {
                x / l[j * n + j]
            };
        }
    }
    let mut x = b.to_vec();
    for i in 0..n {
        x[i] = (x[i] - (0..i).map(|j| l[i * n + j] * x[j]).sum::<f64>()) / l[i * n + i];
    }
    for i in (0..n).rev() {
        x[i] = (x[i] - (i + 1..n).map(|j| l[j * n + i] * x[j]).sum::<f64>()) / l[i * n + i];
    }
    x.iter().all(|x| x.is_finite()).then_some(x)
}

pub(super) struct Regression {
    center: Vec<f64>,
    scale: Vec<f64>,
    beta: Vec<f64>,
    intercept: f64,
}
impl Regression {
    /// Intercept is unpenalized; predictors use training-only standardization.
    pub fn fit(scores: &[Vec<f64>], v: &Matrix, j: usize, k: usize) -> Option<Self> {
        let rows: Vec<_> = (0..v.n).filter(|&i| v.at(i, j).is_finite()).collect();
        if rows.len() < 8 {
            return None;
        }
        let n = rows.len() as f64;
        let center: Vec<_> = (0..k)
            .map(|q| rows.iter().map(|&i| scores[i][q]).sum::<f64>() / n)
            .collect();
        let scale: Vec<_> = (0..k)
            .map(|q| {
                (rows
                    .iter()
                    .map(|&i| (scores[i][q] - center[q]).powi(2))
                    .sum::<f64>()
                    / n)
                    .sqrt()
                    .max(1e-9)
            })
            .collect();
        let intercept = rows.iter().map(|&i| v.at(i, j)).sum::<f64>() / n;
        let mut a = vec![0.0; k * k];
        let mut b = vec![0.0; k];
        for &i in &rows {
            let x: Vec<_> = (0..k)
                .map(|q| (scores[i][q] - center[q]) / scale[q])
                .collect();
            for p in 0..k {
                b[p] += x[p] * (v.at(i, j) - intercept);
                for q in 0..k {
                    a[p * k + q] += x[p] * x[q];
                }
            }
        }
        for q in 0..k {
            a[q * k + q] += 2.0 + 0.02 * n;
        }
        Some(Self {
            center,
            scale,
            beta: solve(&a, &b)?,
            intercept,
        })
    }
    pub fn predict(&self, score: &[f64]) -> f64 {
        self.intercept
            + (0..self.beta.len())
                .map(|q| self.beta[q] * (score[q] - self.center[q]) / self.scale[q])
                .sum::<f64>()
    }
}

/// Train a two-dimensional fit once. Applied to held-out rows without fitting
/// their means, loadings or coefficients. Null generation below preserves each
/// column's exact agree/disagree/pass totals and every missing cell.
pub(super) struct TwoDimensional {
    pca: Pca,
    regressions: Vec<Option<Regression>>,
}
impl TwoDimensional {
    pub fn fit(v: &Matrix) -> Self {
        let pca = Pca::fit(v, 2);
        let scores = pca.scores(v, &[]);
        let regressions = (0..v.m)
            .map(|j| Regression::fit(&scores, v, j, 2))
            .collect();
        Self { pca, regressions }
    }
    pub fn fitted(&self, v: &Matrix) -> Matrix {
        let scores = self.pca.scores(v, &[]);
        Matrix {
            n: v.n,
            m: v.m,
            x: (0..v.n)
                .flat_map(|i| {
                    let scores = &scores;
                    (0..v.m).map(move |j| {
                        self.regressions[j]
                            .as_ref()
                            .map_or(self.pca.means[j], |r| r.predict(&scores[i]))
                    })
                })
                .collect(),
        }
    }
    pub fn residuals(&self, v: &Matrix) -> Matrix {
        let f = self.fitted(v);
        Matrix {
            n: v.n,
            m: v.m,
            x: v.x.iter().zip(f.x).map(|(x, p)| x - p).collect(),
        }
    }
}
pub(super) fn null_world(v: &Matrix, fitted: &Matrix, seed: u64) -> Matrix {
    let mut rng = Random(seed);
    let mut out = v.clone();
    for j in 0..v.m {
        let rows: Vec<_> = (0..v.n).filter(|&i| v.at(i, j).is_finite()).collect();
        let mut residual: Vec<_> = rows.iter().map(|&i| v.at(i, j) - fitted.at(i, j)).collect();
        rng.shuffle(&mut residual);
        let mut rank: Vec<_> = rows
            .iter()
            .zip(residual)
            .map(|(&i, r)| (i, fitted.at(i, j) + r, rng.next()))
            .collect();
        rank.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0)));
        let mut values: Vec<_> = rows.iter().map(|&i| v.at(i, j)).collect();
        values.sort_by(f64::total_cmp);
        for ((i, _, _), x) in rank.into_iter().zip(values) {
            out.x[i * v.m + j] = x;
        }
    }
    out
}

pub(super) fn correlation(v: &Matrix, a: usize, b: usize) -> f64 {
    let pairs: Vec<_> = (0..v.n)
        .filter_map(|i| {
            let x = v.at(i, a);
            let y = v.at(i, b);
            (x.is_finite() && y.is_finite()).then_some((x, y))
        })
        .collect();
    if pairs.len() < 15 {
        return 0.0;
    }
    let n = pairs.len() as f64;
    let mx = pairs.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pairs.iter().map(|p| p.1).sum::<f64>() / n;
    let cov = pairs.iter().map(|(x, y)| (x - mx) * (y - my)).sum::<f64>();
    let den = (pairs.iter().map(|(x, _)| (x - mx).powi(2)).sum::<f64>()
        * pairs.iter().map(|(_, y)| (y - my).powi(2)).sum::<f64>())
    .sqrt();
    if den <= 1e-12 {
        0.0
    } else {
        (cov / den).clamp(-1.0, 1.0)
    }
}

/// Pairwise-deletion correlation matrices need not be PSD. Jacobi chooses the
/// largest algebraic eigenvalue, not the largest-magnitude power eigenvalue.
pub(super) fn leading_eigenvector(mut a: Vec<f64>, n: usize) -> Vec<f64> {
    let mut u = vec![0.0; n * n];
    for i in 0..n {
        u[i * n + i] = 1.0;
    }
    for _ in 0..RULE.orientation_sweeps {
        for p in 0..n {
            for q in p + 1..n {
                let off = a[p * n + q];
                if off.abs() < 1e-12 {
                    continue;
                }
                let tau = (a[q * n + q] - a[p * n + p]) / (2.0 * off);
                let t =
                    if tau >= 0.0 { 1.0 } else { -1.0 } / (tau.abs() + (1.0 + tau * tau).sqrt());
                let c = 1.0 / (1.0 + t * t).sqrt();
                let s = t * c;
                let app = a[p * n + p];
                let aqq = a[q * n + q];
                a[p * n + p] = app - t * off;
                a[q * n + q] = aqq + t * off;
                a[p * n + q] = 0.0;
                a[q * n + p] = 0.0;
                for r in 0..n {
                    if r != p && r != q {
                        let x = a[r * n + p];
                        let y = a[r * n + q];
                        a[r * n + p] = c * x - s * y;
                        a[p * n + r] = a[r * n + p];
                        a[r * n + q] = s * x + c * y;
                        a[q * n + r] = a[r * n + q];
                    }
                    let x = u[r * n + p];
                    let y = u[r * n + q];
                    u[r * n + p] = c * x - s * y;
                    u[r * n + q] = s * x + c * y;
                }
            }
        }
    }
    let k = (0..n)
        .max_by(|&i, &j| a[i * n + i].total_cmp(&a[j * n + j]).then(j.cmp(&i)))
        .unwrap_or(0);
    let mut out: Vec<_> = (0..n).map(|i| u[i * n + k]).collect();
    canonical_sign(&mut out);
    out
}
