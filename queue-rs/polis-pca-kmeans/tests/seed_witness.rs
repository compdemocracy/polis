//! The seed (a chain's starting state, built from the Python engine's stored
//! document through the one axis function) against what the crate already
//! certifies:
//!
//! - the public vw conversation's stored document (`delphi/real_data`): the
//!   seed's centre is the Python engine's own centre (the export's column
//!   means, agree = +1), so a comment nearly everyone agreed with is on
//!   agree's side, and this crate's PCA from the same votes, warm from the
//!   seed, gives the same centre;
//! - the ordered engine's PCA recordings: a document written from update n
//!   seeds a PCA whose update n + 1 equals the recording to the bit (rows,
//!   columns, components, centre and projections by digest);
//! - the k-means recordings: a document written from update n seeds a
//!   k-means update n + 1 whose in-conversation set, base clusters, grouping
//!   for the stored k and chosen k equal the recording (discrete values
//!   exact, floats within `1e-6 + 1e-4 * max(|a|, |b|)`). What the
//!   document does not hold (the other k's groupings, the smoother's
//!   counter) is counted and printed, not asserted.
//!
//! Each document is written as served (centres through `emit_axis`), turned
//! into JSON text and parsed back, as a job reads `math_main` from Postgres.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use polis_pca_kmeans::axis::{emit_axis, emit_point, restore_axis};
use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, ClusterId, GroupCluster, KmeansInput, Point, VoteCounts, kmeans_update,
};
use polis_pca_kmeans::seed::{Seed, seed_from_document};
use polis_pca_kmeans::{Pca, Pid, Tid, VoteChoice, fold, pca, project};
use serde_json::{Value, json};
use support::recorded::{Floats, arr, export_votes, float, int, pid, point};

const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
/// The public vw conversation's stored math document, as served (the
/// repository's copy of the public dataset).
const VW_DOCUMENT: &str = include_str!(
    "../../../delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/r6vbnhffkxbd7ifmfbdrd_math_blob.json"
);
const BIODIVERSITY_VOTES: &str = include_str!(
    "../../../delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"
);
const ORDERED_VW: &str = include_str!("fixtures/recorded/ordered-vw-10.json");
const ORDERED_VW_MODERATION: &str = include_str!("fixtures/recorded/ordered-vw-moderation-5.json");
const ORDERED_BIODIVERSITY: &str = include_str!("fixtures/recorded/ordered-biodiversity-6.json");
const KMEANS_VW: &str = include_str!("fixtures/kmeans/vw.json");
const KMEANS_BIODIVERSITY: &str = include_str!("fixtures/kmeans/biodiversity.json");
const KSWITCH_VW: &str = include_str!("fixtures/recorded/vw-kswitch.json");
const MODERATION_VW: &str = include_str!("fixtures/recorded/vw-moderation.json");

/// FNV-1a 64 over the little-endian bytes of each value's bits, as the
/// recording script computes it (the same as `recorded_pca.rs`).
fn fnv(values: impl IntoIterator<Item = f64>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in values {
        for byte in v.to_bits().to_le_bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// A document as a job reads it: JSON text parsed back.
fn as_read(doc: &Value) -> Value {
    serde_json::from_str(&doc.to_string()).unwrap()
}

fn seed_of(doc: &Value) -> Seed {
    let seed = seed_from_document(&as_read(doc)).unwrap();
    // The seed is storable and reads back as itself.
    let (p, k) = seed.to_bytes().unwrap();
    let again = Seed::from_bytes(&p, &k).unwrap();
    assert_eq!(again.to_bytes().unwrap(), (p, k));
    seed
}

fn bits_of<N: Clone>(cs: &[Cluster<N>]) -> Vec<(ClusterId, Vec<N>, [u64; 2])> {
    cs.iter()
        .map(|c| {
            (
                c.id,
                c.members.clone(),
                [c.center[0].to_bits(), c.center[1].to_bits()],
            )
        })
        .collect()
}

fn ids_members<N: Clone>(cs: &[Cluster<N>]) -> Vec<(ClusterId, Vec<N>)> {
    cs.iter().map(|c| (c.id, c.members.clone())).collect()
}

fn clusters<N>(v: &Value, member: impl Fn(&Value) -> N) -> Vec<Cluster<N>> {
    arr(v)
        .iter()
        .map(|c| Cluster {
            id: int(&c["id"]),
            members: arr(&c["members"]).iter().map(&member).collect(),
            center: point(&c["center"]),
        })
        .collect()
}

#[test]
fn a_seed_from_a_stored_document_puts_a_known_agree_on_pythons_side() {
    let doc: Value = serde_json::from_str(VW_DOCUMENT).unwrap();
    let served: Vec<f64> = arr(&doc["pca"]["center"])
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let seed = seed_of(&doc);
    let votes = export_votes(VW_VOTES);

    // The comment the export shows most agreed with: latest vote per
    // participant, the largest share of agrees over at least ten votes.
    let mut latest: BTreeMap<(Pid, Tid), VoteChoice> = BTreeMap::new();
    for v in &votes {
        latest.insert((v.pid, v.tid), v.choice);
    }
    let mut tally: BTreeMap<Tid, (u32, u32)> = BTreeMap::new();
    for ((_, tid), choice) in &latest {
        let t = tally.entry(*tid).or_default();
        t.1 += 1;
        if *choice == VoteChoice::Agree {
            t.0 += 1;
        }
    }
    let (agreed, (agrees, seen)) = tally
        .iter()
        .filter(|(_, (_, n))| *n >= 10)
        .max_by(|a, b| {
            let share = |x: &(u32, u32)| f64::from(x.0) / f64::from(x.1);
            share(a.1).total_cmp(&share(b.1))
        })
        .map(|(t, c)| (*t, *c))
        .unwrap();
    println!(
        "the most agreed comment: {} ({agrees} of {seen} agree)",
        agreed.0
    );
    let col = seed
        .pca
        .order
        .cols
        .iter()
        .position(|t| *t == agreed)
        .unwrap();

    // Served on the wire's axis; on the engine's axis after the seed.
    let wire_side = f64::from(VoteChoice::Agree.wire()).signum();
    let engine_side = VoteChoice::Agree.semantic_value().signum();
    assert_eq!(served[col].signum(), wire_side, "served on the wire's axis");
    assert_eq!(
        seed.pca.pca.center[col].signum(),
        engine_side,
        "the seed puts a known agree on the engine's (Python's internal) side"
    );
    assert_eq!(
        seed.pca.pca.center[col].to_bits(),
        restore_axis(served[col]).to_bits()
    );

    // Python's internal centre is the column means of the export (agree =
    // +1); this crate's PCA, from the same votes and warm from the seed,
    // computes it again: every column within the tolerance.
    let matrix = fold(&seed.pca.order, &votes, &BTreeSet::new());
    assert_eq!(
        matrix.cols(),
        seed.pca.order.cols.as_slice(),
        "the document's column order holds"
    );
    let this = pca(&matrix, &seed.pca.pca.comps);
    let mut centre = Floats::default();
    for (i, (rust, seeded)) in this.center.iter().zip(&seed.pca.pca.center).enumerate() {
        centre.add(*rust, *seeded, &format!("comment {}", matrix.cols()[i].0));
    }
    println!(
        "vw stored document: centre {} values, largest difference {:e} ({})",
        centre.values, centre.max_abs, centre.max_at
    );
    assert_eq!(centre.values, served.len());
    assert!(centre.over.is_empty(), "{:?}", centre.over);

    // The base clusters too: each restored centre is where this crate's
    // projections of its members are, on the same side.
    let proj = project(&matrix, &this);
    let at: BTreeMap<Pid, Point> = matrix.rows().iter().copied().zip(proj).collect();
    let mut same_side = 0usize;
    let mut checked = 0usize;
    for c in &seed.kmeans.state.base_clusters {
        let n = c.members.len() as f64;
        for (i, centre) in c.center.iter().enumerate() {
            let mut mean = 0.0;
            for m in &c.members {
                mean += at[m][i] / n;
            }
            if centre.abs() > 0.1 {
                checked += 1;
                same_side += usize::from(mean.signum() == centre.signum());
            }
        }
    }
    println!(
        "vw stored document: base centres on the side of their members: {same_side} of {checked}"
    );
    assert_eq!(
        same_side, checked,
        "every base centre is on its members' side"
    );
}

#[test]
fn a_seed_from_python_s_stored_pca_reproduces_the_next_update_to_the_bit() {
    let mut failures = Vec::new();
    for (name, csv, ordered) in [
        ("vw in ten updates", VW_VOTES, ORDERED_VW),
        (
            "vw in five updates with moderation",
            VW_VOTES,
            ORDERED_VW_MODERATION,
        ),
        (
            "biodiversity in six updates",
            BIODIVERSITY_VOTES,
            ORDERED_BIODIVERSITY,
        ),
    ] {
        let rec: Value = serde_json::from_str(ordered).unwrap();
        let votes = export_votes(csv);
        let ticks = arr(&rec["ticks"]);
        let moderated = |t: &Value| -> BTreeSet<Tid> {
            arr(&t["mod_out_effective"])
                .iter()
                .map(|x| Tid(i32::try_from(int(x)).unwrap()))
                .collect()
        };
        let comps_of = |t: &Value| -> Vec<Vec<f64>> {
            arr(&t["comps"])
                .iter()
                .map(|c| arr(c).iter().map(float).collect())
                .collect()
        };
        // The engine's centre at each update: this crate's chain, whose
        // centre the recording's digest certifies.
        let mut order = polis_pca_kmeans::Order::default();
        let mut previous: Option<Pca> = None;
        let mut centres = Vec::new();
        for t in ticks {
            let m = fold(
                &order,
                &votes[..int(&t["n_votes_so_far"]) as usize],
                &moderated(t),
            );
            let this = pca(&m, previous.as_ref().map_or(&[][..], |p| &p.comps[..]));
            assert_eq!(
                fnv(this.center.iter().copied()),
                t["center_fnv"].as_u64().unwrap(),
                "{name}"
            );
            centres.push(this.center.clone());
            order = m.into_order();
            previous = Some(this);
        }
        for n in 0..ticks.len() - 1 {
            let (now, next) = (&ticks[n], &ticks[n + 1]);
            let at = format!("{name}: seeded at update {}, update {}", n + 1, n + 2);
            let doc = json!({
                "tids": arr(&now["cols"]),
                "pca": {
                    "center": centres[n].iter().map(|c| emit_axis(*c)).collect::<Vec<_>>(),
                    "comps": comps_of(now),
                },
                "in-conv": [],
            });
            let seed = seed_of(&doc);
            assert_eq!(
                fnv(seed.pca.pca.center.iter().copied()),
                now["center_fnv"].as_u64().unwrap(),
                "{at}: the centre back on the engine's axis"
            );
            assert_eq!(
                seed.pca
                    .pca
                    .comps
                    .iter()
                    .flatten()
                    .map(|x| x.to_bits())
                    .collect::<Vec<_>>(),
                comps_of(now)
                    .iter()
                    .flatten()
                    .map(|x| x.to_bits())
                    .collect::<Vec<_>>(),
                "{at}: the components as stored"
            );

            let matrix = fold(
                &seed.pca.order,
                &votes[..int(&next["n_votes_so_far"]) as usize],
                &moderated(next),
            );
            let this = pca(&matrix, &seed.pca.pca.comps);
            let proj = project(&matrix, &this);
            let rows: Vec<Pid> = arr(&next["proj_pids"]).iter().map(pid).collect();
            let cols: Vec<Tid> = arr(&next["cols"])
                .iter()
                .map(|x| Tid(i32::try_from(int(x)).unwrap()))
                .collect();
            if matrix.rows() != rows.as_slice() {
                failures.push(format!("{at}: row order"));
            }
            if matrix.cols() != cols.as_slice() {
                failures.push(format!("{at}: column order"));
            }
            let want = comps_of(next);
            let same = this.comps.len() == want.len()
                && this.comps.iter().zip(&want).all(|(a, b)| {
                    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
                });
            if !same {
                failures.push(format!("{at}: components differ in their bits"));
            }
            if fnv(this.center.iter().copied()) != next["center_fnv"].as_u64().unwrap() {
                failures.push(format!("{at}: the centre's digest"));
            }
            if fnv(proj.iter().flat_map(|p| p.iter().copied()))
                != next["proj_fnv"].as_u64().unwrap()
            {
                failures.push(format!("{at}: the projections' digest"));
            }
        }
        println!(
            "{name}: {} seeded updates, each to the bit",
            ticks.len() - 1
        );
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The served document of a recorded update: the in-conversation set, the
/// folded base clusters and the chosen groups, centres through `emit_axis`.
fn served_document(tick: &Value) -> Value {
    let base: Vec<BaseCluster> = clusters(&tick["base_clusters"], pid);
    let groups: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
    json!({
        "tids": [],
        "pca": null,
        "in-conv": arr(&tick["in_conv"]),
        "base-clusters": {
            "id": base.iter().map(|c| c.id).collect::<Vec<_>>(),
            "members": base.iter().map(|c| c.members.iter().map(|p| p.0).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "x": base.iter().map(|c| emit_axis(c.center[0])).collect::<Vec<_>>(),
            "y": base.iter().map(|c| emit_axis(c.center[1])).collect::<Vec<_>>(),
            "count": base.iter().map(|c| c.members.len()).collect::<Vec<_>>(),
        },
        "group-clusters": groups.iter().map(|g| json!({
            "id": g.id,
            "members": g.members,
            "center": emit_point(g.center),
        })).collect::<Vec<_>>(),
    })
}

#[test]
fn a_seed_from_python_s_stored_clusters_reproduces_the_next_k_means_update() {
    let mut differ = Vec::new();
    let mut floats: BTreeMap<&str, Floats> = BTreeMap::new();
    let mut not_held = Vec::new();
    for (name, text) in [
        ("vw", KMEANS_VW),
        ("biodiversity", KMEANS_BIODIVERSITY),
        ("vw in ten updates (k switches)", KSWITCH_VW),
        ("vw in five updates with moderation", MODERATION_VW),
    ] {
        let rec: Value = serde_json::from_str(text).unwrap();
        let ticks = arr(&rec["ticks"]);
        for n in 0..ticks.len() - 1 {
            let (now, next) = (&ticks[n], &ticks[n + 1]);
            let at = format!("{name}: seeded at update {}, update {}", n + 1, n + 2);
            let seed = seed_of(&served_document(now));

            // What the document holds comes back to the bit.
            let base: Vec<BaseCluster> = clusters(&now["base_clusters"], pid);
            let chosen: Vec<GroupCluster> = clusters(&now["group_clusters"], int);
            assert_eq!(
                bits_of(&seed.kmeans.state.base_clusters),
                bits_of(&base),
                "{at}"
            );
            assert_eq!(
                bits_of(&seed.kmeans.group_clusters),
                bits_of(&chosen),
                "{at}"
            );
            let in_conv: BTreeSet<Pid> = arr(&now["in_conv"]).iter().map(pid).collect();
            assert_eq!(seed.kmeans.state.in_conv, in_conv, "{at}");
            let k = seed.kmeans.chosen_k.unwrap();

            // The next update from the seed, given Python's recorded inputs.
            let proj: Vec<(Pid, Point)> = arr(&next["proj_pids"])
                .iter()
                .map(pid)
                .zip(arr(&next["proj"]).iter().map(point))
                .collect();
            let counts = VoteCounts::from_engine_recording(
                arr(&next["vote_counts"])
                    .iter()
                    .map(|pc| (pid(&pc[0]), int(&pc[1]) as u64))
                    .collect(),
            );
            let out = kmeans_update(
                &KmeansInput {
                    proj: &proj,
                    vote_counts: &counts,
                    n_comments: int(&next["n_comments"]) as usize,
                },
                &seed.kmeans.state,
            );

            let want_in: BTreeSet<Pid> = arr(&next["in_conv"]).iter().map(pid).collect();
            if out.state.in_conv != want_in {
                differ.push(format!("{at}: in-conversation set"));
            }
            let want_base: Vec<BaseCluster> = clusters(&next["base_clusters"], pid);
            if ids_members(&out.state.base_clusters) != ids_members(&want_base) {
                differ.push(format!("{at}: base clusters"));
            }
            let f = floats.entry("base centres").or_default();
            for (r, p) in out.state.base_clusters.iter().zip(&want_base) {
                for i in 0..2 {
                    f.add(
                        r.center[i],
                        p.center[i],
                        &format!("{at} base {} [{i}]", p.id),
                    );
                }
            }
            let want_groups: BTreeMap<usize, Vec<GroupCluster>> = next["group_clusterings"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.parse().unwrap(), clusters(v, int)))
                .collect();
            let want_sil: BTreeMap<usize, f64> = next["silhouettes"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.parse().unwrap(), float(v)))
                .collect();
            if let (Some(rust), Some(python)) =
                (out.state.group_clusterings.get(&k), want_groups.get(&k))
            {
                if ids_members(rust) != ids_members(python) {
                    differ.push(format!("{at}: the stored k {k}'s groups"));
                }
                let f = floats.entry("group centres (the stored k)").or_default();
                for (r, p) in rust.iter().zip(python) {
                    for i in 0..2 {
                        f.add(
                            r.center[i],
                            p.center[i],
                            &format!("{at} k {k} group {} [{i}]", p.id),
                        );
                    }
                }
                floats.entry("silhouette (the stored k)").or_default().add(
                    out.silhouettes[&k],
                    want_sil[&k],
                    &at,
                );
            }
            for (other, python) in &want_groups {
                if *other != k
                    && out
                        .state
                        .group_clusterings
                        .get(other)
                        .map(|g| ids_members(g))
                        != Some(ids_members(python))
                {
                    not_held.push(format!(
                        "{at}: k {other}'s groups (the document holds only k {k})"
                    ));
                }
            }

            // The chosen k: the stored choice is held, as the Python
            // engine's is, unless the recording was part of the way through
            // a switch at update n (which the document cannot show).
            let last_k = next_k(&now["smoother"]["last_k"]);
            let smoothed = next_k(&now["smoother"]["smoothed_k"]);
            let want_k = next_k(&next["smoother"]["smoothed_k"]);
            if last_k == smoothed {
                if out.chosen_k != want_k {
                    differ.push(format!(
                        "{at}: chosen k {:?}, recorded {want_k:?}",
                        out.chosen_k
                    ));
                }
            } else {
                if out.chosen_k != Some(k) {
                    differ.push(format!("{at}: the stored k {k} was not held"));
                }
                if want_k != Some(k) {
                    not_held.push(format!(
                        "{at}: the recording switched to k {want_k:?}, a switch under way at update {} (last best k {last_k:?})",
                        n + 1
                    ));
                }
            }
        }
    }
    for (kind, f) in &floats {
        println!(
            "{kind}: {} floats, {} differ in their bits, largest difference {:e} ({})",
            f.values, f.bits_differ, f.max_abs, f.max_at
        );
    }
    for d in &not_held {
        println!("NOT IN THE DOCUMENT: {d}");
    }
    assert!(differ.is_empty(), "{differ:#?}");
    let over: Vec<&String> = floats.values().flat_map(|f| &f.over).collect();
    assert!(over.is_empty(), "{over:?}");
}

fn next_k(v: &Value) -> Option<usize> {
    v.as_u64().map(|k| k as usize)
}
