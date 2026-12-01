//! The crate's own `exp`, `ln`, `1 - e^(-x)` and geometric mean against a
//! reference computed in 60-digit decimal arithmetic
//! (`fixtures/basic-math-1/make_reference.py`), and the properties the
//! nearby-importance term needs of them: exactly 0 at 0, non-decreasing on
//! a grid and at the reduction boundaries (not between every pair of
//! adjacent doubles: one such fall is kept as a test), the same bits
//! everywhere.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use polis_routing_equation::basic_math::{exp, geomean, ln, one_minus_exp_neg};
use serde_json::Value;

type Unary = fn(f64) -> f64;

/// The stated bound for every function (the geometric mean of up to 30
/// factors included): within this many units
/// in the last place of the correctly rounded value.
const ULPS: u64 = 4;
/// The geometric mean of more than 30 factors (to the parameters' ceiling of
/// 1000 groups) adds up that many logarithms of the mantissas, so it is held
/// to twice the bound.
const MANY_ULPS: u64 = 8;

fn f(hex: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(hex.as_str().unwrap(), 16).unwrap())
}

fn ulps(a: f64, b: f64) -> u64 {
    assert!(a >= 0.0 && b >= 0.0, "{a} {b}");
    a.to_bits().abs_diff(b.to_bits())
}

fn reference() -> Value {
    serde_json::from_str(include_str!("fixtures/basic-math-1/reference.json")).unwrap()
}

fn fnv1a(h: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *h ^= u64::from(*b);
        *h = h.wrapping_mul(0x0100_0000_01b3);
    }
}

#[test]
fn every_function_is_within_its_bound_of_the_decimal_reference() {
    let r = reference();
    let one: [(&str, Unary); 3] = [
        ("one_minus_exp_neg", one_minus_exp_neg),
        ("exp", exp),
        ("ln", ln),
    ];
    for (name, func) in one {
        let cases = r[name].as_array().unwrap();
        assert!(cases.len() > 100, "{name}");
        let mut worst = 0;
        for c in cases {
            let (x, want) = (f(&c[0]), f(&c[1]));
            let d = ulps(func(x), want);
            assert!(
                d <= ULPS,
                "{name}({x:e}) = {:e}, reference {want:e}: {d} ulps",
                func(x)
            );
            worst = worst.max(d);
        }
        println!("{name}: {} cases, worst {worst} ulps", cases.len());
    }
    let cases = r["geomean"].as_array().unwrap();
    let mut worst = 0;
    for c in cases {
        let fs: Vec<f64> = c[0].as_array().unwrap().iter().map(f).collect();
        let want = f(&c[1]);
        let d = ulps(geomean(&fs), want);
        let bound = if fs.len() <= 30 { ULPS } else { MANY_ULPS };
        assert!(d <= bound, "geomean of {} factors: {d} ulps", fs.len());
        worst = worst.max(d);
    }
    println!("geomean: {} cases, worst {worst} ulps", cases.len());
}

#[test]
fn zero_gives_exactly_zero_and_one_gives_exactly_one() {
    assert_eq!(one_minus_exp_neg(0.0).to_bits(), 0);
    assert_eq!(one_minus_exp_neg(-0.0).to_bits(), 0);
    assert_eq!(exp(0.0), 1.0);
    assert_eq!(ln(1.0).to_bits(), 0);
    assert_eq!(geomean(&[1.0, 1.0]), 1.0);
    assert_eq!(geomean(&[1.0; 7]), 1.0);
    assert_eq!(geomean(&[3.0]), 3.0);
    assert_eq!(one_minus_exp_neg(40.0), 1.0);
    assert!(one_minus_exp_neg(5e-324) > 0.0);
}

/// Non-decreasing on these points: a dense grid over [0, 41], 4,000
/// consecutive doubles at each point where the reduction changes its
/// multiple of ln 2, and consecutive doubles from 0. Not between every pair
/// of adjacent doubles (the next test).
#[test]
fn one_minus_exp_neg_and_exp_and_ln_never_decrease_on_the_grid_and_boundaries() {
    let mut points: Vec<f64> = (0..=2_000_000)
        .map(|i| f64::from(i) * (41.0 / 2e6))
        .collect();
    for k in 0..60 {
        let edge = (f64::from(k) + 0.5) * std::f64::consts::LN_2;
        let b = edge.to_bits();
        points.extend((b - 2000..b + 2000).map(f64::from_bits));
    }
    points.extend((0..4000u64).map(f64::from_bits));
    points.sort_by(f64::total_cmp);
    for w in points.windows(2) {
        assert!(
            one_minus_exp_neg(w[0]) <= one_minus_exp_neg(w[1]),
            "1-e^-x at {:e}",
            w[0]
        );
        if w[1] <= 15.0 {
            assert!(exp(w[0]) <= exp(w[1]), "exp at {:e}", w[0]);
        }
        assert!(ln(1.0 + w[0]) <= ln(1.0 + w[1]), "ln at {:e}", w[0]);
    }
}

/// Not exactly non-decreasing: below about 0.347 the series can step back
/// one unit in the last place between adjacent doubles. One such pair, kept
/// so the docs' claim stays what is true; a mark moves the argument by
/// thousands of units, far beyond it.
#[test]
fn one_minus_exp_neg_can_fall_one_unit_between_adjacent_doubles() {
    let x = f64::from_bits(0x3fce_d723_0ccf_ce3f);
    let next = f64::from_bits(0x3fce_d723_0ccf_ce40);
    let (a, b) = (one_minus_exp_neg(x), one_minus_exp_neg(next));
    assert_eq!(a.to_bits(), 0x3fcb_6802_1fb7_6545);
    assert_eq!(b.to_bits(), 0x3fcb_6802_1fb7_6544);
    assert!(b < a);
}

/// Every output over the reference's inputs, by its bits, pinned: equal on
/// macOS arm64, Linux arm64 and Linux x86_64, because only basic operations
/// are used.
#[test]
fn the_outputs_are_the_same_bits_everywhere() {
    let r = reference();
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for (name, func) in [
        ("one_minus_exp_neg", one_minus_exp_neg as Unary),
        ("exp", exp),
        ("ln", ln),
    ] {
        for c in r[name].as_array().unwrap() {
            fnv1a(&mut h, &func(f(&c[0])).to_bits().to_le_bytes());
        }
    }
    for c in r["geomean"].as_array().unwrap() {
        let fs: Vec<f64> = c[0].as_array().unwrap().iter().map(f).collect();
        fnv1a(&mut h, &geomean(&fs).to_bits().to_le_bytes());
    }
    println!("basic math outputs digest {h:#018x}");
    assert_eq!(h, 0x796d_afc7_b93a_277a);
}
