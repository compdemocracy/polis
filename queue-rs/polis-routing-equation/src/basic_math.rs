//! `exp`, `ln` and `1 - e^(-x)` from the basic operations alone, so that a
//! term that needs them gives the same bits on every platform.
//!
//! The platform's `exp` and `ln` are not correctly rounded and differ between
//! math libraries (and between builds of one library for two processors), so
//! a value computed with them is not the same bits everywhere. The functions
//! here use only addition, subtraction, multiplication, division, `floor`,
//! `sqrt` and exact scaling by a power of two, each correctly rounded by IEEE
//! 754, in one written order; nothing is fused (the crate's source scan
//! refuses `mul_add`). So the result is a function of the input's bits alone.
//!
//! Accuracy, tested against a reference computed in 60-digit decimal
//! arithmetic (`tests/fixtures/basic-math-1/`): `exp`, `ln` and
//! `1 - e^(-x)` within 4 units in the last place of the correctly rounded
//! value over the ranges the term uses, and the geometric mean of up to 30
//! factors within 4 as well (of 1000, the parameters' ceiling, within 8).
//! `one_minus_exp_neg(0) = 0` exactly. It is non-decreasing to within one
//! unit in the last place, not exactly: between some adjacent doubles below
//! about 0.347 (for example from 0x3fced7230ccfce3f to the next double) it
//! falls by one unit, and `geomean` can fall by one unit as one factor rises
//! by one. Over any step a mark can make (far above the 4-unit error) both
//! rise; the tests sample this on a grid and at the reduction boundaries.

/// ln 2 in two parts: the high part has its low 21 bits zero, so `n * LN2_HI`
/// is exact for |n| < 2^20; the sum of the parts is ln 2 to about 2^-86.
const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
const INV_LN2: f64 = std::f64::consts::LOG2_E;

/// 2^k for an integer k in [-1022, 1023], exactly.
fn pow2(k: i64) -> f64 {
    debug_assert!((-1022..=1023).contains(&k));
    f64::from_bits(((k + 1023) as u64) << 52)
}

/// e^r - 1 for |r| <= 0.35, by its Taylor series to r^15 / 15!, in Horner
/// form from the highest term. The first omitted term is below 2^-60 of the
/// result. Exactly 0 at 0 (with the sign of r).
fn expm1_small(r: f64) -> f64 {
    // 1/k for k = 15 down to 2: the series is r(1 + r/2(1 + r/3(1 + ...))).
    let mut p = 1.0;
    let mut k = 15.0;
    while k >= 2.0 {
        p = 1.0 + (r / k) * p;
        k -= 1.0;
    }
    r * p
}

/// n and r with x = n ln 2 + r, |r| <= about 0.347, for |x| <= 700.
fn reduce(x: f64) -> (i64, f64) {
    let n = (x * INV_LN2 + 0.5).floor();
    let r = (x - n * LN2_HI) - n * LN2_LO;
    (n as i64, r)
}

/// e^x for -700 <= x <= 700.
pub fn exp(x: f64) -> f64 {
    debug_assert!((-700.0..=700.0).contains(&x));
    let (n, r) = reduce(x);
    pow2(n) * (1.0 + expm1_small(r))
}

/// 1 - e^(-x) for x >= 0: exactly 0 at 0, rising to exactly 1 for x >= 40
/// (where e^(-x) is below half a unit in the last place of 1).
pub fn one_minus_exp_neg(x: f64) -> f64 {
    debug_assert!(x >= 0.0);
    if x >= 40.0 {
        return 1.0;
    }
    let (n, r) = reduce(x);
    if n == 0 {
        // x below about 0.347: no cancellation, e^(-x) - 1 directly.
        return 0.0 - expm1_small(-r);
    }
    1.0 - pow2(-n) * (1.0 + expm1_small(-r))
}

/// y = 2^e m with m in [1/sqrt 2, sqrt 2], for 1 <= y < 2^1023, as e and
/// ln m; ln m = 2 atanh s, s = (m - 1) / (m + 1), |s| <= 0.1716, by its
/// series to s^25 / 25, Horner from the highest term.
fn ln_parts(y: f64) -> (i64, f64) {
    debug_assert!((1.0..f64::MAX).contains(&y));
    let bits = y.to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > std::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let s2 = s * s;
    let mut p = 0.0;
    let mut k = 25.0;
    while k >= 3.0 {
        p = (p + 1.0 / k) * s2;
        k -= 2.0;
    }
    (e, 2.0 * s + 2.0 * s * p)
}

/// ln y for 1 <= y < 2^1023.
pub fn ln(y: f64) -> f64 {
    let (e, ln_m) = ln_parts(y);
    let e = e as f64;
    e * LN2_HI + (e * LN2_LO + ln_m)
}

/// The geometric mean of factors, each in [1, 2^1000), at most 2^20 of
/// them: for one factor the factor; for two, `sqrt` of their product; for G
/// more, e to the mean of their logarithms, kept in two parts so that no
/// rounding happens at the size of the logarithm itself. With each factor
/// 2^e m (as `ln` splits it), E the sum of the e and T the sum of the ln m in
/// the order given, the mean is q ln 2 + y with E = q G + r (0 <= r < G) and
/// y = (r ln 2 + T) / G, and the result is 2^q e^y, the scaling exact.
pub fn geomean(factors: &[f64]) -> f64 {
    match factors {
        [] => 1.0,
        [a] => *a,
        [a, b] => (a * b).sqrt(),
        _ => {
            let (mut big, mut small) = (0i64, 0.0f64);
            for f in factors {
                let (e, ln_m) = ln_parts(*f);
                big += e;
                small += ln_m;
            }
            let g = factors.len() as i64;
            let (q, r) = (big.div_euclid(g), big.rem_euclid(g) as f64);
            let y = (r * LN2_HI + (r * LN2_LO + small)) / g as f64;
            pow2(q) * exp(y)
        }
    }
}
