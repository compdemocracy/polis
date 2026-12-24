//! Comment projection and comment extremity (`pca::project_comments`)
//! against the Python engine (`pca_project_cmnts` and
//! `compute_comment_extremity` in `delphi/polismath/pca_kmeans_rep/pca.py`,
//! written into its document by `Conversation._apply_legacy_blob_shape` as
//! `pca.comment-projection` and `pca.comment-extremity`):
//!
//! - this crate's fold, PCA and comment geometry as a chain over the same
//!   three cuts as `recorded_pca.rs` (vw in ten updates, vw in five with
//!   moderation, biodiversity in six), against the ordered-arithmetic
//!   engine's document to the bit (by digest), and against today's engine's
//!   document within `1e-6 + 1e-4 * max(|a|, |b|)`, the largest difference
//!   printed (`fixtures/comment-geometry/`, PROVENANCE.txt there);
//! - the geometry from the engine's own centre and components equals the
//!   geometry in the same document to the bit, on the restart recordings'
//!   documents (`fixtures/recorded/vw-restart*-production.json`: today's
//!   engine under Linux aarch64 with glibc);
//! - the degenerate conversations (no vote, one participant, one comment,
//!   two by two), against the engine's own output;
//! - the norm: numpy's `linalg.norm` on 2-vectors, not `hypot`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use polis_math_outputs::comment_geometry::{CommentGeometryError, norm_2, project_comments};
use polis_pca_kmeans::axis::restore_axis;
use polis_pca_kmeans::{Order, Pca, Pid, Tid, Vote, VoteChoice, fold, pca};
use serde_json::Value;
use support::fixtures::text;
use support::recorded::{Floats, arr, export_votes, float, int};

/// Public exports, agree = +1, decoded through the contracts' typed choice.
static VW_VOTES: LazyLock<&'static str> = LazyLock::new(|| text("vw/votes.csv"));
static BIODIVERSITY_VOTES: LazyLock<&'static str> =
    LazyLock::new(|| text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
static ORDERED_VW: LazyLock<&'static str> =
    LazyLock::new(|| text("comment-geometry/ordered-vw-10.json"));
static ORDERED_VW_MODERATION: LazyLock<&'static str> =
    LazyLock::new(|| text("comment-geometry/ordered-vw-moderation-5.json"));
static ORDERED_BIODIVERSITY: LazyLock<&'static str> =
    LazyLock::new(|| text("comment-geometry/ordered-biodiversity-6.json"));
static EDGE_VW: LazyLock<&'static str> = LazyLock::new(|| text("comment-geometry/edge-vw-10.json"));
static EDGE_VW_MODERATION: LazyLock<&'static str> =
    LazyLock::new(|| text("comment-geometry/edge-vw-moderation-5.json"));
static EDGE_BIODIVERSITY: LazyLock<&'static str> =
    LazyLock::new(|| text("comment-geometry/edge-biodiversity-6.json"));
/// The restart recordings, each from its own Python run: the Linux aarch64
/// recordings, and the two first recorded on x86_64 (fixtures/recorded-x86_64,
/// its PROVENANCE.txt), read on every host.
static RESTART: LazyLock<[(&'static str, &'static str); 5]> = LazyLock::new(|| {
    [
        (
            "vw-restart-production",
            text("recorded/vw-restart-production.json"),
        ),
        (
            "vw-restart2-production",
            text("recorded/vw-restart2-production.json"),
        ),
        (
            "vw-restart3-production",
            text("recorded/vw-restart3-production.json"),
        ),
        (
            "x86_64 vw-restart2-production",
            text("recorded-x86_64/vw-restart2-production.json"),
        ),
        (
            "x86_64 vw-restart3-production",
            text("recorded-x86_64/vw-restart3-production.json"),
        ),
    ]
});
/// FNV-1a 64 over the little-endian bytes of each value's bit pattern, as
/// the recording script computes it.
fn fnv(values: impl IntoIterator<Item = f64>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in values {
        for byte in v.to_bits().to_le_bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

fn tids(v: &Value) -> Vec<Tid> {
    arr(v)
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect()
}

/// A plain JSON number of a document (read back exactly: float_roundtrip).
fn number(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

/// The served projection and the extremity, from column order into the
/// document's comment order (`tids`), as the engine's writer permutes them.
fn in_document_order(
    cols: &[Tid],
    doc_tids: &[Tid],
    served: &[Vec<f64>; 2],
    extremity: &[f64],
) -> Result<([Vec<f64>; 2], Vec<f64>), String> {
    // Every Rust row is whole before any entry is picked: an entry beyond the
    // columns would otherwise never be read.
    for (what, len) in [
        ("projection [0]", served[0].len()),
        ("projection [1]", served[1].len()),
        ("extremity", extremity.len()),
    ] {
        if len != cols.len() {
            return Err(format!("{what} has {len} entries, {} columns", cols.len()));
        }
    }
    let at: BTreeMap<Tid, usize> = cols.iter().enumerate().map(|(i, t)| (*t, i)).collect();
    if at.len() != cols.len() {
        return Err(format!("{} columns, {} distinct", cols.len(), at.len()));
    }
    if at.len() != doc_tids.len() {
        return Err(format!(
            "{} columns, {} document comments",
            at.len(),
            doc_tids.len()
        ));
    }
    let mut index = Vec::with_capacity(doc_tids.len());
    for t in doc_tids {
        index.push(
            *at.get(t)
                .ok_or_else(|| format!("comment {} has no column", t.0))?,
        );
    }
    let pick = |values: &[f64]| index.iter().map(|i| values[*i]).collect::<Vec<f64>>();
    Ok(([pick(&served[0]), pick(&served[1])], pick(extremity)))
}

#[test]
fn comment_geometry_chain_equals_the_ordered_engine_to_the_bit_and_today_s_within_the_tolerance() {
    let mut failures = Vec::new();
    for (name, csv, ordered, edge) in [
        ("vw in ten updates", *VW_VOTES, *ORDERED_VW, *EDGE_VW),
        (
            "vw in five updates with moderation",
            *VW_VOTES,
            *ORDERED_VW_MODERATION,
            *EDGE_VW_MODERATION,
        ),
        (
            "biodiversity in six updates",
            *BIODIVERSITY_VOTES,
            *ORDERED_BIODIVERSITY,
            *EDGE_BIODIVERSITY,
        ),
    ] {
        let ordered: Value = serde_json::from_str(ordered).unwrap();
        let edge: Value = serde_json::from_str(edge).unwrap();
        let votes = export_votes(csv);
        assert_eq!(votes.len() as i64, int(&ordered["n_votes"]), "{name}");
        assert_eq!(votes.len() as i64, int(&edge["n_votes"]), "{name}");
        let (oticks, eticks) = (arr(&ordered["ticks"]), arr(&edge["ticks"]));
        assert_eq!(oticks.len(), eticks.len(), "{name}: the same cut");
        let mut order = Order::default();
        let mut previous: Option<Pca> = None;
        let mut projection = Floats::default();
        let mut extremity = Floats::default();
        let mut comments = 0usize;
        for (t, (ot, et)) in oticks.iter().zip(eticks).enumerate() {
            let at = format!("{name} update {}", t + 1);
            let n = int(&ot["n_votes_so_far"]);
            assert_eq!(n, int(&et["n_votes_so_far"]), "{at}: the same cut");
            let moderated: BTreeSet<Tid> = tids(&ot["mod_out_effective"]).into_iter().collect();
            let matrix = fold(&order, &votes[..n as usize], &moderated);
            let start = previous.as_ref().map_or(&[][..], |p| &p.comps[..]);
            let this = pca(&matrix, start);
            let geometry = project_comments(&this).unwrap();
            assert_eq!(
                geometry.projection.len(),
                matrix.n_cols(),
                "{at}: one per column"
            );
            comments += matrix.n_cols();

            if matrix.cols() != tids(&ot["cols"]).as_slice() {
                failures.push(format!(
                    "{at}: column order differs from the ordered engine's"
                ));
            }
            // The input: the centre is the ordered engine's to the bit (the
            // components are held by recorded_pca.rs).
            if fnv(this.center.iter().copied()) != ot["center_fnv"].as_u64().unwrap() {
                failures.push(format!("{at}: the centre's digest differs"));
            }
            let served = geometry.served_projection();
            match in_document_order(
                matrix.cols(),
                &tids(&ot["tids"]),
                &served,
                &geometry.extremity,
            ) {
                Err(e) => failures.push(format!("{at}: ordered engine's comment order: {e}")),
                Ok((p, e)) => {
                    if fnv(p[0].iter().chain(&p[1]).copied())
                        != ot["projection_fnv"].as_u64().unwrap()
                    {
                        failures.push(format!("{at}: the comment projection's digest differs"));
                    }
                    if fnv(e.iter().copied()) != ot["extremity_fnv"].as_u64().unwrap() {
                        failures.push(format!("{at}: the comment extremity's digest differs"));
                    }
                }
            }
            let doc_tids = tids(&et["tids"]);
            match in_document_order(matrix.cols(), &doc_tids, &served, &geometry.extremity) {
                Err(e) => failures.push(format!("{at}: today's engine's comment order: {e}")),
                Ok((p, e)) => {
                    let py_p = arr(&et["projection"]);
                    let py_e = arr(&et["extremity"]);
                    assert_eq!(py_e.len(), doc_tids.len(), "{at}: today's extremity length");
                    assert_eq!(py_p.len(), 2, "{at}: today's two components");
                    for (k, component) in py_p.iter().enumerate() {
                        assert_eq!(
                            arr(component).len(),
                            doc_tids.len(),
                            "{at}: today's projection [{k}] length"
                        );
                    }
                    for (j, tid) in doc_tids.iter().enumerate() {
                        for k in 0..2 {
                            projection.add(
                                p[k][j],
                                float(&arr(&py_p[k])[j]),
                                &format!("{at} comment {} [{k}]", tid.0),
                            );
                        }
                        extremity.add(e[j], float(&py_e[j]), &format!("{at} comment {}", tid.0));
                    }
                }
            }
            order = matrix.into_order();
            previous = Some(this);
        }
        println!(
            "{name}: against the ordered engine: {} updates, {comments} comment entries, projection and extremity by digest",
            oticks.len()
        );
        for (kind, f) in [("projection", &projection), ("extremity", &extremity)] {
            println!(
                "{name}: against today's engine: {kind} {} floats, {} differ in their bits, largest difference {:e} ({})",
                f.values, f.bits_differ, f.max_abs, f.max_at
            );
        }
        failures.extend(projection.over);
        failures.extend(extremity.over);
    }
    for f in &failures {
        println!("DIFFERENCE {f}");
    }
    assert!(
        failures.is_empty(),
        "{} differences (printed above)",
        failures.len()
    );
}

#[test]
fn comment_geometry_from_the_engine_s_own_pca_equals_its_document_to_the_bit() {
    let mut failures = Vec::new();
    for (name, recording) in *RESTART {
        let doc: Value = serde_json::from_str(recording).unwrap();
        let mut values = 0usize;
        for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
            let at = format!("{name} update {}", t + 1);
            let written = &tick["document"]["pca"];
            // The centre is written on the served axis; the components as computed.
            let this = Pca {
                center: arr(&written["center"])
                    .iter()
                    .map(|c| restore_axis(number(c)))
                    .collect(),
                comps: arr(&written["comps"])
                    .iter()
                    .map(|c| arr(c).iter().map(number).collect())
                    .collect(),
            };
            let geometry = project_comments(&this).unwrap();
            let served = geometry.served_projection();
            let py_p = arr(&written["comment-projection"]);
            let py_e = arr(&written["comment-extremity"]);
            assert_eq!(py_p.len(), 2, "{at}: two components");
            assert_eq!(
                py_e.len(),
                this.center.len(),
                "{at}: one extremity per comment"
            );
            for k in 0..2 {
                assert_eq!(
                    arr(&py_p[k]).len(),
                    this.center.len(),
                    "{at}: component {k}"
                );
                assert_eq!(
                    served[k].len(),
                    this.center.len(),
                    "{at}: rust's projection [{k}] length"
                );
                for (j, (r, p)) in served[k].iter().zip(arr(&py_p[k])).enumerate() {
                    values += 1;
                    if r.to_bits() != number(p).to_bits() {
                        failures.push(format!(
                            "{at}: projection [{k}] entry {j}: rust {r:e}, python {p}"
                        ));
                    }
                }
            }
            assert_eq!(
                geometry.extremity.len(),
                this.center.len(),
                "{at}: rust's extremity length"
            );
            for (j, (r, p)) in geometry.extremity.iter().zip(py_e).enumerate() {
                values += 1;
                if r.to_bits() != number(p).to_bits() {
                    failures.push(format!("{at}: extremity entry {j}: rust {r:e}, python {p}"));
                }
            }
        }
        println!("{name}: {values} values, every one equal in its bits unless listed below");
    }
    for f in &failures {
        println!("DIFFERENCE {f}");
    }
    assert!(
        failures.is_empty(),
        "{} differences (printed above)",
        failures.len()
    );
}

fn vote(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> Vote {
    Vote {
        pid: Pid(pid),
        tid: Tid(tid),
        choice,
        created,
    }
}

/// A degenerate conversation: its name, its votes, and the engine's centre,
/// components, comment projection and extremity, as bit patterns.
struct Case(
    &'static str,
    Vec<Vote>,
    Vec<u64>,
    Vec<Vec<u64>>,
    Vec<[u64; 2]>,
    Vec<u64>,
);

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|v| v.to_bits()).collect()
}

/// The degenerate conversations, against the engine's own output: the same
/// votes given to `Conversation.update_votes`, then `_compute_pca`, then
/// `pca_project_cmnts` (padded to two) and `compute_comment_extremity`, as
/// `_apply_legacy_blob_shape` calls them (delphi/polismath at afce86984,
/// Python 3.12.15, numpy 1.26.4, arm64, one BLAS thread; the bit patterns
/// below are what it printed). Through `to_dict` the engine writes the
/// projection on the served axis, so its zeros are written `-0.0`, as
/// `served_projection` writes them; with no vote it writes its empty
/// contract instead (`[[], []]` and `[]`).
#[test]
fn degenerate_conversations_give_the_engine_s_geometry() {
    use VoteChoice::{Agree, Disagree, Pass};
    let cases: [Case; 4] = [
        Case(
            "no vote",
            vec![],
            vec![0x0],
            vec![vec![0x0], vec![0x0]],
            vec![[0x0, 0x0]],
            vec![0x0],
        ),
        Case(
            "one participant",
            vec![
                vote(7, 1, Agree, 101),
                vote(7, 2, Disagree, 102),
                vote(7, 3, Pass, 103),
            ],
            vec![0x3ff0_0000_0000_0000, 0xbff0_0000_0000_0000, 0x0],
            vec![vec![0x0, 0x0, 0x0]],
            vec![[0x0, 0x0]; 3],
            vec![0x0; 3],
        ),
        Case(
            "one comment",
            vec![
                vote(1, 4, Agree, 101),
                vote(2, 4, Disagree, 102),
                vote(3, 4, Agree, 103),
            ],
            vec![0x3fd5_5555_5555_5555],
            vec![vec![0x3ff0_0000_0000_0000]],
            vec![[0x0, 0x0]],
            vec![0x0],
        ),
        Case(
            "two by two",
            vec![
                vote(1, 1, Agree, 111),
                vote(1, 2, Disagree, 112),
                vote(2, 1, Disagree, 121),
                vote(2, 2, Disagree, 122),
            ],
            vec![0x0, 0xbff0_0000_0000_0000],
            vec![vec![0x3ff0_0000_0000_0000, 0x0], vec![0x0, 0x0]],
            vec![[0x3ff6_a09e_667f_3bcd, 0x0], [0x0, 0x0]],
            vec![0x3ff6_a09e_667f_3bcd, 0x0],
        ),
    ];
    for Case(name, votes, center, comps, projection, extremity) in cases {
        let matrix = fold(&Order::default(), &votes, &BTreeSet::new());
        let this = pca(&matrix, &[]);
        assert_eq!(bits(&this.center), center, "{name}: centre");
        let rust_comps: Vec<Vec<u64>> = this.comps.iter().map(|c| bits(c)).collect();
        assert_eq!(rust_comps, comps, "{name}: components");
        let geometry = project_comments(&this).unwrap();
        let rust_projection: Vec<[u64; 2]> = geometry
            .projection
            .iter()
            .map(|p| [p[0].to_bits(), p[1].to_bits()])
            .collect();
        assert_eq!(rust_projection, projection, "{name}: projection");
        assert_eq!(bits(&geometry.extremity), extremity, "{name}: extremity");
        // Served: every value through the axis, so a +0.0 is written -0.0
        // and the two by two's first comment is written negated.
        let served = geometry.served_projection();
        for (k, column) in served.iter().enumerate() {
            for (s, p) in column.iter().zip(&geometry.projection) {
                assert_eq!(s.to_bits(), (-p[k]).to_bits(), "{name}: served [{k}]");
            }
        }
    }
}

#[test]
fn no_centre_entry_gives_no_comment_and_bad_shapes_are_refused() {
    let empty = Pca {
        center: vec![],
        comps: vec![vec![], vec![]],
    };
    let geometry = project_comments(&empty).unwrap();
    assert!(geometry.projection.is_empty() && geometry.extremity.is_empty());
    assert_eq!(
        geometry.served_projection(),
        [Vec::<f64>::new(), Vec::new()]
    );
    let three = Pca {
        center: vec![0.5],
        comps: vec![vec![1.0]; 3],
    };
    assert_eq!(
        project_comments(&three),
        Err(CommentGeometryError::TooManyComponents { components: 3 })
    );
    let short = Pca {
        center: vec![0.5, 0.25],
        comps: vec![vec![1.0, 0.0], vec![0.0]],
    };
    assert_eq!(
        project_comments(&short),
        Err(CommentGeometryError::ComponentLength {
            component: 1,
            len: 1,
            center: 2
        })
    );
}

/// numpy's `linalg.norm(x, axis=1)` on 2-vectors, printed by numpy 1.26.4
/// (Python 3.12.15, arm64): the inputs and the result as bit patterns.
/// numpy squares, adds and takes the square root, and so does `norm_2`.
/// The second and third rows are where the squares overflow and underflow:
/// numpy gives inf and 0.0 where `hypot` gives about 1.4e200 and 1.4e-200.
/// The last three are rows where Python's `math.hypot` gave another last
/// bit than numpy; whether Rust's `hypot` (the platform's libm) does too is
/// printed, not asserted.
#[test]
fn the_norm_is_numpy_s_not_hypot() {
    let cases: [(u64, u64, u64); 7] = [
        (
            0x4008_0000_0000_0000,
            0x4010_0000_0000_0000,
            0x4014_0000_0000_0000,
        ),
        (
            0x6974_e718_d7d7_625a,
            0x6974_e718_d7d7_625a,
            0x7ff0_0000_0000_0000,
        ),
        (0x1668_7e92_154e_f7ac, 0x1668_7e92_154e_f7ac, 0x0),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000, 0x0),
        (
            0x3ffa_7740_63d7_841c,
            0xbffa_614e_df8f_f834,
            0x4002_af13_0cf0_9299,
        ),
        (
            0xbff3_2f1d_069a_ab42,
            0x4001_ee39_885d_aee6,
            0x4004_55c2_2e8f_458c,
        ),
        (
            0xbffb_5492_cc73_3dec,
            0xc000_4f50_84e7_6f92,
            0x4005_4722_20f4_852d,
        ),
    ];
    for (i, (a, b, numpy)) in cases.into_iter().enumerate() {
        let (a, b) = (f64::from_bits(a), f64::from_bits(b));
        assert_eq!(norm_2([a, b]).to_bits(), numpy, "norm of [{a:e}, {b:e}]");
        let hypot = a.hypot(b);
        if i == 1 || i == 2 {
            assert!(hypot.is_finite() && hypot > 0.0, "hypot of [{a:e}, {b:e}]");
        }
        println!(
            "[{a:e}, {b:e}]: numpy and norm_2 {:#018x}, Rust's hypot {:#018x}",
            numpy,
            hypot.to_bits()
        );
    }
}
