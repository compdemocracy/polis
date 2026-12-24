//! The comment priorities (`priorities::comment_priorities`) certified
//! against the Python engine's own `comment-priorities`, on every update of
//! the tallies recordings made with `--priorities`
//! (`tests/fixtures/tallies/`, made by `make_tallies_witness.py`; see
//! `PROVENANCE.txt` there): vw in ten updates, vw in five with moderation,
//! the same with meta comments, biodiversity in six, the public battery's vw
//! single cut and its every-vote prefix (56 updates from one vote).
//!
//! For every update:
//!
//! 1. **The formula on Python's own inputs, to the bit**: given the group
//!    votes the engine read as previous, the extremity it computed, its meta
//!    set and its column order, every priority equals the engine's in its
//!    f64 bits, in the engine's (column) order.
//! 2. **"Previous" is the previous update's priorities' copy**: the group
//!    votes the engine read equal the copy of the update before (none on the
//!    first update), so the chain's own tallies can be carried.
//! 3. **The powers**: on every recorded comment, `py_pow(2, -S / 5)` equals
//!    Python's `2 ** (-S / 5)` and `py_pow(inner, 2)` equals Python's
//!    `inner ** 2` (the engine's priority), in their bits (the recordings
//!    are glibc's and are exact there with no exception; on macOS on Apple
//!    silicon only, a measured row of `C_LIBRARY_SQUARES` lets macOS's square
//!    stand for the recorded glibc value). How often
//!    `exp2` and `inner * inner` (the shapes an optimizer, or
//!    `polis-routing-equation`'s `historical/1`, would use) also match is
//!    printed, not asserted.
//! 4. **From this crate's own tallies, to the bit**: the previous update's
//!    tallies computed here (`fold_raw` and `tallies_of`, given Python's
//!    clusters of that update), this update's columns and rows from this
//!    crate's fold, Python's extremity: every priority equal in its bits.
//! 5. **From this crate's own geometry, within the tolerance**: as 4, with
//!    the extremity from this crate's own PCA chain and `project_comments`,
//!    within `1e-6 + 1e-4 * max(|a|, |b|)` (the served engine's PCA differs
//!    in its last bits through its BLAS power step; the comment geometry is
//!    certified to the bit against the ordered engine in
//!    `comment_geometry.rs`). The bits that differ are printed.
//!
//! In every view each side's comment ids are compared both ways, and every
//! value must be finite, before any value is compared (an infinity would
//! pass the tolerance of 5: its bound is infinite too).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use polis_math_outputs::comment_geometry::project_comments;
use polis_math_outputs::priorities::{comment_priorities, comment_priorities_of, py_pow};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{Ads, GroupVotes, Tallies, tallies_of};
use polis_pca_kmeans::fold::fold;
use polis_pca_kmeans::kmeans::{BaseCluster, Cluster, GroupCluster};
use polis_pca_kmeans::repness::GroupId;
use polis_pca_kmeans::{Order, Pca, Pid, Tid, pca};
use serde_json::Value;
use support::fixtures::text;
use support::recorded::{Floats, arr, export_votes, int};

static VW_VOTES: LazyLock<&'static str> = LazyLock::new(|| text("vw/votes.csv"));
static BIODIVERSITY_VOTES: LazyLock<&'static str> =
    LazyLock::new(|| text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
static RECORDINGS: LazyLock<[(&'static str, &'static str, &'static str); 6]> =
    LazyLock::new(|| {
        [
            ("vw-10", *VW_VOTES, text("tallies/vw-10.json")),
            (
                "vw-moderation-5",
                *VW_VOTES,
                text("tallies/vw-moderation-5.json"),
            ),
            ("vw-meta-5", *VW_VOTES, text("tallies/vw-meta-5.json")),
            (
                "biodiversity-6",
                *BIODIVERSITY_VOTES,
                text("tallies/biodiversity-6.json"),
            ),
            (
                "battery-vw-single-cut",
                *VW_VOTES,
                text("tallies/battery-vw-single-cut.json"),
            ),
            (
                "battery-vw-every-vote-56",
                *VW_VOTES,
                text("tallies/battery-vw-every-vote-56.json"),
            ),
        ]
    });
fn tid(v: &Value) -> Tid {
    Tid(i32::try_from(int(v)).unwrap())
}

fn tids(v: &Value) -> Vec<Tid> {
    arr(v).iter().map(tid).collect()
}

/// A recorded float: `{"f64": its 16 hex digits of IEEE-754 bits, "dec": ...}`.
fn flt(v: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(v["f64"].as_str().unwrap(), 16).unwrap())
}

fn count(v: &Value) -> u64 {
    v.as_u64()
        .expect("a recorded count is a non-negative integer")
}

/// Python's group votes list `[[gid, n-members, [[tid, A, D, S], ...]], ...]`.
fn group_votes(v: &Value) -> BTreeMap<GroupId, GroupVotes> {
    arr(v)
        .iter()
        .map(|g| {
            let gid: GroupId = g[0].as_str().unwrap().parse().unwrap();
            let votes = arr(&g[2])
                .iter()
                .map(|e| {
                    (
                        tid(&e[0]),
                        Ads {
                            agree: count(&e[1]),
                            disagree: count(&e[2]),
                            seen: count(&e[3]),
                        },
                    )
                })
                .collect();
            (
                gid,
                GroupVotes {
                    n_members: usize::try_from(count(&g[1])).unwrap(),
                    votes,
                },
            )
        })
        .collect()
}

fn clusters<N>(v: &Value, member: impl Fn(&Value) -> N) -> Vec<Cluster<N>> {
    arr(v)
        .iter()
        .map(|c| Cluster {
            id: int(&c["id"]),
            members: arr(&c["members"]).iter().map(&member).collect(),
            center: [0.0, 0.0],
        })
        .collect()
}

/// The platform the recordings were made on, and where the test demands
/// every priority to the bit with no exception: Linux with glibc, the C
/// library production runs on. Python's `inner ** 2` is the C library's
/// `pow(inner, 2.0)`, and `pow` differs by C library: Apple's libm and glibc
/// each give a value one unit in the last place from the other on some
/// inputs, in both directions (`python_s_square_depends_on_the_c_library`).
/// `py_pow` calls the same `pow` Python calls on the machine it runs on, so
/// on macOS Rust gives what Python gives there, which can be one unit from
/// the recording. Where it may, is decided by `C_LIBRARY_SQUARES`, a table
/// of measured values, never by `py_pow` itself (the function under test
/// cannot be its own reference).
///
/// A recording names only its CPU (`machine`, Python's `platform.machine()`),
/// not its operating system or C library, which is what decides `pow`; its
/// PROVENANCE.txt names the Delphi image under Linux aarch64 with glibc.
/// `platform.machine()` says "aarch64" on Linux on 64-bit Arm and "arm64" on
/// macOS on Apple silicon, so every recording is asserted to say
/// `RECORDING_MACHINE`: one remade elsewhere fails until these constants are
/// changed with it. glibc's `pow` gave the same bits on Linux aarch64 (glibc
/// 2.41) and Linux x86_64 (glibc 2.39 and 2.41) on every recorded input, so
/// both are the recordings' platform here.
const RECORDING_MACHINE: &str = "aarch64";
const ON_THE_RECORDINGS_PLATFORM: bool = cfg!(all(target_os = "linux", target_env = "gnu"));

/// The C library this test runs on, for the allowance: the recordings' own
/// (glibc: no allowance), macOS on Apple silicon (the measured macOS column of
/// `C_LIBRARY_SQUARES`), or another (no allowance: nothing was measured
/// there).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CLibrary {
    Recordings,
    MacOs,
    Other,
}

const C_LIBRARY: CLibrary = if ON_THE_RECORDINGS_PLATFORM {
    CLibrary::Recordings
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    CLibrary::MacOs
} else {
    CLibrary::Other
};

/// Every recorded `inner` whose `pow(inner, 2)` was measured to differ
/// between the two C libraries, each as (x, the correctly rounded x * x,
/// macOS's pow(x, 2), glibc's pow(x, 2)), in their bits. The glibc column is
/// the recordings' (Python 3.12.16 in the Delphi image on Linux aarch64 with
/// glibc 2.41; on x86_64 with glibc 2.39 and 2.41 it agreed); the macOS
/// column is Python 3.12.15 on macOS arm64, where the earlier recordings
/// were made.
/// The rows, by recording: vw-10 update 3 comment 88; vw-moderation-5 and
/// vw-meta-5 update 3 comment 37 and update 4 comment 18; biodiversity-6
/// update 3 comment 109 and update 4 comment 44; the single cut's comment 31
/// (glibc the correctly rounded x * x, macOS one unit from it); and
/// biodiversity-6 update 6 comment 39 the other way round (macOS x * x,
/// glibc one unit below). They are every difference between the recordings
/// made on macOS and the glibc ones that replaced them (nine priorities;
/// every other value of the recordings, their inners included, was equal),
/// measured by remaking the recordings, never by `py_pow`. Each row is
/// checked by exact arithmetic (`python_s_square_depends_on_the_c_library`):
/// its two values are the two floats on either side of the exact square.
const C_LIBRARY_SQUARES: [(u64, u64, u64, u64); 7] = [
    (
        0x400f_8ff1_200f_9eb6,
        0x402f_216a_a845_ba27,
        0x402f_216a_a845_ba26,
        0x402f_216a_a845_ba27,
    ),
    (
        0x3fff_7235_224c_c169,
        0x400e_e6de_8d61_5361,
        0x400e_e6de_8d61_5360,
        0x400e_e6de_8d61_5361,
    ),
    (
        0x3ff3_b3ae_877f_6e16,
        0x3ff8_42a0_5a56_3043,
        0x3ff8_42a0_5a56_3042,
        0x3ff8_42a0_5a56_3043,
    ),
    (
        0x3fe5_c176_de6f_a2fc,
        0x3fdd_94fb_4f0e_6e15,
        0x3fdd_94fb_4f0e_6e14,
        0x3fdd_94fb_4f0e_6e15,
    ),
    (
        0x3fd8_aa79_f14c_34d1,
        0x3fc3_0343_1b66_c8d7,
        0x3fc3_0343_1b66_c8d6,
        0x3fc3_0343_1b66_c8d7,
    ),
    (
        0x4007_0e56_207d_491e,
        0x4020_9ca2_3af8_557d,
        0x4020_9ca2_3af8_557e,
        0x4020_9ca2_3af8_557d,
    ),
    (
        0x4000_ab4f_cbc2_4237,
        0x4011_5dc9_d2b5_d2f7,
        0x4011_5dc9_d2b5_d2f7,
        0x4011_5dc9_d2b5_d2f6,
    ),
];

#[derive(Default)]
struct Found {
    bits_equal: usize,
    powers: usize,
    exp2_differs: usize,
    square_by_multiplication_differs: usize,
    meta: usize,
    /// On macOS only: priorities that are a measured macOS square of
    /// `C_LIBRARY_SQUARES` where the recording has glibc's.
    other_libm_square: Vec<String>,
    differ: Vec<String>,
}

impl Found {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, rust: &T, python: &T) {
        if rust != python {
            self.differ
                .push(format!("{at}:\n  rust   {rust:?}\n  python {python:?}"));
        }
    }

    /// A value that is not finite is a difference, before any comparison.
    fn finite(&mut self, at: &str, side: &str, v: f64) -> bool {
        if !v.is_finite() {
            self.differ
                .push(format!("{at}: {side} is not finite: {v:e}"));
        }
        v.is_finite()
    }

    /// The comment ids of two sides, both ways, before any value.
    fn same_comments<'a>(
        &mut self,
        at: &str,
        rust: impl Iterator<Item = &'a Tid>,
        python: impl Iterator<Item = &'a Tid>,
    ) {
        let rust: BTreeSet<Tid> = rust.copied().collect();
        let python: BTreeSet<Tid> = python.copied().collect();
        if rust != python {
            self.differ.push(format!(
                "{at}: comments only in rust {:?}, only in python {:?}",
                rust.difference(&python).collect::<Vec<_>>(),
                python.difference(&rust).collect::<Vec<_>>()
            ));
        }
    }

    /// Whether `rust` may stand for the recorded `python` square: only on
    /// macOS on Apple silicon (`C_LIBRARY`), and only for a row of
    /// `C_LIBRARY_SQUARES`: the recorded `inner` is the row's x, the recording
    /// is the row's glibc value and `rust` is the row's macOS value. The
    /// `inner` read is the recording's (Python's), never Rust's own: this shows
    /// that `rust` is macOS's square of the input Python squared, not that
    /// Rust's own inner had those bits. Any other value, input or platform
    /// still fails.
    fn other_libm(&mut self, at: &str, rust: f64, python: f64, inner: Option<f64>) -> bool {
        let ok = other_libm_square(rust, python, inner, C_LIBRARY);
        if ok {
            self.other_libm_square
                .push(format!("{at}: rust {rust:e}, the recording {python:e}"));
        }
        ok
    }

    /// Every value of `rust` in `cols` order against Python's list.
    fn priorities(
        &mut self,
        at: &str,
        rust: &BTreeMap<Tid, f64>,
        python: &[(Tid, f64)],
        cols: &[Tid],
        inner: &BTreeMap<Tid, f64>,
    ) {
        let order: Vec<Tid> = python.iter().map(|(t, _)| *t).collect();
        self.check(
            &format!("{at}: comments in Python's order"),
            &order,
            &cols.to_vec(),
        );
        self.check(&format!("{at}: count"), &rust.len(), &python.len());
        self.same_comments(at, rust.keys(), python.iter().map(|(t, _)| t));
        for (t, r) in rust {
            self.finite(&format!("{at}: comment {}", t.0), "rust", *r);
        }
        for (t, p) in python {
            let here = format!("{at}: comment {}", t.0);
            if !self.finite(&here, "python", *p) {
                continue;
            }
            match rust.get(t) {
                Some(r) if r.to_bits() == p.to_bits() => self.bits_equal += 1,
                Some(r) if self.other_libm(&here, *r, *p, inner.get(t).copied()) => {}
                r => self.check(&here, &r.map(|v| v.to_bits()), &Some(p.to_bits())),
            }
        }
    }
}

/// The allowance itself: see `Found::other_libm`. It reads only the table,
/// never `py_pow`.
fn other_libm_square(rust: f64, python: f64, inner: Option<f64>, library: CLibrary) -> bool {
    let Some(inner) = inner else { return false };
    library == CLibrary::MacOs
        && C_LIBRARY_SQUARES.iter().any(|&(x, _, macos, glibc)| {
            x == inner.to_bits() && python.to_bits() == glibc && rust.to_bits() == macos
        })
}

fn certify(name: &str) -> (Found, Floats, usize) {
    let (_, csv, text) = RECORDINGS.iter().find(|r| r.0 == name).unwrap();
    let doc: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        doc["machine"].as_str(),
        Some(RECORDING_MACHINE),
        "{name}: made on the recordings' platform (RECORDING_MACHINE)"
    );
    assert_eq!(
        doc["priorities"],
        Value::Bool(true),
        "{name}: made with --priorities"
    );
    let votes = export_votes(csv);
    assert_eq!(
        votes.len() as i64,
        int(&doc["n_votes"]),
        "{name}: votes read"
    );
    let mut found = Found::default();
    let mut geometry_floats = Floats::default();
    let mut raw_order = Order::default();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut previous_python: Option<BTreeMap<GroupId, GroupVotes>> = None;
    let mut previous_rust: Option<Tallies> = None;
    let ticks = arr(&doc["ticks"]);
    for (t, tick) in ticks.iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let cols = tids(&tick["rating_cols"]);
        let n_rows = arr(&tick["rating_rows"]).len();
        let meta: BTreeSet<Tid> = tids(&tick["meta_tids"]).into_iter().collect();
        let mod_out: BTreeSet<Tid> = tids(&tick["mod_out_effective"]).into_iter().collect();
        let extremity: Vec<f64> = arr(&tick["priorities_extremity"]).iter().map(flt).collect();
        let python: Vec<(Tid, f64)> = arr(&tick["comment_priorities"])
            .iter()
            .map(|e| (tid(&e[0]), flt(&e[1])))
            .collect();
        found.meta += python.iter().filter(|(t, _)| meta.contains(t)).count();

        // 2. What the engine read as previous is the update before's copy.
        let read = group_votes(&tick["priorities_prev_group_votes"]);
        found.check(
            &format!("{at}: the previous group votes the engine read"),
            &read,
            previous_python.as_ref().unwrap_or(&BTreeMap::new()),
        );

        // 1. The formula on Python's own inputs.
        let given = comment_priorities_of(Some(&read), &extremity, &meta, &cols, n_rows);
        found.check(&format!("{at}: skipped"), &given.skipped, &None);
        let inner: BTreeMap<Tid, f64> = arr(&tick["priorities_terms"])
            .iter()
            .map(|e| (tid(&e[0]), flt(&e[3])))
            .collect();
        found.priorities(
            &format!("{at} (Python's inputs)"),
            &given.values,
            &python,
            &cols,
            &inner,
        );

        // 3. The powers, on every recorded comment.
        let by_tid: BTreeMap<Tid, f64> = python.iter().copied().collect();
        for term in arr(&tick["priorities_terms"]) {
            let (t, seen) = (tid(&term[0]), count(&term[1]));
            let x = -(seen as f64) / 5.0;
            let two = flt(&term[2]);
            let inner = flt(&term[3]);
            let here = format!("{at}: comment {} terms", t.0);
            if !found.finite(&here, "python's 2 ** (-S / 5)", two)
                || !found.finite(&here, "python's inner", inner)
            {
                continue;
            }
            found.powers += 2;
            found.check(
                &format!("{at}: comment {} 2 ** ({x:e})", t.0),
                &py_pow(2.0, x).to_bits(),
                &two.to_bits(),
            );
            let engine = by_tid.get(&t).copied().unwrap();
            let square = py_pow(inner, 2.0);
            let here = format!("{at}: comment {} ({inner:e}) ** 2", t.0);
            if square.to_bits() != engine.to_bits()
                && !found.other_libm(&here, square, engine, Some(inner))
            {
                found.check(&here, &square.to_bits(), &engine.to_bits());
            }
            if x.exp2().to_bits() != two.to_bits() {
                found.exp2_differs += 1;
            }
            if (inner * inner).to_bits() != engine.to_bits() {
                found.square_by_multiplication_differs += 1;
            }
        }

        // 4. From this crate's own tallies and fold, Python's extremity.
        let prefix = &votes[..usize::try_from(int(&tick["n_votes_so_far"])).unwrap()];
        let raw = fold_raw(&raw_order, prefix);
        let moderated = raw.moderated(&mod_out);
        found.check(&format!("{at}: columns"), &moderated.cols().to_vec(), &cols);
        found.check(&format!("{at}: rows"), &moderated.n_rows(), &n_rows);
        let own = comment_priorities_of(
            previous_rust.as_ref().map(|p| &p.priority_group_votes),
            &extremity,
            &meta,
            moderated.cols(),
            moderated.n_rows(),
        );
        found.priorities(
            &format!("{at} (own tallies)"),
            &own.values,
            &python,
            &cols,
            &inner,
        );

        // 5. From this crate's own geometry too.
        let matrix = fold(&order, prefix, &mod_out);
        let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this = pca(&matrix, start);
        let geometry = project_comments(&this).unwrap();
        let chain = comment_priorities(previous_rust.as_ref(), &geometry, &meta, &matrix);
        found.check(&format!("{at}: own chain skipped"), &chain.skipped, &None);
        // The whole key set, both ways, and every value finite, before the
        // tolerance (which an infinity would pass: its bound is infinite too).
        found.same_comments(
            &format!("{at} (own chain)"),
            chain.values.keys(),
            python.iter().map(|(t, _)| t),
        );
        for (t, p) in &python {
            let here = format!("{at} (own chain) comment {}", t.0);
            match chain.values.get(t) {
                Some(r)
                    if !found.finite(&here, "rust", *r) || !found.finite(&here, "python", *p) => {}
                Some(r) => geometry_floats.add(*r, *p, &format!("{at} comment {}", t.0)),
                None => found
                    .differ
                    .push(format!("{at}: own chain has no comment {}", t.0)),
            }
        }

        // Carry: Python's copy, and this update's tallies computed here.
        let base: Vec<BaseCluster> = clusters(&tick["base_clusters"], |m| {
            Pid(i32::try_from(int(m)).unwrap())
        });
        let groups: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
        let tallies = tallies_of(&raw, &base, &groups).unwrap();
        found.check(
            &format!("{at}: this crate's priorities' copy"),
            &tallies.priority_group_votes,
            &group_votes(&tick["group_votes_priorities"]),
        );
        previous_python = Some(group_votes(&tick["group_votes_priorities"]));
        previous_rust = Some(tallies);
        raw_order = raw.order().clone();
        order = matrix.into_order();
        previous_pca = Some(this);
    }
    (found, geometry_floats, ticks.len())
}

fn assert_certified(name: &str) {
    let (found, geometry, updates) = certify(name);
    println!(
        "{name}: {updates} updates, {} priorities equal in their bits (Python's inputs and this crate's tallies), {} meta, {} powers equal; exp2 would differ {} times, inner * inner {} times; {} differences",
        found.bits_equal,
        found.meta,
        found.powers,
        found.exp2_differs,
        found.square_by_multiplication_differs,
        found.differ.len()
    );
    println!(
        "{name}: from this crate's own geometry: {} priorities, {} differ in their bits, largest difference {:e} ({})",
        geometry.values, geometry.bits_differ, geometry.max_abs, geometry.max_at
    );
    for d in &found.other_libm_square {
        println!("{name}: OTHER C LIBRARY {d}");
    }
    for d in found.differ.iter().chain(&geometry.over).take(20) {
        println!("{name}: DIFFERENCE {d}");
    }
    assert!(found.bits_equal > 0, "{name}: nothing was compared");
    assert!(
        found.differ.is_empty() && geometry.over.is_empty(),
        "{name}: {} differences from Python, {} outside the tolerance (the first 20 printed above)",
        found.differ.len(),
        geometry.over.len()
    );
}

#[test]
fn vw_ten_updates_match_python() {
    assert_certified("vw-10");
}

#[test]
fn vw_with_moderation_matches_python() {
    assert_certified("vw-moderation-5");
}

/// Comments 3 and 7 are meta from update 2, 3 alone from update 4.
#[test]
fn vw_with_meta_comments_matches_python() {
    assert_certified("vw-meta-5");
    let doc: Value = serde_json::from_str(RECORDINGS[2].2).unwrap();
    let tick = &arr(&doc["ticks"])[1];
    let meta = tids(&tick["meta_tids"]);
    assert_eq!(meta, vec![Tid(3), Tid(7)]);
    for e in arr(&tick["comment_priorities"]) {
        if meta.contains(&tid(&e[0])) {
            assert_eq!(flt(&e[1]), 49.0, "a meta comment's recorded priority");
        }
    }
}

#[test]
fn biodiversity_six_updates_match_python() {
    assert_certified("biodiversity-6");
}

#[test]
fn the_battery_single_cut_matches_python() {
    assert_certified("battery-vw-single-cut");
}

/// The early updates have one participant, one comment and one group.
#[test]
fn the_battery_every_vote_prefix_matches_python_from_one_vote() {
    assert_certified("battery-vw-every-vote-56");
}

/// Python's `inner ** 2` is the C library's `pow(inner, 2.0)`, and it is
/// not the same on every C library: on the rows of `C_LIBRARY_SQUARES` macOS
/// and glibc are one unit in the last place apart. Each row is checked by
/// exact arithmetic, independent of any `pow`: `x * x` is the correctly
/// rounded square, the fused `x * x - (x * x)` is the exact rounding error,
/// and the row's two values must be the two floats on either side of the
/// exact square (`x * x` and its neighbour on the error's side). `py_pow`
/// calls the same `pow` Python calls on the machine it runs on, so it is
/// asserted against its own platform's column (and only printed elsewhere).
/// An exact square (the meta comment's 7, recorded as `inner` with priority
/// 49) has no other candidate, and every platform must give it exactly. On
/// all 252 distinct `2 ** (-S / 5)` of the recordings (S from 0 to 345) the
/// two C libraries agreed.
#[test]
// The fused multiply-add is the exact arithmetic that checks the table (the
// rounding error of x * x, exact), never the computation under test; the
// crate's clippy configuration refuses it everywhere else.
#[allow(clippy::disallowed_methods)]
fn python_s_square_depends_on_the_c_library() {
    for (x, square, macos, glibc) in C_LIBRARY_SQUARES {
        let x = f64::from_bits(x);
        let rounded = x * x;
        assert_eq!(
            rounded.to_bits(),
            square,
            "the correctly rounded square of {x:e}"
        );
        let error = x.mul_add(x, -rounded);
        assert_ne!(error, 0.0, "{x:e}: an exact square has one candidate only");
        let other = if error > 0.0 {
            f64::from_bits(rounded.to_bits() + 1)
        } else {
            f64::from_bits(rounded.to_bits() - 1)
        };
        let candidates: BTreeSet<u64> = [rounded.to_bits(), other.to_bits()].into();
        let measured: BTreeSet<u64> = [macos, glibc].into();
        assert_eq!(
            measured, candidates,
            "pow({x:e}, 2): the two C libraries give the two floats on either side of the exact square"
        );
        let here = py_pow(x, 2.0).to_bits();
        println!("pow({x:e}, 2): here {here:#018x}, macOS {macos:#018x}, glibc {glibc:#018x}");
        match C_LIBRARY {
            CLibrary::Recordings => assert_eq!(here, glibc, "pow({x:e}, 2) on glibc"),
            CLibrary::MacOs => assert_eq!(here, macos, "pow({x:e}, 2) on macOS"),
            CLibrary::Other => {}
        }
    }
    let seven = f64::from(polis_math_outputs::priorities::META_PRIORITY);
    assert_eq!(seven.mul_add(seven, -(seven * seven)), 0.0);
    assert_eq!(
        py_pow(seven, 2.0).to_bits(),
        49.0_f64.to_bits(),
        "pow(7, 2) is exactly 49 everywhere"
    );
}

/// The allowance is the measured table and nothing more: on the recordings'
/// platform (glibc) and on an unmeasured C library nothing is let through; on
/// macOS on Apple silicon only a row's (x, glibc's value as recorded,
/// macOS's value as computed). One unit the other way, two units, one unit
/// on an input not in the table (7 squared one above 49, as a wrong `pow`
/// might give), and no recorded `inner` (any field other than the square)
/// are refused. The pinned case is biodiversity-6 update 6 comment 39.
#[test]
fn the_allowance_is_the_measured_squares_only() {
    let (x, _, macos, glibc) = C_LIBRARY_SQUARES[6];
    let inner = f64::from_bits(x);
    let (macos, glibc) = (f64::from_bits(macos), f64::from_bits(glibc));
    let up = |v: f64, n: u64| f64::from_bits(v.to_bits() + n);
    let down = |v: f64, n: u64| f64::from_bits(v.to_bits() - n);
    for library in [CLibrary::Recordings, CLibrary::MacOs, CLibrary::Other] {
        let macos_only = library == CLibrary::MacOs;
        assert_eq!(
            other_libm_square(macos, glibc, Some(inner), library),
            macos_only
        );
        assert!(!other_libm_square(glibc, macos, Some(inner), library));
        assert!(!other_libm_square(
            up(macos, 1),
            glibc,
            Some(inner),
            library
        ));
        assert!(!other_libm_square(
            down(glibc, 1),
            glibc,
            Some(inner),
            library
        ));
        assert!(!other_libm_square(
            macos,
            glibc,
            Some(up(inner, 1)),
            library
        ));
        assert!(!other_libm_square(macos, glibc, None, library));
        assert!(!other_libm_square(up(49.0, 1), 49.0, Some(7.0), library));
    }
    for (x, _, macos, glibc) in C_LIBRARY_SQUARES {
        let (x, m, g) = (
            f64::from_bits(x),
            f64::from_bits(macos),
            f64::from_bits(glibc),
        );
        assert!(other_libm_square(m, g, Some(x), CLibrary::MacOs));
        assert!(!other_libm_square(g, m, Some(x), CLibrary::MacOs));
    }
    // The recorded value (glibc's) against this platform's pow.
    let here = py_pow(inner, 2.0);
    let allowed = other_libm_square(here, glibc, Some(inner), C_LIBRARY);
    match C_LIBRARY {
        CLibrary::Recordings => {
            assert_eq!(here.to_bits(), glibc.to_bits());
            assert!(!allowed);
        }
        CLibrary::MacOs => {
            assert_eq!(here.to_bits(), macos.to_bits());
            assert!(allowed);
        }
        CLibrary::Other => assert!(!allowed),
    }
}
