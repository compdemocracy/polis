//! The PCA against the Python engine's arrays on the public vw votes
//! (tests/fixtures/vw-pca; README, "Test fixtures", says where each file
//! came from). Two updates, as the engine ran them: the first half of the
//! votes in time order from nothing (a cold start), then every vote, warm
//! from the first update's components.
//!
//! Against the arithmetic-ordered engine (`ordered_*`) every value must be
//! the same bits. Against the engine as served today (`edge_*`, whose power
//! step is BLAS) every value must be within the certified tolerance, and
//! the size of every difference is printed (run with `--nocapture`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use polis_pca_kmeans::pca::{COLD_SEED, Pca, Pcg64, pca, project};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Matrix, Order, Pid, Tid, Vote, VoteChoice, fold};

const VOTES_CSV: &str = include_str!("fixtures/vw/votes.csv");

macro_rules! fixture {
    ($name:literal) => {
        &include_bytes!(concat!("fixtures/vw-pca/", $name, ".npy"))[..]
    };
}

/// An array read from a `.npy` file: little-endian `<f8`, C or Fortran
/// order, as values in C (row-major) order.
struct Array {
    shape: Vec<usize>,
    values: Vec<f64>,
}

fn npy(bytes: &[u8]) -> Array {
    assert_eq!(&bytes[..6], b"\x93NUMPY", "not a .npy file");
    let (len, start) = match bytes[6] {
        1 => (usize::from(u16::from_le_bytes([bytes[8], bytes[9]])), 10),
        2 | 3 => (
            u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize,
            12,
        ),
        v => panic!("npy version {v}"),
    };
    let header = std::str::from_utf8(&bytes[start..start + len]).unwrap();
    assert!(header.contains("'<f8'"), "not float64: {header}");
    let fortran = header.contains("'fortran_order': True");
    let at = header.find("'shape'").unwrap();
    let open = at + header[at..].find('(').unwrap();
    let close = at + header[at..].find(')').unwrap();
    let shape: Vec<usize> = header[open + 1..close]
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap())
        .collect();
    let (words, rest) = bytes[start + len..].as_chunks::<8>();
    assert!(rest.is_empty());
    let raw: Vec<f64> = words.iter().map(|w| f64::from_le_bytes(*w)).collect();
    assert_eq!(raw.len(), shape.iter().product::<usize>());
    let values = if fortran && shape.len() == 2 {
        let (r, c) = (shape[0], shape[1]);
        let mut out = vec![0.0; r * c];
        for i in 0..r {
            for j in 0..c {
                out[i * c + j] = raw[i + j * r];
            }
        }
        out
    } else {
        raw
    };
    Array { shape, values }
}

/// The export's rows as votes in time order (a stable sort), decoded with
/// the export's declared agree value, as the engine's witness run read them.
fn export_votes() -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = VOTES_CSV.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, choice) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut votes: Vec<Vote> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            Vote {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                choice: export.decode(Some(cells[choice].parse().unwrap())).unwrap(),
                created: cells[time].parse::<i64>().unwrap() * 1000,
            }
        })
        .collect();
    votes.sort_by_key(|v| v.created);
    votes
}

/// The two updates of the witness: (matrix, PCA, projections) each, the
/// second warm from the first's components.
struct Chain {
    updates: Vec<(Matrix, Pca, Vec<f64>)>,
}

fn chain() -> Chain {
    let votes = export_votes();
    assert_eq!(votes.len(), 4683);
    let none = BTreeSet::new();
    let m1 = fold(&Order::default(), &votes[..votes.len() / 2], &none);
    let p1 = pca(&m1, &[]);
    let m2 = fold(m1.order(), &votes, &none);
    let p2 = pca(&m2, &p1.comps);
    let flat = |m: &Matrix, p: &Pca| project(m, p).into_iter().flatten().collect::<Vec<f64>>();
    let j1 = flat(&m1, &p1);
    let j2 = flat(&m2, &p2);
    Chain {
        updates: vec![(m1, p1, j1), (m2, p2, j2)],
    }
}

fn flat_comps(p: &Pca) -> Vec<f64> {
    p.comps.iter().flatten().copied().collect()
}

/// Values whose bits differ (NaN never appears in these arrays).
fn bit_differences(ours: &[f64], theirs: &[f64]) -> usize {
    assert_eq!(ours.len(), theirs.len());
    ours.iter()
        .zip(theirs)
        .filter(|(a, b)| a.to_bits() != b.to_bits())
        .count()
}

#[test]
fn pca_cold_draws_equal_numpy_pcg64() {
    let saved = npy(fixture!("ordered_t1_cold_draws"));
    assert_eq!(saved.shape, vec![2, 102]);
    let mut rng = Pcg64::numpy_default_rng(COLD_SEED);
    let ours = rng.random(204);
    assert_eq!(bit_differences(&ours, &saved.values), 0);
}

/// A longer run of numpy's own draws (tests/fixtures/numpy-pcg64; README,
/// "Test fixtures"): the first 4,096 of `default_rng(42).random()`, and the
/// first 256 for four other seeds, the smallest and largest among them.
#[test]
fn pca_generator_equals_numpy_over_thousands_of_draws() {
    let long = npy(include_bytes!(
        "fixtures/numpy-pcg64/seed42_random_4096.npy"
    ));
    assert_eq!(long.shape, vec![4096]);
    let ours = Pcg64::numpy_default_rng(COLD_SEED).random(4096);
    assert_eq!(bit_differences(&ours, &long.values), 0);

    let seeds = npy(include_bytes!("fixtures/numpy-pcg64/seeds_random_256.npy"));
    assert_eq!(seeds.shape, vec![4, 256]);
    for (i, seed) in [0_u32, 1, 7, u32::MAX].into_iter().enumerate() {
        let ours = Pcg64::numpy_default_rng(seed).random(256);
        let theirs = &seeds.values[i * 256..(i + 1) * 256];
        assert_eq!(bit_differences(&ours, theirs), 0, "seed {seed}");
    }
}

/// Components written to JSON and read back are the same bits: the real
/// components of the witness, awkward values (the smallest and largest
/// normal and subnormal numbers, numbers one bit apart, -0.0, values that
/// need all 17 digits) and 20,000 finite bit patterns from the generator.
#[test]
fn pca_components_round_trip_through_json_to_the_bit() {
    let mut values = npy(fixture!("ordered_t1_comps")).values;
    values.extend([
        0.0,
        -0.0,
        f64::MIN_POSITIVE,
        f64::from_bits(1),
        f64::from_bits(0x000f_ffff_ffff_ffff),
        f64::MAX,
        f64::MIN,
        f64::EPSILON,
        1.0 + f64::EPSILON,
        1.0 - f64::EPSILON / 2.0,
        0.1 + 0.2,
        2.225_073_858_507_201e-308,
        9_007_199_254_740_993.0,
        -0.099_009_900_990_099_01,
        std::f64::consts::FRAC_1_SQRT_2,
    ]);
    let mut rng = Pcg64::numpy_default_rng(7);
    while values.len() < 20_000 {
        let v = f64::from_bits(rng.next_u64());
        if v.is_finite() {
            values.push(v);
        }
    }
    let text = serde_json::to_string(&values).unwrap();
    let back: Vec<f64> = serde_json::from_str(&text).unwrap();
    assert_eq!(values.len(), back.len());
    let differ = values
        .iter()
        .zip(&back)
        .filter(|(a, b)| a.to_bits() != b.to_bits())
        .count();
    assert_eq!(differ, 0, "values whose bits changed through JSON");
}

#[test]
fn pca_matches_ordered_reference_on_the_witness() {
    let c = chain();
    let names = [
        (
            fixture!("ordered_t1_center"),
            fixture!("ordered_t1_comps"),
            fixture!("ordered_t1_proj"),
        ),
        (
            fixture!("ordered_t2_center"),
            fixture!("ordered_t2_comps"),
            fixture!("ordered_t2_proj"),
        ),
    ];
    // The second update's start vectors are the first's components.
    let start = npy(fixture!("ordered_t2_start_vectors"));
    assert_eq!(
        bit_differences(&flat_comps(&c.updates[0].1), &start.values),
        0
    );
    for (update, ((m, p, proj), (center, comps, projections))) in
        c.updates.iter().zip(names).enumerate()
    {
        let (center, comps, projections) = (npy(center), npy(comps), npy(projections));
        assert_eq!(comps.shape, vec![p.comps.len(), m.n_cols()]);
        assert_eq!(projections.shape, vec![m.n_rows(), 2]);
        let differ = (
            bit_differences(&p.center, &center.values),
            bit_differences(&flat_comps(p), &comps.values),
            bit_differences(proj, &projections.values),
        );
        println!(
            "update {}: {}x{}; values differing in any bit from the ordered engine: center {}, comps {}, projections {}",
            update + 1,
            m.n_rows(),
            m.n_cols(),
            differ.0,
            differ.1,
            differ.2
        );
        assert_eq!(differ, (0, 0, 0), "update {}", update + 1);
    }
}

/// The certified comparison rule: |a − b| <= 1e-6 + 1e-4 · max(|a|, |b|).
fn within_g12(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 + 1e-4 * a.abs().max(b.abs())
}

#[test]
fn pca_against_served_engine_within_g12() {
    let c = chain();
    let names = [
        (
            fixture!("edge_t1_center"),
            fixture!("edge_t1_comps"),
            fixture!("edge_t1_proj"),
        ),
        (
            fixture!("edge_t2_center"),
            fixture!("edge_t2_comps"),
            fixture!("edge_t2_proj"),
        ),
    ];
    let mut outside = 0;
    for (update, ((m, p, proj), (center, comps, projections))) in
        c.updates.iter().zip(names).enumerate()
    {
        let (center, comps, projections) = (npy(center), npy(comps), npy(projections));
        // The discrete values: the number of components and every shape.
        assert_eq!(comps.shape, vec![p.comps.len(), m.n_cols()]);
        assert_eq!(center.shape, vec![m.n_cols()]);
        assert_eq!(projections.shape, vec![m.n_rows(), 2]);
        for (field, ours, theirs) in [
            ("center", p.center.clone(), center.values),
            ("comps", flat_comps(p), comps.values),
            ("projections", proj.clone(), projections.values),
        ] {
            let differ = bit_differences(&ours, &theirs);
            let mut largest = 0.0_f64;
            let mut largest_relative = 0.0_f64;
            for (a, b) in ours.iter().zip(&theirs) {
                let d = (a - b).abs();
                largest = largest.max(d);
                let scale = a.abs().max(b.abs());
                if scale > 0.0 {
                    largest_relative = largest_relative.max(d / scale);
                }
                if !within_g12(*a, *b) {
                    outside += 1;
                }
            }
            println!(
                "served engine, update {}, {field}: {differ} of {} values differ in some bit; largest absolute difference {largest:e}, largest relative {largest_relative:e}",
                update + 1,
                ours.len()
            );
        }
    }
    assert_eq!(outside, 0, "values outside the certified tolerance");
}

/// FNV-1a over the bits of every value, in order.
fn digest(values: impl IntoIterator<Item = f64>, mut hash: u64) -> u64 {
    for v in values {
        for byte in v.to_bits().to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

/// A larger generated conversation (votes drawn from the same generator;
/// two columns moderated out), cold then warm with new rows and columns.
fn generated() -> Vec<(Matrix, Pca, Vec<f64>)> {
    let mut rng = Pcg64::numpy_default_rng(7);
    let mut votes = Vec::new();
    let mut created = 0;
    for pid in 0..360 {
        for tid in 0..180 {
            let u = rng.next_f64();
            let choice = if u < 0.5 {
                continue;
            } else if u < 0.72 {
                VoteChoice::Agree
            } else if u < 0.9 {
                VoteChoice::Disagree
            } else {
                VoteChoice::Pass
            };
            created += 1;
            votes.push(Vote {
                pid: Pid(pid),
                tid: Tid(tid),
                choice,
                created,
            });
        }
    }
    // The first update sees participants and comments below 300 and 150.
    let early: Vec<Vote> = votes
        .iter()
        .copied()
        .filter(|v| v.pid.0 < 300 && v.tid.0 < 150)
        .collect();
    let moderated: BTreeSet<Tid> = [Tid(3), Tid(77)].into_iter().collect();
    let m1 = fold(&Order::default(), &early, &moderated);
    let p1 = pca(&m1, &[]);
    let m2 = fold(m1.order(), &votes, &moderated);
    let p2 = pca(&m2, &p1.comps);
    let j1: Vec<f64> = project(&m1, &p1).into_iter().flatten().collect();
    let j2: Vec<f64> = project(&m2, &p2).into_iter().flatten().collect();
    vec![(m1, p1, j1), (m2, p2, j2)]
}

/// The same bits on every machine: a digest of every output of the witness
/// chain and of a larger generated chain, fixed here. The test is run
/// natively on aarch64 and in an x86_64 container (README, "Tests").
#[test]
fn pca_bits_equal_on_aarch64_and_x86_64() {
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for (_, p, proj) in chain().updates.iter().chain(generated().iter()) {
        hash = digest(p.center.iter().copied(), hash);
        hash = digest(flat_comps(p), hash);
        hash = digest(proj.iter().copied(), hash);
    }
    println!(
        "architecture {}: digest of every PCA output {hash:#018x}",
        std::env::consts::ARCH
    );
    assert_eq!(hash, EXPECTED_DIGEST);
}

const EXPECTED_DIGEST: u64 = 0x4c92_5aad_3efe_b0b6;
