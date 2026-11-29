//! The neighbour lists: every list equal to an independent all-pairs `f64`
//! reference; ties by id; duplicates; a comment with no vector; fewer
//! comments than k + 1; the incremental update equal to a full build over
//! generated cases, and the pairing rule; the same bits on every run, with a
//! digest to compare across machines; refusals; the in-degrees; and the
//! fixtures of the independent generator. Every vector is generated from a
//! seed here or in `fixtures/neighbours-1/make_neighbours.py`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::needless_range_loop
)]

use polis_routing_plan::{
    BuildKind, CommentId, Key, Limit, NEIGHBOUR_MARGIN, NeighbourBuild, PreviousGraph,
    RANK_KERNEL_K10, Rebuilt, SetKey, SourceRefusal, build_neighbours, neighbour_build_bytes,
    update_neighbours,
};
use sha2::{Digest, Sha256};

const D: u16 = 384;
const MAX: u32 = 40_000;

/// SplitMix64, the generator the fixture script also implements.
struct Mix(u64);

impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// A value in [-1, 1) with 23 bits, exact in `f32` and `f64`.
    fn unit(&mut self) -> f32 {
        let i = (self.next() >> 40) as i64 - (1 << 23);
        i as f32 / (1u32 << 23) as f32
    }
}

fn vectors(seed: u64, n: usize, d: usize) -> Vec<f32> {
    let mut g = Mix(seed);
    (0..n * d).map(|_| g.unit()).collect()
}

fn ids_from(raw: &[u32]) -> Vec<CommentId> {
    raw.iter().copied().map(CommentId::new).collect()
}

fn spaced_ids(n: usize) -> Vec<CommentId> {
    (0..n as u32).map(|i| CommentId::new(3 * i + 1)).collect()
}

/// The reference, written apart from the library: every pair scored in
/// `f64` from the definition, the whole row sorted.
fn reference(ids: &[CommentId], v: &[f32], d: usize, k: usize) -> NeighbourBuild {
    let mut kept = Vec::new();
    let mut units: Vec<Vec<f64>> = Vec::new();
    let mut zero = 0;
    for (i, id) in ids.iter().enumerate() {
        let row = &v[i * d..(i + 1) * d];
        let mut s = 0.0f64;
        for &x in row {
            s += f64::from(x) * f64::from(x);
        }
        if s == 0.0 {
            zero += 1;
            continue;
        }
        let n = s.sqrt();
        kept.push(*id);
        units.push(row.iter().map(|&x| f64::from(x) / n).collect());
    }
    let m = kept.len();
    let mut offsets = vec![0u32];
    let mut targets = Vec::new();
    let mut weights = Vec::new();
    for a in 0..m {
        let mut row: Vec<(f64, usize)> = (0..m)
            .filter(|&b| b != a)
            .map(|b| {
                let mut s = 0.0f64;
                for t in 0..d {
                    s += units[a][t] * units[b][t];
                }
                (s, b)
            })
            .collect();
        row.sort_by(|x, y| y.0.partial_cmp(&x.0).unwrap().then(x.1.cmp(&y.1)));
        for (r, &(_, b)) in row.iter().take(k).enumerate() {
            targets.push(b as u32);
            weights.push(f32::from_bits(RANK_KERNEL_K10[r]));
        }
        offsets.push(targets.len() as u32);
    }
    NeighbourBuild {
        ids: kept,
        offsets,
        targets,
        weights,
        refused_zero_norm: zero,
    }
}

/// The checks the equation crate's `NeighbourLists::new` makes, with
/// `max_k` the build's k.
fn assert_lists_invariants(b: &NeighbourBuild, k: usize) {
    assert!(b.ids.windows(2).all(|w| w[0] < w[1]), "ids ascending");
    assert_eq!(b.offsets.len(), b.ids.len() + 1);
    assert_eq!(b.offsets[0], 0);
    assert!(b.offsets.windows(2).all(|w| w[0] <= w[1]));
    assert_eq!(*b.offsets.last().unwrap() as usize, b.targets.len());
    assert_eq!(b.weights.len(), b.targets.len());
    for i in 0..b.ids.len() {
        let row = &b.targets[b.offsets[i] as usize..b.offsets[i + 1] as usize];
        let w = &b.weights[b.offsets[i] as usize..b.offsets[i + 1] as usize];
        assert!(row.len() <= k);
        assert!(
            row.iter()
                .all(|&t| (t as usize) < b.ids.len() && t as usize != i)
        );
        let mut sorted = row.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), row.len(), "no repeat");
        assert!(w.iter().all(|x| x.is_finite() && *x > 0.0 && *x <= 1.0));
        assert!(w.windows(2).all(|p| p[0] >= p[1]));
    }
}

fn row(b: &NeighbourBuild, i: usize) -> Vec<u32> {
    let r = &b.targets[b.offsets[i] as usize..b.offsets[i + 1] as usize];
    r.iter().map(|&t| b.ids[t as usize].get()).collect()
}

fn digest(b: &NeighbourBuild) -> String {
    let mut h = Sha256::new();
    for id in &b.ids {
        h.update(id.get().to_le_bytes());
    }
    for o in &b.offsets {
        h.update(o.to_le_bytes());
    }
    for t in &b.targets {
        h.update(t.to_le_bytes());
    }
    for w in &b.weights {
        h.update(w.to_bits().to_le_bytes());
    }
    h.update(b.refused_zero_norm.to_le_bytes());
    h.finalize().iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn granite_knn_kernel_constants() {
    for (r, &bits) in RANK_KERNEL_K10.iter().enumerate() {
        let exact = (-((r + 1) as f64) / 10.0).exp();
        let w = f32::from_bits(bits);
        // The bits are `exp(-r/10)` rounded to f32: within half an f32 ulp.
        assert!((f64::from(w) - exact).abs() <= f64::from(f32::EPSILON) * exact);
        assert_eq!(w, exact as f32, "rank {}", r + 1);
    }
    let v = vectors(7, 12, 384);
    let b = build_neighbours(&spaced_ids(12), &v, D, 10, MAX).unwrap();
    for i in 0..12 {
        let w = &b.weights[b.offsets[i] as usize..b.offsets[i + 1] as usize];
        let bits: Vec<u32> = w.iter().map(|x| x.to_bits()).collect();
        assert_eq!(bits, RANK_KERNEL_K10.to_vec());
    }
}

#[test]
fn granite_knn_matches_f64_reference() {
    // The last case is wider than the first pass is sound for: every
    // comment is rescored there.
    for (seed, n, k, d) in [
        (1u64, 60usize, 10u16, 384usize),
        (2, 33, 10, 384),
        (3, 50, 4, 384),
        (4, 25, 1, 384),
        (5, 30, 10, 1024),
    ] {
        let ids = spaced_ids(n);
        let v = vectors(seed, n, d);
        let b = build_neighbours(&ids, &v, d as u16, k, MAX).unwrap();
        assert_lists_invariants(&b, usize::from(k));
        assert_eq!(b, reference(&ids, &v, d, usize::from(k)), "seed {seed}");
    }
}

#[test]
fn granite_knn_tie_by_tid() {
    // Rows 2, 5 and 9 are one vector; so are rows 4 and 7.
    let n = 14;
    let mut v = vectors(11, n, 384);
    let copy = |v: &mut Vec<f32>, dst: usize, src: usize| {
        let r: Vec<f32> = v[src * 384..(src + 1) * 384].to_vec();
        v[dst * 384..(dst + 1) * 384].copy_from_slice(&r);
    };
    copy(&mut v, 5, 2);
    copy(&mut v, 9, 2);
    copy(&mut v, 7, 4);
    let ids = ids_from(&[2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377, 610, 987]);
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    assert_eq!(b, reference(&ids, &v, 384, 10));
    // Each copy's nearest are the other copies, lower id first.
    assert_eq!(row(&b, 2)[..2], [21, 144]);
    assert_eq!(row(&b, 5)[..2], [5, 144]);
    assert_eq!(row(&b, 9)[..2], [5, 21]);
    assert_eq!(row(&b, 4)[0], 55);
    assert_eq!(row(&b, 7)[0], 13);
}

#[test]
fn granite_knn_all_identical_lists_lowest_ids() {
    let n = 15;
    let one = vectors(12, 1, 384);
    let v: Vec<f32> = (0..n).flat_map(|_| one.iter().copied()).collect();
    let ids = spaced_ids(n);
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    for i in 0..n {
        let expect: Vec<u32> = (0..n)
            .filter(|&j| j != i)
            .take(10)
            .map(|j| 3 * j as u32 + 1)
            .collect();
        assert_eq!(row(&b, i), expect);
    }
}

#[test]
fn granite_knn_no_vector_is_self() {
    // Comment 41 has no vector: it is simply not passed. Rows 3 and 6 are
    // zero vectors: refused, counted, in no list.
    let n = 20;
    let mut v = vectors(13, n, 384);
    for z in [3usize, 6] {
        v[z * 384..(z + 1) * 384].iter_mut().for_each(|x| *x = 0.0);
    }
    let ids = spaced_ids(n);
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    assert_eq!(b.refused_zero_norm, 2);
    assert_eq!(b.ids.len(), 18);
    assert!(!b.ids.contains(&CommentId::new(10)) && !b.ids.contains(&CommentId::new(19)));
    assert!(!b.ids.contains(&CommentId::new(41)));
    assert_eq!(b, reference(&ids, &v, 384, 10));
    assert_lists_invariants(&b, 10);
}

#[test]
fn granite_knn_zero_norm_refused() {
    let v = vec![0.0f32; 3 * 384];
    let b = build_neighbours(&spaced_ids(3), &v, D, 10, MAX).unwrap();
    assert_eq!(b.refused_zero_norm, 3);
    assert!(b.ids.is_empty() && b.targets.is_empty());
    assert_eq!(b.offsets, vec![0]);
    // A negative zero is a zero.
    let v = vec![-0.0f32; 384];
    let b = build_neighbours(&spaced_ids(1), &v, D, 10, MAX).unwrap();
    assert_eq!(b.refused_zero_norm, 1);
}

#[test]
fn granite_knn_fewer_than_k_plus_one() {
    for n in [0usize, 1, 2, 4, 10, 11] {
        let ids = spaced_ids(n);
        let v = vectors(20 + n as u64, n, 384);
        let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
        assert_lists_invariants(&b, 10);
        assert_eq!(b.offsets.len(), n + 1);
        for i in 0..n {
            assert_eq!(row(&b, i).len(), (n - 1).min(10), "n {n}");
        }
        assert_eq!(b, reference(&ids, &v, 384, 10));
    }
}

#[test]
fn granite_knn_margin_holds() {
    // A query and twenty comments whose similarities to it differ by about
    // 1e-7 around the 10th place, below what the first pass can resolve.
    let d = 384usize;
    let mut g = Mix(31);
    let base: Vec<f32> = (0..d).map(|_| g.unit()).collect();
    let mut v = base.clone();
    for c in 0..20usize {
        let mut r = base.clone();
        // A small nudge on a few coordinates, growing with c.
        for t in 0..4 {
            r[(c * 7 + t * 31) % d] += (c as f32 + 1.0) * 3e-5;
        }
        v.extend_from_slice(&r);
    }
    let ids = spaced_ids(21);
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    assert_eq!(b, reference(&ids, &v, d, 10));
    // A near-tie by construction across the whole first row.
    assert!(NEIGHBOUR_MARGIN > 2.0 * 384.0 * f64::from(f32::EPSILON) / 2.0);
}

#[test]
fn granite_knn_prefilter_renormalised() {
    // Unnormalised rows whose norms differ by up to a thousandfold: scoring
    // the stored vectors would rank by norm; the lists follow the cosine.
    let n = 40;
    let mut v = vectors(41, n, 384);
    for (i, r) in v.as_chunks_mut::<384>().0.iter_mut().enumerate() {
        let f = [1.0f32, 7.0, 1000.0, 0.003][i % 4];
        r.iter_mut().for_each(|x| *x *= f);
    }
    let ids = spaced_ids(n);
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    assert_eq!(b, reference(&ids, &v, 384, 10));
}

fn key(seq: i64) -> SetKey {
    SetKey {
        env: "served".into(),
        zid: 9,
        model: 2,
        seq_mark: seq,
    }
}

#[test]
fn granite_knn_incremental_equals_full() {
    let mut g = Mix(51);
    for case in 0..40u64 {
        let total = 2 + (g.next() % 60) as usize;
        let k = 1 + (g.next() % 10) as u16;
        let d = [384usize, 8, 3][(case % 3) as usize];
        // Ids: a random ascending set; the previous set a random subset.
        let mut raw: Vec<u32> = Vec::new();
        let mut next = 0u32;
        for _ in 0..total {
            next += 1 + (g.next() % 5) as u32;
            raw.push(next);
        }
        let mut v = vectors(1000 + case, total, d);
        // Some duplicates and a zero row now and then.
        if total > 6 {
            let src = (g.next() as usize) % total;
            let dst = (g.next() as usize) % total;
            let r: Vec<f32> = v[src * d..(src + 1) * d].to_vec();
            v[dst * d..(dst + 1) * d].copy_from_slice(&r);
            if case % 4 == 0 {
                let z = (g.next() as usize) % total;
                v[z * d..(z + 1) * d].iter_mut().for_each(|x| *x = 0.0);
            }
        }
        let old_rows: Vec<usize> = (0..total).filter(|_| !g.next().is_multiple_of(3)).collect();
        let old_ids: Vec<CommentId> = old_rows.iter().map(|&r| CommentId::new(raw[r])).collect();
        let old_v: Vec<f32> = old_rows
            .iter()
            .flat_map(|&r| v[r * d..(r + 1) * d].iter().copied())
            .collect();
        let dims = d as u16;
        let old = build_neighbours(&old_ids, &old_v, dims, k, MAX).unwrap();
        let ids = ids_from(&raw);
        let full = build_neighbours(&ids, &v, dims, k, MAX).unwrap();
        let prev_key = key(10);
        let prev = PreviousGraph {
            build: &old,
            set: &prev_key,
            k,
            set_still_exists: true,
        };
        let (inc, kind) = update_neighbours(Some(prev), &key(12), &ids, &v, dims, k, MAX).unwrap();
        assert_eq!(inc, full, "case {case}");
        assert!(matches!(kind, BuildKind::Incremental { .. }), "case {case}");
        if d == 384 {
            assert_eq!(full, reference(&ids, &v, d, usize::from(k)), "case {case}");
        }
    }
}

#[test]
fn granite_knn_incremental_counts() {
    let n = 30;
    let v = vectors(61, n, 384);
    let ids = spaced_ids(n);
    let old = build_neighbours(&ids[..25], &v[..25 * 384], D, 10, MAX).unwrap();
    let pk = key(5);
    let prev = PreviousGraph {
        build: &old,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let (inc, kind) = update_neighbours(Some(prev), &key(5), &ids, &v, D, 10, MAX).unwrap();
    let changed = (0..25).filter(|&i| row(&inc, i) != row(&old, i)).count() as u32;
    assert_eq!(
        kind,
        BuildKind::Incremental {
            appended: 5,
            changed
        }
    );
    // Nothing appended: the same lists.
    let prev = PreviousGraph {
        build: &old,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let (same, kind) =
        update_neighbours(Some(prev), &key(5), &ids[..25], &v[..25 * 384], D, 10, MAX).unwrap();
    assert_eq!(same, old);
    assert_eq!(
        kind,
        BuildKind::Incremental {
            appended: 0,
            changed: 0
        }
    );
}

#[test]
fn granite_knn_incremental_pairing() {
    let n = 20;
    let v = vectors(71, n, 384);
    let ids = spaced_ids(n);
    let old = build_neighbours(&ids[..15], &v[..15 * 384], D, 10, MAX).unwrap();
    let full = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    let pk = key(10);
    let other = |f: &dyn Fn(&mut SetKey)| {
        let mut c = key(10);
        f(&mut c);
        c
    };
    let cases: Vec<(SetKey, bool, u16, Rebuilt)> = vec![
        (key(10), false, 10, Rebuilt::SetPruned),
        (
            other(&|c| c.env = "shadow".into()),
            true,
            10,
            Rebuilt::OtherEnv,
        ),
        (other(&|c| c.zid = 10), true, 10, Rebuilt::OtherConversation),
        (other(&|c| c.model = 1), true, 10, Rebuilt::OtherModel),
        (key(9), true, 10, Rebuilt::SeqMarkLower),
        (key(10), true, 9, Rebuilt::OtherK),
    ];
    for (current, exists, k, why) in cases {
        let prev = PreviousGraph {
            build: &old,
            set: &pk,
            k,
            set_still_exists: exists,
        };
        let (b, kind) = update_neighbours(Some(prev), &current, &ids, &v, D, 10, MAX).unwrap();
        assert_eq!(kind, BuildKind::Full(why));
        assert_eq!(b, full);
    }
    let (b, kind) = update_neighbours(None, &key(10), &ids, &v, D, 10, MAX).unwrap();
    assert_eq!(
        (b, kind),
        (full.clone(), BuildKind::Full(Rebuilt::NoPrevious))
    );
    // A previous comment missing from the new set: not an append.
    let prev = PreviousGraph {
        build: &old,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let (b, kind) =
        update_neighbours(Some(prev), &key(10), &ids[1..], &v[384..], D, 10, MAX).unwrap();
    assert_eq!(kind, BuildKind::Full(Rebuilt::NotAnAppend));
    assert_eq!(
        b,
        build_neighbours(&ids[1..], &v[384..], D, 10, MAX).unwrap()
    );
    // Previous lists of another shape: rebuilt.
    let mut bent = old.clone();
    bent.targets.swap(0, 1);
    bent.offsets[1] -= 1;
    let prev = PreviousGraph {
        build: &bent,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let (b, kind) = update_neighbours(Some(prev), &key(10), &ids, &v, D, 10, MAX).unwrap();
    assert_eq!(kind, BuildKind::Full(Rebuilt::PreviousMalformed));
    assert_eq!(b, full);
}

#[test]
fn granite_knn_one_model() {
    // The same comments under two models' vectors are two graphs; an update
    // across models is a full build of the new model's vectors alone.
    let n = 18;
    let ids = spaced_ids(n);
    let a = vectors(81, n, 384);
    let b = vectors(82, n, 384);
    let ga = build_neighbours(&ids, &a, D, 10, MAX).unwrap();
    let gb = build_neighbours(&ids, &b, D, 10, MAX).unwrap();
    assert_ne!(ga, gb);
    let pk = key(3);
    let prev = PreviousGraph {
        build: &ga,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let mut cur = key(3);
    cur.model = 1;
    let (g, kind) = update_neighbours(Some(prev), &cur, &ids, &b, D, 10, MAX).unwrap();
    assert_eq!(kind, BuildKind::Full(Rebuilt::OtherModel));
    assert_eq!(g, gb);
}

#[test]
fn granite_knn_refusals() {
    let ids = spaced_ids(4);
    let v = vectors(91, 4, 384);
    let malformed = Err(SourceRefusal::Malformed {
        key: Key::Projection,
    });
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut w = v.clone();
        w[500] = bad;
        assert_eq!(build_neighbours(&ids, &w, D, 10, MAX), malformed);
    }
    assert_eq!(build_neighbours(&ids, &v[1..], D, 10, MAX), malformed);
    assert_eq!(build_neighbours(&ids, &v, 0, 10, MAX), malformed);
    assert_eq!(build_neighbours(&ids, &v, D, 0, MAX), malformed);
    assert_eq!(build_neighbours(&ids, &v, D, 11, MAX), malformed);
    assert_eq!(
        build_neighbours(&ids, &v, D, 10, 3),
        Err(SourceRefusal::TooLarge {
            what: Limit::Comments
        })
    );
    assert!(build_neighbours(&ids, &v, D, 10, 4).is_ok());
    assert_eq!(
        build_neighbours(&ids_from(&[1, 2, 2, 5]), &v, D, 10, MAX),
        Err(SourceRefusal::DuplicateComment { key: Key::Tids })
    );
    assert_eq!(
        build_neighbours(&ids_from(&[1, 3, 2, 5]), &v, D, 10, MAX),
        Err(SourceRefusal::Malformed { key: Key::Tids })
    );
    // The same refusals through an update.
    assert_eq!(
        update_neighbours(None, &key(1), &ids, &v, D, 10, 3).map(|x| x.0),
        Err(SourceRefusal::TooLarge {
            what: Limit::Comments
        })
    );
}

#[test]
fn granite_knn_in_degrees() {
    // Comment 0 is the sum of all the others' directions: a hub.
    let n = 30;
    let mut v = vectors(101, n, 384);
    let mut hub = vec![0.0f32; 384];
    for r in v[384..].as_chunks::<384>().0 {
        let norm = r.iter().map(|x| x * x).sum::<f32>().sqrt();
        for (h, x) in hub.iter_mut().zip(r) {
            *h += x / norm;
        }
    }
    v[..384].copy_from_slice(&hub);
    let b = build_neighbours(&spaced_ids(n), &v, D, 5, MAX).unwrap();
    let deg = b.in_degrees().unwrap();
    let mut count = vec![0u32; n];
    for &t in &b.targets {
        count[t as usize] += 1;
    }
    assert_eq!(deg, count);
    assert_eq!(deg.iter().sum::<u32>() as usize, b.targets.len());
    assert_eq!(deg[0], (n - 1) as u32, "the hub is in every list");
    let mut bad = b.clone();
    bad.targets[0] = n as u32;
    assert_eq!(
        bad.in_degrees(),
        Err(SourceRefusal::Malformed {
            key: Key::Projection
        })
    );
}

#[test]
fn granite_knn_charged_bytes() {
    let n = 50;
    let b = build_neighbours(&spaced_ids(n), &vectors(111, n, 384), D, 10, MAX).unwrap();
    let expect = 2 * size_of::<usize>()
        + size_of::<NeighbourBuild>()
        + 4 * b.ids.capacity()
        + 4 * b.offsets.capacity()
        + 8 * b.targets.capacity();
    assert_eq!(b.charged_bytes(), expect);
    assert_eq!(b.targets.capacity(), n * 10);
    assert_eq!(b.offsets.capacity(), n + 1);
    // The working bound at 10,000 comments, 384 dims, k = 10.
    let w = neighbour_build_bytes(10_000, 384, 10).unwrap();
    assert!(w > 15_360_000 && w < 17_000_000, "{w}");
    assert_eq!(
        neighbour_build_bytes(u32::MAX, u16::MAX, 10).map(|_| ()),
        Some(())
    );
}

/// The digest of a seeded build; the same on arm64 and x86_64, or a finding.
#[test]
fn granite_knn_deterministic_digest() {
    let n = 500;
    let ids = spaced_ids(n);
    let mut v = vectors(5009, n, 384);
    // Two duplicates and a zero row, so ties and refusals are in the digest.
    let r: Vec<f32> = v[..384].to_vec();
    v[384 * 77..384 * 78].copy_from_slice(&r);
    v[384 * 300..384 * 301].copy_from_slice(&r);
    v[384 * 9..384 * 10].iter_mut().for_each(|x| *x = 0.0);
    let a = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    assert_eq!(a, b);
    assert_eq!(digest(&a), digest(&b));
    assert_eq!(digest(&a), DIGEST_500);
}

const DIGEST_500: &str = "d5e8f2ef9b6c06f638b067219690b5fe8b81f448dad2b6abd7949dcdac951db9";

#[test]
fn granite_knn_fixtures_match_the_generator() {
    let cases: [&str; 4] = [
        include_str!("fixtures/neighbours-1/random-40.json"),
        include_str!("fixtures/neighbours-1/duplicates-30.json"),
        include_str!("fixtures/neighbours-1/scaled-40.json"),
        include_str!("fixtures/neighbours-1/small-6.json"),
    ];
    for text in cases {
        let f: serde_json::Value = serde_json::from_str(text).unwrap();
        let n = f["n"].as_u64().unwrap() as usize;
        let d = f["dims"].as_u64().unwrap() as usize;
        let k = f["k"].as_u64().unwrap() as u16;
        let mut g = Mix(f["seed"].as_u64().unwrap());
        let scale: Vec<i64> = f["row_factor"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_i64().unwrap())
            .collect();
        let mut v = Vec::with_capacity(n * d);
        for r in 0..n {
            let fac = scale[r % scale.len()];
            for _ in 0..d {
                let x = g.unit();
                v.push(if fac == 1 {
                    x
                } else {
                    // 12 bits times a small factor: exact in f32.
                    let i = ((x * (1u32 << 23) as f32) as i64) >> 11;
                    (i * fac) as f32 / (1u32 << 12) as f32
                });
            }
        }
        for pair in f["copies"].as_array().unwrap() {
            let (dst, src) = (
                pair[0].as_u64().unwrap() as usize,
                pair[1].as_u64().unwrap() as usize,
            );
            let r: Vec<f32> = v[src * d..(src + 1) * d].to_vec();
            v[dst * d..(dst + 1) * d].copy_from_slice(&r);
        }
        for z in f["zeros"].as_array().unwrap() {
            let z = z.as_u64().unwrap() as usize;
            v[z * d..(z + 1) * d].iter_mut().for_each(|x| *x = 0.0);
        }
        let check: Vec<f64> = f["check_values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap())
            .collect();
        for (i, c) in check.iter().enumerate() {
            assert_eq!(f64::from(v[i]), *c, "generated value {i}");
        }
        let ids: Vec<CommentId> = f["ids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| CommentId::new(x.as_u64().unwrap() as u32))
            .collect();
        let b = build_neighbours(&ids, &v, d as u16, k, MAX).unwrap();
        let e = &f["expected"];
        let list = |key: &str| -> Vec<u64> {
            e[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_u64().unwrap())
                .collect()
        };
        let got_ids: Vec<u64> = b.ids.iter().map(|x| u64::from(x.get())).collect();
        assert_eq!(got_ids, list("ids"));
        let offsets: Vec<u64> = b.offsets.iter().map(|&x| u64::from(x)).collect();
        assert_eq!(offsets, list("offsets"));
        let targets: Vec<u64> = b.targets.iter().map(|&x| u64::from(x)).collect();
        assert_eq!(targets, list("targets"));
        let bits: Vec<u64> = b.weights.iter().map(|x| u64::from(x.to_bits())).collect();
        assert_eq!(bits, list("weight_bits"));
        assert_eq!(
            u64::from(b.refused_zero_norm),
            e["refused_zero_norm"].as_u64().unwrap()
        );
        // The generator's similarities against this file's own reference,
        // within 1e-12.
        let r = reference(&ids, &v, d, usize::from(k));
        assert_eq!(r, b);
        let sims: Vec<f64> = e["similarities"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap())
            .collect();
        assert_eq!(sims.len(), b.targets.len());
        let units: Vec<Vec<f64>> = b
            .ids
            .iter()
            .map(|id| {
                let i = ids.iter().position(|x| x == id).unwrap();
                let row = &v[i * d..(i + 1) * d];
                let n = row
                    .iter()
                    .map(|&x| f64::from(x) * f64::from(x))
                    .fold(0.0, |a, x| a + x)
                    .sqrt();
                row.iter().map(|&x| f64::from(x) / n).collect()
            })
            .collect();
        for i in 0..b.ids.len() {
            for p in b.offsets[i] as usize..b.offsets[i + 1] as usize {
                let t = b.targets[p] as usize;
                let mut s = 0.0f64;
                for q in 0..d {
                    s += units[i][q] * units[t][q];
                }
                assert!((s - sims[p]).abs() <= 1e-12, "row {i} slot {p}");
            }
        }
    }
}

/// One build at 10,000 comments on one thread. Run by name with
/// `--ignored --nocapture`; it prints the time and nothing else.
#[test]
#[ignore]
#[allow(clippy::disallowed_methods)]
fn granite_knn_ten_thousand_timing() {
    let n = 10_000;
    let ids = spaced_ids(n);
    let v = vectors(10_000, n, 384);
    let start = std::time::Instant::now();
    let b = build_neighbours(&ids, &v, D, 10, MAX).unwrap();
    let full = start.elapsed();
    let old = build_neighbours(&ids[..9_900], &v[..9_900 * 384], D, 10, MAX).unwrap();
    let pk = key(1);
    let prev = PreviousGraph {
        build: &old,
        set: &pk,
        k: 10,
        set_still_exists: true,
    };
    let start = std::time::Instant::now();
    let (inc, kind) = update_neighbours(Some(prev), &key(2), &ids, &v, D, 10, MAX).unwrap();
    let step = start.elapsed();
    assert_eq!(inc, b);
    println!("full build n=10000 d=384 k=10: {full:?}; update +100: {step:?}; {kind:?}");
}
