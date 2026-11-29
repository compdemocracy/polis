//! k-means, the silhouette and the smoother against the Python engine's own
//! recorded values on two public conversations (`tests/fixtures/kmeans/`;
//! where they come from is in the crate's README).
//!
//! Every input is Python's recorded value (its projections, vote counts and
//! previous states), never this crate's PCA. Discrete values (cluster ids,
//! members, the in-conversation set, k, the smoother's integers) must be
//! equal. Floats (centres, silhouettes) are held to the comparison tolerance
//! `|rust − python| <= 1e-6 + 1e-4·|python|`, and each test prints how many
//! differ in their bits and the largest difference (`cargo test --
//! --nocapture` shows it).

use std::collections::{BTreeMap, BTreeSet};

use polis_pca_kmeans::Pid;
use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, ClusterId, GroupCluster, KmeansInput, KmeansState, Point, VoteCounts,
    base_kmeans, clojure_hash_map_key_order, clojure_long_hash, group_kmeans, in_conversation,
    kmeans_update,
};
use polis_pca_kmeans::silhouette::{labels_from_clusters, silhouette};
use polis_pca_kmeans::smoother::{SmootherState, advance};
use serde_json::Value;

const VW: &str = include_str!("fixtures/kmeans/vw.json");
const BIODIVERSITY: &str = include_str!("fixtures/kmeans/biodiversity.json");

fn witnesses() -> Vec<(&'static str, Value)> {
    [("vw", VW), ("biodiversity", BIODIVERSITY)]
        .into_iter()
        .map(|(name, text)| {
            let doc = serde_json::from_str(text).unwrap_or_else(|e| panic!("{name}: {e}"));
            (name, doc)
        })
        .collect()
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}"))
}

fn float(v: &Value) -> f64 {
    f64::from_bits(v.as_u64().unwrap_or_else(|| panic!("not float bits: {v}")))
}

fn pid(v: &Value) -> Pid {
    Pid(i32::try_from(int(v)).unwrap_or_else(|e| panic!("pid {v}: {e}")))
}

fn point(v: &Value) -> Point {
    let a = arr(v);
    [float(&a[0]), float(&a[1])]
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

struct Tick {
    proj: Vec<(Pid, Point)>,
    vote_counts: Vec<(Pid, u64)>,
    n_comments: usize,
    carried: BTreeSet<Pid>,
    in_conv: BTreeSet<Pid>,
    feed: Vec<Pid>,
    base: Vec<BaseCluster>,
    groups: BTreeMap<usize, Vec<GroupCluster>>,
    silhouettes: BTreeMap<usize, f64>,
    smoother: SmootherState,
    chosen: Vec<GroupCluster>,
}

fn opt_k(v: &Value) -> Option<usize> {
    v.as_u64().map(|k| k as usize)
}

fn ticks(doc: &Value) -> Vec<Tick> {
    arr(&doc["ticks"])
        .iter()
        .map(|t| {
            let pids: Vec<Pid> = arr(&t["proj_pids"]).iter().map(pid).collect();
            let points: Vec<Point> = arr(&t["proj"]).iter().map(point).collect();
            let key = |k: &String| k.parse::<usize>().unwrap_or_else(|e| panic!("{k}: {e}"));
            Tick {
                proj: pids.into_iter().zip(points).collect(),
                vote_counts: arr(&t["vote_counts"])
                    .iter()
                    .map(|pc| (pid(&pc[0]), int(&pc[1]) as u64))
                    .collect(),
                n_comments: int(&t["n_comments"]) as usize,
                carried: arr(&t["carried_in_conv"]).iter().map(pid).collect(),
                in_conv: arr(&t["in_conv"]).iter().map(pid).collect(),
                feed: arr(&t["kmeans_feed"]).iter().map(pid).collect(),
                base: clusters(&t["base_clusters"], pid),
                groups: t["group_clusterings"]
                    .as_object()
                    .unwrap_or_else(|| panic!("group_clusterings"))
                    .iter()
                    .map(|(k, v)| (key(k), clusters(v, int)))
                    .collect(),
                silhouettes: t["silhouettes"]
                    .as_object()
                    .unwrap_or_else(|| panic!("silhouettes"))
                    .iter()
                    .map(|(k, v)| (key(k), float(v)))
                    .collect(),
                smoother: SmootherState {
                    last_k: opt_k(&t["smoother"]["last_k"]),
                    last_k_count: int(&t["smoother"]["last_k_count"]) as u32,
                    smoothed_k: opt_k(&t["smoother"]["smoothed_k"]),
                },
                chosen: clusters(&t["group_clusters"], int),
            }
        })
        .collect()
}

/// How the floats of one comparison came out.
#[derive(Default)]
struct FloatReport {
    values: usize,
    bits_differ: usize,
    max_abs: f64,
    over_tolerance: Vec<String>,
}

impl FloatReport {
    fn add(&mut self, rust: f64, python: f64, place: &str) {
        self.values += 1;
        if rust.to_bits() != python.to_bits() {
            self.bits_differ += 1;
        }
        let diff = (rust - python).abs();
        if diff > self.max_abs {
            self.max_abs = diff;
        }
        // NaN is never within.
        let within = diff <= 1e-6 + 1e-4 * python.abs();
        if !within {
            self.over_tolerance
                .push(format!("{place}: rust {rust:e} python {python:e}"));
        }
    }

    fn finish(&self, what: &str) {
        println!(
            "{what}: {} floats, {} differ in their bits, largest difference {:e}",
            self.values, self.bits_differ, self.max_abs
        );
        assert!(
            self.over_tolerance.is_empty(),
            "{what}: over the tolerance: {:?}",
            self.over_tolerance
        );
    }
}

fn ids_members<N: Clone>(cs: &[Cluster<N>]) -> Vec<(ClusterId, Vec<N>)> {
    cs.iter().map(|c| (c.id, c.members.clone())).collect()
}

fn centers<N>(rust: &[Cluster<N>], python: &[Cluster<N>], report: &mut FloatReport, place: &str) {
    for (r, p) in rust.iter().zip(python.iter()) {
        for i in 0..2 {
            report.add(
                r.center[i],
                p.center[i],
                &format!("{place} cluster {} [{i}]", p.id),
            );
        }
    }
}

/// Base k-means, fed Python's recorded projections of its in-conversation
/// participants and Python's previous base clusters, gives Python's ids and
/// members at every update (cold at the first, warm after), on both
/// witnesses; the biodiversity witness has 109 to 441 participants in 100
/// base clusters, so it exercises the warm start, the farthest-point splits
/// and the hash-map scan order above eight clusters.
#[test]
fn base_kmeans_matches_python_discrete_on_recorded_projections() {
    for (name, doc) in witnesses() {
        let mut report = FloatReport::default();
        let mut previous: Vec<BaseCluster> = Vec::new();
        for (t, tick) in ticks(&doc).iter().enumerate() {
            let filtered: Vec<Pid> = tick
                .proj
                .iter()
                .map(|(p, _)| *p)
                .filter(|p| tick.in_conv.contains(p))
                .collect();
            assert_eq!(
                filtered,
                tick.feed,
                "{name} update {}: the feed order",
                t + 1
            );
            let points: Vec<(Pid, Point)> = tick
                .proj
                .iter()
                .filter(|(p, _)| tick.in_conv.contains(p))
                .copied()
                .collect();
            let got = base_kmeans(&points, &previous);
            assert_eq!(
                ids_members(&got),
                ids_members(&tick.base),
                "{name} update {}: base ids and members",
                t + 1
            );
            centers(
                &got,
                &tick.base,
                &mut report,
                &format!("{name} update {}", t + 1),
            );
            previous = tick.base.clone();
        }
        report.finish(&format!("{name}: base centres against Python"));
    }
}

/// The group clustering for each k, fed Python's base clusters and its
/// previous clustering for the same k, gives Python's ids and members.
#[test]
fn group_kmeans_matches_python_discrete_on_recorded_base_clusters() {
    for (name, doc) in witnesses() {
        let mut report = FloatReport::default();
        let mut previous: BTreeMap<usize, Vec<GroupCluster>> = BTreeMap::new();
        for (t, tick) in ticks(&doc).iter().enumerate() {
            for (k, python) in &tick.groups {
                let last = previous.get(k).map(Vec::as_slice).unwrap_or(&[]);
                let got = group_kmeans(&tick.base, *k, last);
                assert_eq!(
                    ids_members(&got),
                    ids_members(python),
                    "{name} update {} k {k}: group ids and members",
                    t + 1
                );
                centers(
                    &got,
                    python,
                    &mut report,
                    &format!("{name} update {} k {k}", t + 1),
                );
            }
            previous = tick.groups.clone();
        }
        report.finish(&format!("{name}: group centres against Python"));
    }
}

/// The in-conversation set, from Python's vote counts and carried set,
/// equals Python's at every update (the threshold, the carry, the floor).
#[test]
fn in_conv_carry_unions_previous_set_on_the_witness() {
    for (name, doc) in witnesses() {
        for (t, tick) in ticks(&doc).iter().enumerate() {
            let got = in_conversation(&tick.vote_counts, tick.n_comments, &tick.carried);
            assert_eq!(
                got,
                tick.in_conv,
                "{name} update {}: in-conversation set",
                t + 1
            );
            assert!(tick.carried.is_subset(&got), "{name}: the carry is kept");
        }
    }
}

/// The Clojure hash and the hash-map key order equal the values Python's
/// `utils/clj_hash.py` computed, including key sets above eight (where the
/// assignment scan uses this order).
#[test]
fn clj_hash_order_matches_python_above_eight_clusters() {
    for (name, doc) in witnesses() {
        let vectors = &doc["clj_hash"];
        for pair in arr(&vectors["long_hash"]) {
            let v = int(&pair[0]);
            assert_eq!(
                i64::from(clojure_long_hash(v)),
                int(&pair[1]),
                "{name}: hash of {v}"
            );
        }
        let orders = arr(&vectors["key_order"]);
        assert!(orders.iter().any(|o| arr(&o[0]).len() > 8));
        for pair in orders {
            let keys: Vec<i64> = arr(&pair[0]).iter().map(int).collect();
            let want: Vec<i64> = arr(&pair[1]).iter().map(int).collect();
            assert_eq!(
                clojure_hash_map_key_order(&keys),
                want,
                "{name}: order of {keys:?}"
            );
        }
    }
}

/// The silhouette, in this crate's written order, on Python's base centres
/// and group clusterings, against scikit-learn's value as the engine
/// computed it: within the tolerance, the differences reported.
#[test]
fn silhouette_matches_python_within_tolerance() {
    for (name, doc) in witnesses() {
        let mut report = FloatReport::default();
        for (t, tick) in ticks(&doc).iter().enumerate() {
            let ids: Vec<ClusterId> = tick.base.iter().map(|c| c.id).collect();
            let pts: Vec<Point> = tick.base.iter().map(|c| c.center).collect();
            for (k, gc) in &tick.groups {
                let got = silhouette(&pts, &labels_from_clusters(&ids, gc));
                report.add(
                    got,
                    tick.silhouettes[k],
                    &format!("{name} update {} k {k}", t + 1),
                );
            }
        }
        report.finish(&format!("{name}: silhouettes against scikit-learn"));
    }
}

/// The smoother, from Python's previous state and silhouettes, gives
/// Python's state at every update.
#[test]
fn smoother_matches_python_on_the_witness() {
    for (name, doc) in witnesses() {
        let mut previous = SmootherState::default();
        for (t, tick) in ticks(&doc).iter().enumerate() {
            let got = advance(&previous, &tick.silhouettes);
            assert_eq!(
                got,
                tick.smoother.smoothed_k.map(|k| (tick.smoother, k)),
                "{name} update {}",
                t + 1
            );
            previous = tick.smoother;
        }
    }
}

fn run_chain(doc: &Value) -> Vec<polis_pca_kmeans::kmeans::KmeansOutput> {
    let mut state = KmeansState::default();
    let mut outs = Vec::new();
    for tick in ticks(doc) {
        let counts = VoteCounts::from_engine_recording(tick.vote_counts.clone());
        let input = KmeansInput {
            proj: &tick.proj,
            vote_counts: &counts,
            n_comments: tick.n_comments,
        };
        let out = kmeans_update(&input, &state);
        state = out.state.clone();
        outs.push(out);
    }
    outs
}

/// The whole update carried by this crate alone (its own state, update to
/// update, from Python's projections and vote counts) keeps Python's
/// lineage: ids, members, the in-conversation set, every group clustering,
/// the smoother and the chosen groups equal Python's at every update.
#[test]
fn base_kmeans_keeps_lineage_ids_across_updates() {
    for (name, doc) in witnesses() {
        let mut base = FloatReport::default();
        let mut sil = FloatReport::default();
        for (t, (out, tick)) in run_chain(&doc).iter().zip(ticks(&doc)).enumerate() {
            let at = format!("{name} update {}", t + 1);
            assert_eq!(out.state.in_conv, tick.in_conv, "{at}: in-conversation set");
            assert_eq!(
                ids_members(&out.state.base_clusters),
                ids_members(&tick.base),
                "{at}: base"
            );
            assert_eq!(
                out.state.group_clusterings.keys().collect::<Vec<_>>(),
                tick.groups.keys().collect::<Vec<_>>(),
                "{at}: the k tried"
            );
            for (k, gc) in &tick.groups {
                assert_eq!(
                    ids_members(&out.state.group_clusterings[k]),
                    ids_members(gc),
                    "{at} k {k}"
                );
                sil.add(
                    out.silhouettes[k],
                    tick.silhouettes[k],
                    &format!("{at} k {k}"),
                );
            }
            assert_eq!(out.state.smoother, tick.smoother, "{at}: smoother");
            assert_eq!(out.chosen_k, tick.smoother.smoothed_k, "{at}: chosen k");
            assert_eq!(
                ids_members(&out.group_clusters),
                ids_members(&tick.chosen),
                "{at}"
            );
            centers(&out.state.base_clusters, &tick.base, &mut base, &at);
        }
        base.finish(&format!("{name}: chained base centres against Python"));
        sil.finish(&format!("{name}: chained silhouettes against scikit-learn"));
    }
}

/// FNV-1a over every bit of the chained output on both witnesses. The
/// constant was recorded on aarch64; the same test run on x86_64 must give
/// it too (the crate has one written order of arithmetic and no fused
/// multiply-add, so the bits cannot depend on the machine).
#[test]
fn kmeans_bits_equal_on_aarch64_and_x86_64() {
    const RECORDED: u64 = 0xa2ad_6777_eeb9_721b;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |x: u64| {
        for byte in x.to_le_bytes() {
            h ^= u64::from(byte);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for (_, doc) in witnesses() {
        for out in run_chain(&doc) {
            for p in &out.state.in_conv {
                eat(p.0 as u64);
            }
            for c in &out.state.base_clusters {
                eat(c.id as u64);
                c.members.iter().for_each(|m| eat(m.0 as u64));
                c.center.iter().for_each(|x| eat(x.to_bits()));
            }
            for (k, gc) in &out.state.group_clusterings {
                eat(*k as u64);
                for c in gc {
                    eat(c.id as u64);
                    c.members.iter().for_each(|m| eat(*m as u64));
                    c.center.iter().for_each(|x| eat(x.to_bits()));
                }
            }
            for (k, s) in &out.silhouettes {
                eat(*k as u64);
                eat(s.to_bits());
            }
            eat(out.chosen_k.unwrap_or(0) as u64);
            eat(u64::from(out.state.smoother.last_k_count));
        }
    }
    println!(
        "digest of the chained output: {h:#018x} on {}",
        std::env::consts::ARCH
    );
    assert_eq!(h, RECORDED, "the chained output's bits changed");
}
