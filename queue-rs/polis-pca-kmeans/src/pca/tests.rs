#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use super::*;
use crate::{Order, Pid, Tid, Vote, VoteChoice, fold};
use VoteChoice::{Agree, Disagree, Pass};

fn v(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

/// A small matrix with missing cells: 5 participants, 4 comments.
fn small() -> Matrix {
    let votes = [
        v(1, 10, Agree, 1),
        v(1, 11, Disagree, 2),
        v(2, 10, Agree, 3),
        v(2, 12, Pass, 4),
        v(3, 11, Agree, 5),
        v(3, 13, Disagree, 6),
        v(4, 10, Disagree, 7),
        v(4, 11, Agree, 8),
        v(4, 12, Agree, 9),
        v(5, 13, Agree, 10),
        v(5, 12, Disagree, 11),
    ];
    fold(&Order::default(), &votes, &BTreeSet::new())
}

fn bits(p: &Pca) -> (Vec<u64>, Vec<Vec<u64>>) {
    (
        p.center.iter().map(|x| x.to_bits()).collect(),
        p.comps
            .iter()
            .map(|c| c.iter().map(|x| x.to_bits()).collect())
            .collect(),
    )
}

#[test]
fn pca_projection_ratio_is_sixteen_digit_half_even() {
    let parse = |s: &str| s.parse::<f64>().unwrap();
    // 5/3 to 16 digits is 1.666666666666667, a different f64 from 5.0/3.0.
    assert_eq!(sixteen_digit_ratio(5, 3), parse("1.666666666666667"));
    assert_ne!(sixteen_digit_ratio(5, 3), 5.0 / 3.0);
    // Exact ties at the 17th digit: 65537/65536 = 1.0000152587890625 keeps
    // the even 2; 65539/65536 = 1.0000457763671875 rounds the odd 7 up.
    assert_eq!(
        sixteen_digit_ratio(65537, 65536),
        parse("1.000015258789062")
    );
    assert_eq!(
        sixteen_digit_ratio(65539, 65536),
        parse("1.000045776367188")
    );
    // Both ties are exact f64s, so the decimal rounding is what moved them.
    assert_ne!(sixteen_digit_ratio(65537, 65536), 65537.0 / 65536.0);
    assert_eq!(sixteen_digit_ratio(102, 102), 1.0);
    assert_eq!(sixteen_digit_ratio(102, 1), 102.0);
    assert_eq!(sixteen_digit_ratio(125, 4), 31.25);
    // The conversion to f64 against Rust's own correctly rounded parser,
    // for every ratio of a matrix up to 600 columns.
    let mut differ_from_division = 0;
    for m in 1..=600_u64 {
        for s in 1..=m {
            let (digits, pow10) = sixteen_digits(m, s);
            let k = pow10.ilog10();
            let text = format!("{digits}e-{k}");
            let ours = sixteen_digit_ratio(m as usize, s as usize);
            assert_eq!(ours.to_bits(), parse(&text).to_bits(), "{m}/{s}");
            if ours != (m as f64) / (s as f64) {
                differ_from_division += 1;
            }
        }
    }
    // The decimal step matters: many ratios are not the plain quotient.
    assert!(differ_from_division > 1000, "{differ_from_division}");
}

#[test]
fn pca_projection_ratio_digits_are_the_nearest_sixteen() {
    // The decimal step by its definition, apart from how it is computed:
    // 16 significant digits, |m * 10^k - digits * s| <= s / 2, and on an
    // exact tie the even neighbour.
    for m in 1..=600_u64 {
        for s in 1..=m {
            let (digits, pow10) = sixteen_digits(m, s);
            assert!(
                (1_000_000_000_000_000..=10_000_000_000_000_000).contains(&digits),
                "{m}/{s}"
            );
            let (exact, ours) = (u128::from(m) * pow10, digits * u128::from(s));
            let twice_error = 2 * exact.abs_diff(ours);
            assert!(twice_error <= u128::from(s), "{m}/{s}");
            if twice_error == u128::from(s) {
                assert_eq!(digits % 2, 0, "{m}/{s}");
            }
        }
    }
    // A tie from a denominator with more twos than fives, at the 17th digit:
    // 2000000000000001 / 2000000000000000 = 1.0000000000000005 exactly. Half
    // to even keeps 1.0; the plain quotient is 1 + 2^-51.
    let (m, s) = (2_000_000_000_000_001_usize, 2_000_000_000_000_000_usize);
    assert_eq!(sixteen_digit_ratio(m, s), 1.0);
    assert_eq!(2_000_000_000_000_001.0_f64 / 2e15, 1.0 + 2.0_f64.powi(-51));
}

#[test]
fn pca_warm_start_pads_new_columns_with_one() {
    assert_eq!(fit_start(&[0.5, -0.25], 4), vec![0.5, -0.25, 1.0, 1.0]);
    assert_eq!(fit_start(&[0.5, -0.25, 0.125], 2), vec![0.5, -0.25]);
    let m = small();
    let short = vec![vec![0.3, -0.7], vec![0.1, 0.2, -0.4]];
    let padded = vec![vec![0.3, -0.7, 1.0, 1.0], vec![0.1, 0.2, -0.4, 1.0]];
    assert_eq!(bits(&pca(&m, &short)), bits(&pca(&m, &padded)));
}

#[test]
fn pca_cold_components_take_consecutive_draws() {
    let m = small();
    let width = m.n_cols();
    let mut rng = Pcg64::numpy_default_rng(COLD_SEED);
    let first = rng.random(width);
    let second = rng.random(width);
    // Both cold: the first takes draws 0..m, the second m..2m.
    let cold = pca(&m, &[]);
    assert_eq!(
        bits(&cold),
        bits(&pca(&m, &[first.clone(), second.clone()]))
    );
    // An all-zero start vector is missing: the same as cold.
    let zeros = vec![vec![0.0; width], vec![-0.0; width]];
    assert_eq!(bits(&cold), bits(&pca(&m, &zeros)));
    // Only the second cold: it takes draws 0..m.
    let warm_first = vec![vec![0.5, 0.5, -0.5, 0.25]];
    assert_eq!(
        bits(&pca(&m, &warm_first)),
        bits(&pca(&m, &[warm_first[0].clone(), first]))
    );
}

#[test]
fn pca_is_the_same_bits_when_run_again() {
    let m = small();
    let a = pca(&m, &[]);
    let b = pca(&m, &[]);
    assert_eq!(bits(&a), bits(&b));
    let pa: Vec<[u64; 2]> = project(&m, &a)
        .iter()
        .map(|p| [p[0].to_bits(), p[1].to_bits()])
        .collect();
    let pb: Vec<[u64; 2]> = project(&m, &b)
        .iter()
        .map(|p| [p[0].to_bits(), p[1].to_bits()])
        .collect();
    assert_eq!(pa, pb);
    assert_eq!(a.comps.len(), 2);
    for c in &a.comps {
        let norm = order::dot(c, c).sqrt();
        assert!((norm - 1.0).abs() < 1e-12, "{norm}");
    }
}

#[test]
fn pca_of_one_row_has_one_component_and_zero_projections() {
    let votes = [v(1, 10, Agree, 1), v(1, 11, Disagree, 2)];
    let m = fold(&Order::default(), &votes, &BTreeSet::new());
    let p = pca(&m, &[]);
    assert_eq!(p.comps.len(), 1);
    // One row: the centred matrix is zero, so the product is zero and is
    // returned as it is.
    assert!(p.comps[0].iter().all(|x| *x == 0.0));
    assert_eq!(project(&m, &p), vec![[0.0, 0.0]]);
}

#[test]
fn pca_of_an_empty_matrix_is_the_engines_empty_result() {
    let m = fold(&Order::default(), &[], &BTreeSet::new());
    let p = pca(&m, &[]);
    assert_eq!(p.center, vec![0.0]);
    assert_eq!(p.comps, vec![vec![0.0], vec![0.0]]);
    assert!(project(&m, &p).is_empty());
}

#[test]
fn pca_with_no_variance_returns_zero_components() {
    // Every participant votes the same way: nothing varies, eigenvalue 0.
    let votes = [
        v(1, 10, Agree, 1),
        v(1, 11, Agree, 2),
        v(2, 10, Agree, 3),
        v(2, 11, Agree, 4),
    ];
    let m = fold(&Order::default(), &votes, &BTreeSet::new());
    let p = pca(&m, &[]);
    assert_eq!(p.comps.len(), 2);
    assert!(p.comps.iter().flatten().all(|x| *x == 0.0));
    assert_eq!(project(&m, &p), vec![[0.0, 0.0], [0.0, 0.0]]);
}

#[test]
fn pca_draws_are_one_stream() {
    // The generator's first outputs are checked against numpy's recorded
    // draws in tests/pca_witness.rs; here, that the stream is a stream.
    let mut a = Pcg64::numpy_default_rng(COLD_SEED);
    let mut b = Pcg64::numpy_default_rng(COLD_SEED);
    let x = a.random(10);
    let mut y = b.random(4);
    y.extend(b.random(6));
    assert_eq!(x, y);
    assert!(x.iter().all(|d| (0.0..1.0).contains(d)));
}
