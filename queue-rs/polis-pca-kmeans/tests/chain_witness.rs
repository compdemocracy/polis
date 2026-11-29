//! The whole chain, as a job will run it: the fold of the votes, then this
//! crate's PCA and its projections, then this crate's k-means, silhouette and
//! k-smoother, over each witness's updates in sequence, every carried result
//! (the fold's order, the PCA's components, the k-means state) passed from
//! one update to the next. Nothing recorded from Python enters the chain;
//! Python's recording is only what the chain is compared with.
//!
//! The witnesses are the public vw export (2 updates) and the public
//! biodiversity export (6 updates), recorded by the Python engine as served
//! (its PCA uses the BLAS power step, so its projections differ from this
//! crate's in the low bits). Every discrete value must be equal: row order,
//! the vote counts, the in-conversation set, base cluster ids and members,
//! every k's group clusters, the k tried, the smoother's state, the chosen k
//! and the chosen groups. Every float (projections, base and group centres,
//! silhouettes) must be within `1e-6 + 1e-4 * max(|rust|, |python|)`; the
//! largest difference of each kind is printed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, ClusterId, GroupCluster, KmeansInput, KmeansState, Point, kmeans_update,
    vote_counts_before_moderation,
};
use polis_pca_kmeans::smoother::SmootherState;
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Matrix, Order, Pca, Pid, Tid, Vote, fold, pca, project};
use serde_json::Value;

const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
const VW_PYTHON: &str = include_str!("fixtures/kmeans/vw.json");
/// The public biodiversity export, read where the repository keeps it; the
/// check script holds its SHA-256 to the one the Python recording names.
const BIODIVERSITY_VOTES: &str = include_str!(
    "../../../delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"
);
const BIODIVERSITY_PYTHON: &str = include_str!("fixtures/kmeans/biodiversity.json");

/// The export's rows as votes, in time order (a stable sort: equal times
/// keep file order), as the Python recording read them. The export
/// convention is agree = +1, decoded by the contracts' own decoder with the
/// export's declared agree value.
fn export_votes(csv: &str) -> Vec<Vote> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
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
            assert_eq!(cells.len(), header.len(), "a row with a comma inside");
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

/// Each participant's cells with a vote, in row order. Only a cross-check of
/// the counts made from the votes: on a matrix with a comment moderated out
/// it would be wrong, because the fold writes 0.0 into that column in every
/// row, voted or not.
fn cells_with_a_vote(before_moderation: &Matrix) -> Vec<(Pid, u64)> {
    before_moderation
        .rows()
        .iter()
        .enumerate()
        .map(|(r, p)| {
            let row = before_moderation.row(r).unwrap();
            (*p, row.iter().filter(|x| !x.is_nan()).count() as u64)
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
    Pid(i32::try_from(int(v)).unwrap())
}

fn point(v: &Value) -> Point {
    [float(&arr(v)[0]), float(&arr(v)[1])]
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

fn by_k<T>(v: &Value, each: impl Fn(&Value) -> T) -> BTreeMap<usize, T> {
    v.as_object()
        .unwrap()
        .iter()
        .map(|(k, x)| (k.parse().unwrap(), each(x)))
        .collect()
}

fn opt_k(v: &Value) -> Option<usize> {
    v.as_u64().map(|k| k as usize)
}

fn ids_members<N: Clone>(cs: &[Cluster<N>]) -> Vec<(ClusterId, Vec<N>)> {
    cs.iter().map(|c| (c.id, c.members.clone())).collect()
}

/// One kind of float, compared: how many, how many differ in any bit, the
/// largest difference, and every place over the tolerance.
#[derive(Default)]
struct Floats {
    values: usize,
    bits_differ: usize,
    max_abs: f64,
    max_at: String,
    over: Vec<String>,
}

impl Floats {
    fn add(&mut self, rust: f64, python: f64, place: &str) {
        self.values += 1;
        if rust.to_bits() != python.to_bits() {
            self.bits_differ += 1;
        }
        let diff = (rust - python).abs();
        if diff > self.max_abs {
            self.max_abs = diff;
            self.max_at = place.to_owned();
        }
        // NaN is never within.
        let within = diff <= 1e-6 + 1e-4 * rust.abs().max(python.abs());
        if !within {
            self.over
                .push(format!("{place}: rust {rust:e}, python {python:e}"));
        }
    }

    fn centres<N>(&mut self, rust: &[Cluster<N>], python: &[Cluster<N>], place: &str) {
        for (r, p) in rust.iter().zip(python) {
            for i in 0..2 {
                self.add(
                    r.center[i],
                    p.center[i],
                    &format!("{place} cluster {} [{i}]", p.id),
                );
            }
        }
    }
}

/// Where the chain and the recording disagree on a discrete value: the
/// place, then both values in full.
fn discrete<T: PartialEq + std::fmt::Debug>(
    differ: &mut Vec<String>,
    place: &str,
    rust: &T,
    python: &T,
) {
    if rust != python {
        differ.push(format!("{place}:\n  rust   {rust:?}\n  python {python:?}"));
    }
}

#[test]
fn chain_of_fold_pca_kmeans_matches_python_over_every_update() {
    let mut differ = Vec::new();
    let mut over = Vec::new();
    for (name, csv, recording) in [
        ("vw", VW_VOTES, VW_PYTHON),
        ("biodiversity", BIODIVERSITY_VOTES, BIODIVERSITY_PYTHON),
    ] {
        let doc: Value = serde_json::from_str(recording).unwrap();
        let votes = export_votes(csv);
        assert_eq!(
            votes.len() as i64,
            int(&doc["n_votes"]),
            "{name}: votes read"
        );

        let mut order = Order::default();
        let mut previous_pca: Option<Pca> = None;
        let mut state = KmeansState::default();
        let mut kinds: BTreeMap<&str, Floats> = BTreeMap::new();
        for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
            let at = format!("{name} update {}", t + 1);
            let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];

            // The fold, from the previous update's order. Neither export has
            // a comment moderated out, so the one fold is both the matrix
            // before moderation (for the counts) and the PCA's input.
            let matrix = fold(&order, prefix, &BTreeSet::new());
            let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
            let this_pca = pca(&matrix, start);
            let proj: Vec<(Pid, Point)> = matrix
                .rows()
                .iter()
                .copied()
                .zip(project(&matrix, &this_pca))
                .collect();
            let counts = vote_counts_before_moderation(matrix.rows(), prefix);
            // The same counts as the matrix's cells, here only because no
            // comment is moderated out in either export.
            assert_eq!(counts.as_slice(), &cells_with_a_vote(&matrix)[..], "{at}");
            let input = KmeansInput {
                proj: &proj,
                vote_counts: &counts,
                n_comments: matrix.n_cols(),
            };
            let out = kmeans_update(&input, &state);

            // The inputs k-means saw, against the recording's.
            let py_pids: Vec<Pid> = arr(&tick["proj_pids"]).iter().map(pid).collect();
            discrete(
                &mut differ,
                &format!("{at}: row order"),
                &matrix.rows().to_vec(),
                &py_pids,
            );
            let py_counts: Vec<(Pid, u64)> = arr(&tick["vote_counts"])
                .iter()
                .map(|pc| (pid(&pc[0]), int(&pc[1]) as u64))
                .collect();
            discrete(
                &mut differ,
                &format!("{at}: vote counts"),
                &counts.as_slice().to_vec(),
                &py_counts,
            );
            discrete(
                &mut differ,
                &format!("{at}: comment count"),
                &matrix.n_cols(),
                &(int(&tick["n_comments"]) as usize),
            );
            let projections = kinds.entry("projections").or_default();
            for ((p, rust), py) in proj.iter().zip(arr(&tick["proj"])) {
                let py = point(py);
                for i in 0..2 {
                    projections.add(rust[i], py[i], &format!("{at} participant {} [{i}]", p.0));
                }
            }

            // What k-means, the silhouette and the smoother gave.
            let py_in: BTreeSet<Pid> = arr(&tick["in_conv"]).iter().map(pid).collect();
            discrete(
                &mut differ,
                &format!("{at}: in-conversation set"),
                &out.state.in_conv,
                &py_in,
            );
            let py_base: Vec<BaseCluster> = clusters(&tick["base_clusters"], pid);
            discrete(
                &mut differ,
                &format!("{at}: base clusters"),
                &ids_members(&out.state.base_clusters),
                &ids_members(&py_base),
            );
            kinds.entry("base centres").or_default().centres(
                &out.state.base_clusters,
                &py_base,
                &at,
            );
            let py_groups: BTreeMap<usize, Vec<GroupCluster>> =
                by_k(&tick["group_clusterings"], |v| clusters(v, int));
            discrete(
                &mut differ,
                &format!("{at}: the k tried"),
                &out.state.group_clusterings.keys().collect::<Vec<_>>(),
                &py_groups.keys().collect::<Vec<_>>(),
            );
            let py_sil = by_k(&tick["silhouettes"], float);
            for (k, gc) in &py_groups {
                let Some(rust) = out.state.group_clusterings.get(k) else {
                    continue;
                };
                discrete(
                    &mut differ,
                    &format!("{at} k {k}: groups"),
                    &ids_members(rust),
                    &ids_members(gc),
                );
                kinds
                    .entry("group centres")
                    .or_default()
                    .centres(rust, gc, &format!("{at} k {k}"));
                if let (Some(r), Some(p)) = (out.silhouettes.get(k), py_sil.get(k)) {
                    kinds
                        .entry("silhouettes")
                        .or_default()
                        .add(*r, *p, &format!("{at} k {k}"));
                }
            }
            let py_smoother = SmootherState {
                last_k: opt_k(&tick["smoother"]["last_k"]),
                last_k_count: int(&tick["smoother"]["last_k_count"]) as u32,
                smoothed_k: opt_k(&tick["smoother"]["smoothed_k"]),
            };
            discrete(
                &mut differ,
                &format!("{at}: smoother"),
                &out.state.smoother,
                &py_smoother,
            );
            discrete(
                &mut differ,
                &format!("{at}: chosen k"),
                &out.chosen_k,
                &py_smoother.smoothed_k,
            );
            let py_chosen: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
            discrete(
                &mut differ,
                &format!("{at}: chosen groups"),
                &ids_members(&out.group_clusters),
                &ids_members(&py_chosen),
            );

            // Everything carried, passed forward.
            order = matrix.into_order();
            previous_pca = Some(this_pca);
            state = out.state;
        }
        for (kind, f) in &kinds {
            println!(
                "{name}: {kind}: {} floats, {} differ in their bits, largest difference {:e} ({})",
                f.values, f.bits_differ, f.max_abs, f.max_at
            );
            over.extend(f.over.iter().cloned());
        }
    }
    for d in &differ {
        println!("DISCRETE DIFFERENCE {d}");
    }
    assert!(
        differ.is_empty(),
        "{} discrete values differ (printed above)",
        differ.len()
    );
    assert!(over.is_empty(), "floats over the tolerance: {over:?}");
}
