//! The Rust writer and participant_info against Python's own bytes and bits
//! (`tests/fixtures/python-bytes/`, made by `make_python_bytes.py` there in
//! the Delphi image): no comparison here writes the Python side with Rust.
//!
//! - **Float text.** `python_float_repr` gives `json.dumps`'s text for every
//!   recorded float: ties between two equally near shortest strings,
//!   subnormals, the largest and smallest exponents, every power of two, the
//!   bounds of the positional form, negative zero, generated bit patterns and
//!   count ratios.
//! - **A decimal tie in `vote_stats`.** One comment with 65,537 agrees and
//!   65,535 disagrees: its `agree_ratio` is exactly halfway between two
//!   16-digit strings, and the whole `vote_stats` text has Python's SHA-256
//!   and length.
//! - **Wide conversations.** `participant_info` on generated conversations
//!   wider than NumPy's 8,192-value reduction block, every correlation the
//!   engine's within the rounding of its one dot product
//!   (`support::correlation_within_roundoff`, at most 1e-9), at one BLAS
//!   thread and at twelve; and on 20 participants by 461 comments the
//!   engine's own values at twelve threads are not its values at one. This
//!   test once held the one-thread correlations to their bits, when the
//!   crate computed the product with a port of the recording platform's BLAS
//!   kernel. The crate carries no port now and adds the product in one
//!   written order, so its last bits are its own; the correlations are held
//!   to that rounding and no wider, and the test prints how many differ in
//!   their bits and the largest difference.
//!
//! The generated votes are typed choices (`VoteChoice`), folded as every
//! other test folds them; no sign is written here and no vote leaves the test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use polis_math_outputs::document::{Json, python_float_repr};
use polis_math_outputs::participant_info::participant_info;
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::vote_stats::vote_stats;
use polis_pca_kmeans::kmeans::Cluster;
use polis_pca_kmeans::{Order, Pid, Tid, Vote, VoteChoice, fold};
use support::fixtures::text as fixture;
use support::sha256::sha256_hex;

fn recording(name: &str) -> Json {
    serde_json::from_str(fixture(&format!("python-bytes/{name}"))).unwrap()
}

fn get<'a>(v: &'a Json, key: &str) -> &'a Json {
    match v {
        Json::Object(o) => o.get(key).unwrap_or_else(|| panic!("no {key}")),
        _ => panic!("not an object looking for {key}"),
    }
}

fn arr(v: &Json) -> &[Json] {
    match v {
        Json::Array(a) => a,
        _ => panic!("not an array: {v:?}"),
    }
}

fn int(v: &Json) -> i64 {
    match v {
        Json::Int(i) => *i,
        _ => panic!("not an integer: {v:?}"),
    }
}

fn text(v: &Json) -> &str {
    match v {
        Json::Str(s) => s,
        _ => panic!("not a string: {v:?}"),
    }
}

fn bits(hex: &str) -> f64 {
    f64::from_bits(u64::from_str_radix(hex, 16).unwrap())
}

#[test]
fn every_recorded_float_is_written_as_python_writes_it() {
    let rec = recording("float-repr.json");
    let cases = arr(get(&rec, "cases"));
    let mut wrong = Vec::new();
    for case in cases {
        let case = arr(case);
        let (hex, python) = (text(&case[0]), text(&case[1]));
        let rust = python_float_repr(bits(hex));
        if rust != python {
            wrong.push(format!("{hex}: rust {rust}, python {python}"));
        }
    }
    println!(
        "float text: {} floats ({} of them ties), {} written otherwise",
        cases.len(),
        int(get(&rec, "ties")),
        wrong.len()
    );
    assert!(
        wrong.is_empty(),
        "{}",
        wrong[..wrong.len().min(20)].join("\n")
    );
    // The read's value, and the forms at their bounds.
    for (x, python) in [
        (65537.0 / 131072.0, "0.5000076293945312"),
        (-0.0, "-0.0"),
        (0.0, "0.0"),
        (f64::from_bits(1), "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (1e16, "1e+16"),
        (1e15, "1000000000000000.0"),
        (1e-4, "0.0001"),
        (1e-5, "1e-05"),
    ] {
        assert_eq!(python_float_repr(x), python);
    }
}

#[test]
fn vote_stats_with_a_decimal_tie_are_python_s_bytes() {
    let rec = recording("vote-stats-tie.json");
    let (n, agrees) = (int(get(&rec, "participants")), int(get(&rec, "agrees")));
    let votes: Vec<Vote> = (0..n)
        .map(|i| Vote {
            pid: Pid(i32::try_from(i).unwrap()),
            tid: Tid(0),
            choice: if i < agrees {
                VoteChoice::Agree
            } else {
                VoteChoice::Disagree
            },
            created: i,
        })
        .collect();
    let stats = vote_stats(&fold_raw(&Order::default(), &votes)).to_json();
    let entry = get(get(&stats, "comment_stats"), "0")
        .to_python_json()
        .unwrap();
    assert_eq!(entry, text(get(&rec, "comment_0")));
    let whole = stats.to_python_json().unwrap();
    let python = get(&rec, "vote_stats");
    assert_eq!(whole.len() as i64, int(get(python, "bytes")));
    assert_eq!(sha256_hex(whole.as_bytes()), text(get(python, "sha256")));
    println!(
        "vote_stats with a tie: {entry}; {} bytes, Python's SHA-256",
        whole.len()
    );
}

/// The generated conversation of `make_python_bytes.py`: participant i
/// agrees with comment j when (37 j + s i) mod 101 < 43, for i < n / 2, and
/// disagrees otherwise; the others the opposite; groups 0 and 1 the halves.
fn generated(
    n: i32,
    k: i32,
    shift: i32,
) -> (
    polis_pca_kmeans::Matrix,
    Vec<polis_pca_kmeans::kmeans::GroupCluster>,
    Vec<polis_pca_kmeans::kmeans::BaseCluster>,
) {
    let h = n / 2;
    let mut votes = Vec::with_capacity(usize::try_from(n * k).unwrap());
    for i in 0..n {
        for j in 0..k {
            let agree = ((37 * j + shift * i) % 101 < 43) != (i >= h);
            votes.push(Vote {
                pid: Pid(i),
                tid: Tid(j),
                choice: if agree {
                    VoteChoice::Agree
                } else {
                    VoteChoice::Disagree
                },
                created: i64::from(i * k + j),
            });
        }
    }
    let matrix = fold(&Order::default(), &votes, &BTreeSet::new());
    let base = |id: i64, pids: std::ops::Range<i32>| Cluster {
        id,
        members: pids.map(Pid).collect(),
        center: [0.0, 0.0],
    };
    let group = |id: i64| Cluster {
        id,
        members: vec![id],
        center: [0.0, 0.0],
    };
    (
        matrix,
        vec![group(0), group(1)],
        vec![base(0, 0..h), base(1, h..n)],
    )
}

/// One recorded case's shape (participants, comments, shift), the engine's
/// BLAS thread count, and its correlations by their bits.
struct EngineCase {
    shape: (i32, i32, i32),
    threads: i64,
    correlations: Vec<u64>,
}

#[test]
fn wide_conversations_have_the_engine_s_correlations_within_the_dot_product_s_rounding() {
    let rec = recording("participant-info-wide.json");
    let (mut one_thread, mut more) = (0, 0);
    // The engine's own correlations of each case, to compare the engine with
    // itself.
    let mut engine: Vec<EngineCase> = Vec::new();
    for case in arr(get(&rec, "cases")) {
        let n = i32::try_from(int(get(case, "participants"))).unwrap();
        let k = i32::try_from(int(get(case, "comments"))).unwrap();
        let shift = i32::try_from(int(get(case, "shift"))).unwrap();
        let threads = int(get(case, "blas_threads"));
        let (matrix, groups, bases) = generated(n, k, shift);
        let info = participant_info(&matrix, &groups, &bases).unwrap();
        let rust: Vec<(i64, i64, f64)> = info
            .iter()
            .flat_map(|p| {
                p.group_correlations
                    .iter()
                    .map(|(g, r)| (i64::from(p.pid.0), *g, *r))
            })
            .collect();
        let python: Vec<(i64, i64, f64)> = arr(get(case, "correlations"))
            .iter()
            .map(|c| {
                let c = arr(c);
                (int(&c[0]), int(&c[1]), bits(text(&c[2])))
            })
            .collect();
        assert_eq!(rust.len(), python.len(), "{n} by {k}");
        let (mut differ, mut largest) = (0, 0.0_f64);
        for (r, p) in rust.iter().zip(&python) {
            assert_eq!((r.0, r.1), (p.0, p.1), "{n} by {k}: participant and group");
            // Not by its bits: the engine's BLAS kernel fuses and orders the
            // product as its platform and thread count do; the crate adds it
            // in one written order.
            assert!(
                support::correlation_within_roundoff(r.2, p.2),
                "{n} by {k} at {threads} thread(s): participant {} group {}: rust {:?}, python {:?}",
                r.0,
                r.1,
                r.2,
                p.2
            );
            differ += usize::from(r.2.to_bits() != p.2.to_bits());
            largest = largest.max((r.2 - p.2).abs());
        }
        println!(
            "participant_info {n} participants by {k} comments, the engine at {threads} BLAS thread(s): {differ} of {} correlations differ in their bits, largest difference {largest:e}",
            rust.len()
        );
        engine.push(EngineCase {
            shape: (n, k, shift),
            threads,
            correlations: python.iter().map(|p| p.2.to_bits()).collect(),
        });
        if threads == 1 {
            one_thread += 1;
        } else {
            more += 1;
        }
    }
    assert_eq!((one_thread, more), (4, 1));
    // The engine's own values change with its thread count: the product is
    // split by columns between threads (OpenBLAS's dgemv_thread_n). Every
    // correlation of the case recorded at more than one thread differs in its
    // bits from the same case's at one thread.
    let many = engine.iter().find(|c| c.threads != 1).unwrap();
    let one = engine
        .iter()
        .find(|c| c.shape == many.shape && c.threads == 1)
        .unwrap();
    let (many, one) = (&many.correlations, &one.correlations);
    assert_eq!(many.len(), one.len());
    assert!(
        many.iter().zip(one).all(|(m, o)| m != o),
        "the engine at more threads stores other bits than at one"
    );
}
