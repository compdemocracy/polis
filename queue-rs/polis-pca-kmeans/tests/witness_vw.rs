//! The fold against the matrix the Python engine built from the same public
//! votes (tests/fixtures/vw; README, "Test fixtures", says where each file
//! came from). Two updates, as the engine ran them: the first half of the
//! votes in time order from nothing, then every vote, carrying the first
//! update's row and column order. Each cell must be the same bits; a missing
//! vote must be NaN in both.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Matrix, Order, Pid, Tid, Vote, fold};

const VOTES_CSV: &str = include_str!("fixtures/vw/votes.csv");
const T1_MATRIX: &[u8] = include_bytes!("fixtures/vw/t1_matrix.npy");
const T1_PIDS: &[u8] = include_bytes!("fixtures/vw/t1_pids.npy");
const T1_TIDS: &[u8] = include_bytes!("fixtures/vw/t1_tids.npy");
const T2_MATRIX: &[u8] = include_bytes!("fixtures/vw/t2_matrix.npy");
const T2_PIDS: &[u8] = include_bytes!("fixtures/vw/t2_pids.npy");
const T2_TIDS: &[u8] = include_bytes!("fixtures/vw/t2_tids.npy");

/// An array read from a `.npy` file: version 1 to 3, little-endian `<f8` or
/// `<i8`, C or Fortran order.
struct Npy {
    shape: Vec<usize>,
    fortran: bool,
    words: Vec<[u8; 8]>,
    descr: String,
}

fn npy(bytes: &[u8]) -> Npy {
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
    let field = |key: &str| {
        let at = header.find(key).unwrap() + key.len();
        header[at..].trim_start_matches([' ', ':']).to_owned()
    };
    let descr = field("'descr'");
    let descr = descr.split('\'').nth(1).unwrap().to_owned();
    let fortran = field("'fortran_order'").starts_with("True");
    let shape_text = field("'shape'");
    let shape: Vec<usize> = shape_text[1..shape_text.find(')').unwrap()]
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap())
        .collect();
    let data = &bytes[start + len..];
    let (words, rest) = data.as_chunks::<8>();
    assert!(rest.is_empty(), "a partial value at the end");
    let words = words.to_vec();
    assert_eq!(words.len(), shape.iter().product::<usize>());
    Npy {
        shape,
        fortran,
        words,
        descr,
    }
}

fn ints(bytes: &[u8]) -> Vec<i64> {
    let a = npy(bytes);
    assert_eq!(a.descr, "<i8");
    a.words.iter().map(|w| i64::from_le_bytes(*w)).collect()
}

/// The export's rows as votes, in time order (a stable sort: equal times
/// keep file order), as the engine's witness run read them. The export
/// convention is agree = +1; it is decoded by the contracts' own decoder,
/// with the export's declared agree value.
fn export_votes() -> Vec<Vote> {
    let export_agree: i32 = SOURCE_AGREE_EXPORT.parse().unwrap();
    let export = StorageConvention {
        agree: export_agree,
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
            assert_eq!(
                cells.len(),
                header.len(),
                "a row with a comma inside: {line}"
            );
            let raw: i32 = cells[choice].parse().unwrap();
            Vote {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                choice: export.decode(Some(raw)).unwrap(),
                created: cells[time].parse::<i64>().unwrap() * 1000,
            }
        })
        .collect();
    votes.sort_by_key(|v| v.created);
    votes
}

fn assert_same(m: &Matrix, matrix: &[u8], pids: &[u8], tids: &[u8], update: &str) {
    let rows: Vec<i64> = m.rows().iter().map(|p| i64::from(p.0)).collect();
    let cols: Vec<i64> = m.cols().iter().map(|t| i64::from(t.0)).collect();
    assert_eq!(rows, ints(pids), "{update}: row order");
    assert_eq!(cols, ints(tids), "{update}: column order");
    let a = npy(matrix);
    assert_eq!(a.descr, "<f8");
    assert_eq!(a.shape, vec![m.n_rows(), m.n_cols()], "{update}: shape");
    let mut differ = 0;
    for r in 0..m.n_rows() {
        for c in 0..m.n_cols() {
            let i = if a.fortran {
                r + c * m.n_rows()
            } else {
                r * m.n_cols() + c
            };
            let python = f64::from_le_bytes(a.words[i]);
            let rust = m.get(r, c).unwrap();
            let same = if python.is_nan() {
                rust.is_nan()
            } else {
                rust.to_bits() == python.to_bits()
            };
            if !same {
                differ += 1;
            }
        }
    }
    assert_eq!(differ, 0, "{update}: cells that differ from Python's");
}

#[test]
fn witness_vw_cold_then_warm_folds_reproduce_the_python_matrices() {
    let votes = export_votes();
    assert_eq!(votes.len(), 4683);
    let half = votes.len() / 2;
    let none = BTreeSet::new();

    let cold = fold(&Order::default(), &votes[..half], &none);
    assert_same(&cold, T1_MATRIX, T1_PIDS, T1_TIDS, "update 1 (cold)");

    let warm = fold(cold.order(), &votes, &none);
    assert_same(&warm, T2_MATRIX, T2_PIDS, T2_TIDS, "update 2 (warm)");
}

#[test]
fn witness_vw_agree_count_matches_the_export() {
    // The sign check the witness run made: comment 47's agrees in the matrix
    // equal its agrees in the export. The 39 is from the public comments
    // export of the same conversation (`agrees` 39, `disagrees` 13 for comment
    // 47), not from the votes file this test folds.
    let votes = export_votes();
    let m = fold(&Order::default(), &votes, &BTreeSet::new());
    let col = m.cols().iter().position(|t| *t == Tid(47)).unwrap();
    let agrees = (0..m.n_rows())
        .filter(|&r| m.get(r, col) == Some(polis_pca_kmeans::VoteChoice::Agree.semantic_value()))
        .count();
    assert_eq!(agrees, 39);
}

#[test]
fn witness_vw_warm_fold_in_the_poll_order_carries_the_first_order() {
    // The engine's database poll orders votes by comment, participant and
    // time, not by time. Folded in that order from the first update's order,
    // the first update's rows and columns keep their places, and every cell,
    // found by participant and comment, is the second update's. A fold that
    // ignored the order it was given would fail the first two assertions.
    let votes = export_votes();
    let half = votes.len() / 2;
    let none = BTreeSet::new();
    let cold = fold(&Order::default(), &votes[..half], &none);
    let mut by_comment = votes.clone();
    by_comment.sort_by_key(|v| (v.tid, v.pid, v.created));
    let warm = fold(cold.order(), &by_comment, &none);
    assert_eq!(&warm.rows()[..cold.n_rows()], cold.rows());
    assert_eq!(&warm.cols()[..cold.n_cols()], cold.cols());
    let fresh = fold(&Order::default(), &by_comment, &none);
    assert_ne!(
        fresh.rows(),
        warm.rows(),
        "the input order alone would give other rows"
    );

    let t2 = npy(T2_MATRIX);
    let (t2_rows, t2_cols) = (ints(T2_PIDS), ints(T2_TIDS));
    assert_eq!(
        (warm.n_rows(), warm.n_cols()),
        (t2_rows.len(), t2_cols.len())
    );
    for (r, pid) in warm.rows().iter().enumerate() {
        let pr = t2_rows.iter().position(|p| *p == i64::from(pid.0)).unwrap();
        for (c, tid) in warm.cols().iter().enumerate() {
            let pc = t2_cols.iter().position(|t| *t == i64::from(tid.0)).unwrap();
            let i = if t2.fortran {
                pr + pc * t2_rows.len()
            } else {
                pr * t2_cols.len() + pc
            };
            let python = f64::from_le_bytes(t2.words[i]);
            let rust = warm.get(r, c).unwrap();
            let same = if python.is_nan() {
                rust.is_nan()
            } else {
                rust.to_bits() == python.to_bits()
            };
            assert!(same, "participant {} comment {}", pid.0, tid.0);
        }
    }
}
