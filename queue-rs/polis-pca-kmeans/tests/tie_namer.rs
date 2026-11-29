//! The tie namer's own tests: the pinned last-bit tie (sixteen identical
//! rows, their sequential mean one bit away, and a carried singleton exactly
//! at the row) is named a tie; differences it must not name a tie are not.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use polis_pca_kmeans::kmeans::{ClusterId, Point, clojure_hash_map_key_order};
use support::tie_namer::{Arithmetic, Verdict, distance, dot2, name, nearest, scan_order};

/// The row: the point sixteen identical vote rows share.
fn x() -> Point {
    [
        f64::from_bits(0xc007_a6e9_2c32_c062),
        f64::from_bits(0x4007_43b0_0a9e_a744),
    ]
}

/// Their sequential mean, which moves x in the last places.
fn mean_of_sixteen() -> Point {
    let x = x();
    let mut s = [0.0_f64, 0.0_f64];
    for _ in 0..16 {
        s[0] += x[0];
        s[1] += x[1];
    }
    [s[0] / 16.0, s[1] / 16.0]
}

#[test]
fn the_pinned_example_differs_only_in_the_arithmetic() {
    let (x, mean) = (x(), mean_of_sixteen());
    assert_eq!(mean[0].to_bits(), 0xc007_a6e9_2c32_c061);
    assert_eq!(mean[1].to_bits(), 0x4007_43b0_0a9e_a742);
    assert_eq!(distance(&x, &x, Arithmetic::Unfused), 0.0);
    assert_eq!(distance(&x, &x, Arithmetic::Fused), 0.0);
    assert_eq!(
        distance(&x, &mean, Arithmetic::Unfused),
        8.429369702178807e-8
    );
    assert_eq!(distance(&x, &mean, Arithmetic::Fused), 0.0);
}

#[test]
fn the_pinned_example_is_named_a_tie() {
    let (x, mean) = (x(), mean_of_sixteen());
    // Scan order: the carried singleton (id 0), then the mean (id 1). The
    // unfused arithmetic gives the singleton its exact 0.0; the fused one
    // ties at 0.0 and the later centre, the mean, takes the row.
    let centres = [(0, x), (1, mean)];
    assert_eq!(nearest(&x, &centres, Arithmetic::Unfused), 0);
    assert_eq!(nearest(&x, &centres, Arithmetic::Fused), 1);
    let verdict = name(&x, &centres, 1);
    println!("{verdict}");
    assert!(verdict.is_tie(), "{verdict}");
    let Verdict::Tie {
        unfused_choice,
        recorded_choice,
    } = verdict
    else {
        unreachable!()
    };
    assert_eq!((unfused_choice.id, recorded_choice.id), (0, 1));
    assert_eq!(recorded_choice.unfused, 8.429369702178807e-8);
    assert_eq!(recorded_choice.fused, 0.0);
    // The unfused choice agrees with itself.
    assert_eq!(name(&x, &centres, 0), Verdict::Agrees);
}

#[test]
fn a_far_centre_is_not_a_tie() {
    let row: Point = [0.1, 0.1];
    let centres = [(0, [0.0, 0.0]), (1, [5.0, 5.0])];
    let verdict = name(&row, &centres, 1);
    println!("{verdict}");
    assert!(
        matches!(verdict, Verdict::NotATie { .. }),
        "a recording that takes the far centre must not be named a tie: {verdict}"
    );
}

#[test]
fn a_recording_the_fused_replay_does_not_reproduce_is_not_a_tie() {
    // An exact tie in both arithmetics (two centres mirrored about the row):
    // both take the later centre, so a recording that took the earlier one
    // is not explained by the arithmetic, however close the distances.
    let row: Point = [1.0, 2.0];
    let centres = [(3, [0.0, 2.0]), (4, [2.0, 2.0])];
    assert_eq!(nearest(&row, &centres, Arithmetic::Unfused), 4);
    assert_eq!(nearest(&row, &centres, Arithmetic::Fused), 4);
    let verdict = name(&row, &centres, 3);
    assert!(matches!(verdict, Verdict::NotATie { .. }), "{verdict}");
    // And a recorded centre that is not among the centres.
    assert!(matches!(name(&row, &centres, 9), Verdict::NotATie { .. }));
}

#[test]
fn the_unfused_dot_is_the_librarys_order_and_the_fused_one_differs_only_in_the_last_bits() {
    let a: Point = [0.1, 0.2];
    let b: Point = [0.3, 0.7];
    let unfused: f64 = 0.1 * 0.3 + 0.2 * 0.7;
    assert_eq!(
        dot2(&a, &b, Arithmetic::Unfused).to_bits(),
        unfused.to_bits()
    );
    let fused = dot2(&a, &b, Arithmetic::Fused);
    assert!((fused - unfused).abs() <= 2.0 * f64::EPSILON * unfused.abs());
}

#[test]
fn the_scan_order_above_eight_centres_is_the_clojure_hash_map_order() {
    let ids: Vec<ClusterId> = (0..12).map(|i| i * 7 + 1).collect();
    let scan = scan_order(&ids);
    let in_scan: Vec<ClusterId> = scan.iter().map(|&i| ids[i]).collect();
    assert_eq!(in_scan, clojure_hash_map_key_order(&ids));
    assert_eq!(scan_order(&ids[..8]), (0..8).collect::<Vec<_>>());
}
