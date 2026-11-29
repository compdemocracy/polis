//! The PCA against the ordered-arithmetic Python engine (delphi/polismath at
//! 2e834d024, whose `pca.py` is the one 7699a207a introduced) on more than
//! one public conversation and more than two updates, and against today's
//! engine with the sizes of the differences:
//!
//! - vw in ten updates (the cut of `recorded/vw-kswitch.json`);
//! - vw in five updates with comments moderated out and back in (the cut
//!   and moderation of `recorded/vw-moderation.json`, the fold given the set
//!   the engine held);
//! - biodiversity in six updates (the cut of `kmeans/biodiversity.json`).
//!
//! This crate's fold and PCA run as a chain, each update warm from its own
//! previous components; nothing recorded enters it but the moderated-out
//! set. The ordered recordings hold the components in full and the centre
//! and projections as an FNV-1a 64 digest of their bit patterns; all three
//! must be equal to the bit, with the row and column orders. Today's engine
//! (its BLAS power step) is compared on the projections within
//! `1e-6 + 1e-4 * max(|a|, |b|)`, the largest difference printed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use polis_pca_kmeans::{Order, Pca, Pid, Tid, fold, pca, project};
use serde_json::Value;
use support::recorded::{Floats, arr, export_votes, float, int, pid, point};

/// Public exports, agree = +1, decoded through the contracts' typed choice.
const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
const BIODIVERSITY_VOTES: &str = include_str!(
    "../../../delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"
);
const ORDERED_VW: &str = include_str!("fixtures/recorded/ordered-vw-10.json");
const ORDERED_VW_MODERATION: &str = include_str!("fixtures/recorded/ordered-vw-moderation-5.json");
const ORDERED_BIODIVERSITY: &str = include_str!("fixtures/recorded/ordered-biodiversity-6.json");
const EDGE_VW: &str = include_str!("fixtures/recorded/vw-kswitch.json");
const EDGE_VW_MODERATION: &str = include_str!("fixtures/recorded/vw-moderation.json");
const EDGE_BIODIVERSITY: &str = include_str!("fixtures/kmeans/biodiversity.json");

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

#[test]
fn fnv_is_the_published_fnv_1a_64() {
    // FNV-1a 64 of the empty input is its offset basis.
    assert_eq!(fnv([]), 0xcbf2_9ce4_8422_2325);
}

#[test]
fn pca_chain_equals_the_ordered_engine_to_the_bit_and_today_s_within_the_tolerance() {
    let mut failures = Vec::new();
    for (name, csv, ordered, edge) in [
        ("vw in ten updates", VW_VOTES, ORDERED_VW, EDGE_VW),
        (
            "vw in five updates with moderation",
            VW_VOTES,
            ORDERED_VW_MODERATION,
            EDGE_VW_MODERATION,
        ),
        (
            "biodiversity in six updates",
            BIODIVERSITY_VOTES,
            ORDERED_BIODIVERSITY,
            EDGE_BIODIVERSITY,
        ),
    ] {
        let ordered: Value = serde_json::from_str(ordered).unwrap();
        let edge: Value = serde_json::from_str(edge).unwrap();
        let votes = export_votes(csv);
        assert_eq!(votes.len() as i64, int(&ordered["n_votes"]), "{name}");
        let (oticks, eticks) = (arr(&ordered["ticks"]), arr(&edge["ticks"]));
        assert_eq!(oticks.len(), eticks.len(), "{name}: the same cut");
        let mut order = Order::default();
        let mut previous: Option<Pca> = None;
        let mut comps_bits_differ = 0usize;
        let mut comps_max = 0.0_f64;
        let mut against_edge = Floats::default();
        for (t, (ot, et)) in oticks.iter().zip(eticks).enumerate() {
            let at = format!("{name} update {}", t + 1);
            let n = int(&ot["n_votes_so_far"]);
            assert_eq!(n, int(&et["n_votes_so_far"]), "{at}: the same cut");
            let moderated: BTreeSet<Tid> = arr(&ot["mod_out_effective"])
                .iter()
                .map(|x| Tid(i32::try_from(int(x)).unwrap()))
                .collect();
            let matrix = fold(&order, &votes[..n as usize], &moderated);
            let start = previous.as_ref().map_or(&[][..], |p| &p.comps[..]);
            let this = pca(&matrix, start);
            let proj = project(&matrix, &this);

            let rows: Vec<Pid> = arr(&ot["proj_pids"]).iter().map(pid).collect();
            if matrix.rows() != rows.as_slice() {
                failures.push(format!("{at}: row order differs from the ordered engine's"));
            }
            let cols: Vec<i64> = arr(&ot["cols"]).iter().map(int).collect();
            let rust_cols: Vec<i64> = matrix.cols().iter().map(|c| i64::from(c.0)).collect();
            if rust_cols != cols {
                failures.push(format!(
                    "{at}: column order differs from the ordered engine's"
                ));
            }
            let py_comps: Vec<Vec<f64>> = arr(&ot["comps"])
                .iter()
                .map(|c| arr(c).iter().map(float).collect())
                .collect();
            let mut first: Option<String> = None;
            for (i, (rc, pc)) in this.comps.iter().zip(&py_comps).enumerate() {
                assert_eq!(rc.len(), pc.len(), "{at}: component {i} length");
                for (j, (r, p)) in rc.iter().zip(pc).enumerate() {
                    if r.to_bits() != p.to_bits() {
                        comps_bits_differ += 1;
                        comps_max = comps_max.max((r - p).abs());
                        first.get_or_insert_with(|| {
                            format!(
                                "{at}: component {i}, column {} (comment {}): rust {r:e} ({:#018x}), ordered python {p:e} ({:#018x})",
                                j,
                                cols.get(j).copied().unwrap_or(-1),
                                r.to_bits(),
                                p.to_bits()
                            )
                        });
                    }
                }
            }
            if this.comps.len() != py_comps.len() {
                failures.push(format!("{at}: number of components differs"));
            }
            if let Some(f) = first {
                failures.push(format!("first component difference: {f}"));
            }
            if fnv(this.center.iter().copied()) != ot["center_fnv"].as_u64().unwrap() {
                failures.push(format!("{at}: the centre's digest differs"));
            }
            if fnv(proj.iter().flat_map(|p| p.iter().copied())) != ot["proj_fnv"].as_u64().unwrap()
            {
                failures.push(format!("{at}: the projections' digest differs"));
            }

            // Against today's engine, by participant.
            for ((p, rust), (epid, epy)) in matrix
                .rows()
                .iter()
                .zip(&proj)
                .zip(arr(&et["proj_pids"]).iter().zip(arr(&et["proj"])))
            {
                assert_eq!(*p, pid(epid), "{at}: today's engine's row order");
                let epy = point(epy);
                for i in 0..2 {
                    against_edge.add(rust[i], epy[i], &format!("{at} participant {} [{i}]", p.0));
                }
            }
            order = matrix.into_order();
            previous = Some(this);
        }
        println!(
            "{name}: against the ordered engine: {} updates, components {comps_bits_differ} bits differ (largest {comps_max:e}), centre and projections by digest",
            oticks.len()
        );
        println!(
            "{name}: against today's engine: projections {} floats, {} differ in their bits, largest difference {:e} ({})",
            against_edge.values,
            against_edge.bits_differ,
            against_edge.max_abs,
            against_edge.max_at
        );
        failures.extend(against_edge.over);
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
