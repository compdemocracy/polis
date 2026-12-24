//! Reading a recorded witness (the Python engine run on a public export,
//! cut into updates, with each k-means call's Lloyd steps), running this
//! crate's whole chain over the same updates, and comparing.
//!
//! The chain per update: the fold of the vote prefix from the previous
//! update's order with the moderated-out set, the PCA warm from the previous
//! components, the projections, the vote counts counted from the votes (before
//! moderation), and k-means with the previous state. Nothing recorded from
//! Python enters the chain except the moderated-out set, which the caller
//! chooses.
//!
//! Every discrete value is compared; every float must be finite on both
//! sides and within `1e-6 + 1e-4 * max(|rust|, |python|)` (the
//! certification's tolerance),
//! and the largest difference of each kind is printed.
//!
//! Each recorded Lloyd step is also replayed by the tie namer on Python's own
//! inputs (its projections, its base centres, the centres going into the
//! step): every row's recorded centre must be the unfused choice, or the
//! difference must be named a last-bit tie. A difference that is not such a
//! tie is a step finding, and fails the test.

use std::collections::{BTreeMap, BTreeSet};

use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, ClusterId, GroupCluster, KmeansInput, KmeansState, Point, kmeans_update,
    vote_counts_before_moderation,
};
use polis_pca_kmeans::smoother::SmootherState;
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, Vote, fold, pca, project};
use serde_json::Value;

use super::tie_namer::{self, Verdict};

/// A public export's rows as votes, in time order (stable). Public exports
/// are agree = +1; the contracts' decoder is given the export's declared
/// agree value, so no sign is ever converted by arithmetic here.
pub fn export_votes(csv: &str) -> Vec<Vote> {
    try_export_votes(csv).unwrap_or_else(|reason| panic!("the export is refused: {reason}"))
}

/// [`export_votes`], with a row it cannot read refused by name: a vote the
/// contracts' decoder does not decode (`vote 2 is not a choice`), or an id
/// that is not an `i32` (`Pid` and `Tid` are the schema's `INTEGER`).
pub fn try_export_votes(csv: &str) -> Result<Vec<Vote>, String> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().ok_or("no header")?.split(',').collect();
    let at = |name: &str| {
        header
            .iter()
            .position(|h| *h == name)
            .ok_or(format!("no {name} column"))
    };
    let (time, pid, tid, choice) = (
        at("timestamp")?,
        at("voter-id")?,
        at("comment-id")?,
        at("vote")?,
    );
    let mut votes = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let cells: Vec<&str> = line.split(',').collect();
        assert_eq!(cells.len(), header.len(), "a row with a comma inside");
        let raw: i32 = cells[choice]
            .parse()
            .map_err(|e| format!("vote {}: {e}", cells[choice]))?;
        votes.push(Vote {
            pid: Pid(cells[pid]
                .parse()
                .map_err(|e| format!("pid {}: {e}", cells[pid]))?),
            tid: Tid(cells[tid]
                .parse()
                .map_err(|e| format!("tid {}: {e}", cells[tid]))?),
            choice: export
                .decode(Some(raw))
                .ok_or(format!("vote {raw} is not a choice"))?,
            created: cells[time]
                .parse::<i64>()
                .map_err(|e| format!("timestamp {}: {e}", cells[time]))?
                * 1000,
        });
    }
    votes.sort_by_key(|v| v.created);
    Ok(votes)
}

pub fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

pub fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}"))
}

pub fn float(v: &Value) -> f64 {
    f64::from_bits(v.as_u64().unwrap_or_else(|| panic!("not float bits: {v}")))
}

pub fn pid(v: &Value) -> Pid {
    Pid(i32::try_from(int(v)).unwrap())
}

pub fn point(v: &Value) -> Point {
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

/// One kind of float, compared.
#[derive(Default)]
pub struct Floats {
    pub values: usize,
    pub bits_differ: usize,
    pub max_abs: f64,
    pub max_at: String,
    pub over: Vec<String>,
}

impl Floats {
    /// A value that is not finite, on either side, is a difference before
    /// any tolerance: with an infinity the relative term is itself infinite,
    /// so the tolerance alone would take infinity against any number.
    pub fn add(&mut self, rust: f64, python: f64, place: &str) {
        self.add_within(rust, python, place, |r, p, diff| {
            diff <= 1e-6 + 1e-4 * r.abs().max(p.abs())
        });
    }

    /// As [`Floats::add`], for a participant's correlation and nothing
    /// else: within the rounding of its one dot product
    /// (`support::correlation_within_roundoff`, which says why).
    pub fn add_correlation(&mut self, rust: f64, python: f64, place: &str) {
        self.add_within(rust, python, place, |r, p, _| {
            super::correlation_within_roundoff(r, p)
        });
    }

    fn add_within(
        &mut self,
        rust: f64,
        python: f64,
        place: &str,
        within: impl Fn(f64, f64, f64) -> bool,
    ) {
        self.values += 1;
        if rust.to_bits() != python.to_bits() {
            self.bits_differ += 1;
        }
        if !rust.is_finite() || !python.is_finite() {
            self.over.push(format!(
                "{place}: not finite: rust {rust:e}, python {python:e}"
            ));
            return;
        }
        let diff = (rust - python).abs();
        if diff > self.max_abs {
            self.max_abs = diff;
            self.max_at = place.to_owned();
        }
        if !within(rust, python, diff) {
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

/// What one run of the chain against a recording found.
#[derive(Default)]
pub struct Report {
    /// Discrete differences, in update order (the first is the first).
    pub differ: Vec<String>,
    pub floats: BTreeMap<&'static str, Floats>,
    /// Recorded Lloyd steps replayed: steps, rows, ties named.
    pub steps: usize,
    pub rows: usize,
    pub ties: Vec<String>,
    /// Recorded assignments that neither arithmetic explains.
    pub step_findings: Vec<String>,
    /// The closest pair of distances any recorded step had, and where.
    pub closest_gap: Option<(f64, String)>,
    /// The chosen k at each update, Rust's.
    pub chosen_k: Vec<Option<usize>>,
}

impl Report {
    pub fn print(&self, name: &str) {
        println!(
            "{name}: chosen k per update {:?}; {} recorded Lloyd steps replayed over {} rows, {} ties named",
            self.chosen_k,
            self.steps,
            self.rows,
            self.ties.len()
        );
        if let Some((gap, at)) = &self.closest_gap {
            println!("{name}: the closest two nearest centres of any step: {gap:e} apart ({at})");
        }
        for (kind, f) in &self.floats {
            println!(
                "{name}: {kind}: {} floats, {} differ in their bits, largest difference {:e} ({})",
                f.values, f.bits_differ, f.max_abs, f.max_at
            );
        }
        for t in &self.ties {
            println!("{name}: TIE {t}");
        }
        for s in &self.step_findings {
            println!("{name}: STEP FINDING {s}");
        }
        for d in &self.differ {
            println!("{name}: DISCRETE DIFFERENCE {d}");
        }
    }

    pub fn over(&self) -> Vec<String> {
        self.floats
            .values()
            .flat_map(|f| f.over.iter().cloned())
            .collect()
    }
}

/// Replays every recorded Lloyd step of one update with the tie namer, on
/// Python's own rows and centres.
fn replay_steps(at: &str, tick: &Value, report: &mut Report) {
    let Some(calls) = tick.get("kmeans_calls") else {
        return;
    };
    let proj: BTreeMap<i64, Point> = arr(&tick["proj_pids"])
        .iter()
        .zip(arr(&tick["proj"]))
        .map(|(p, xy)| (int(p), point(xy)))
        .collect();
    let base: BTreeMap<i64, Point> = arr(&tick["base_clusters"])
        .iter()
        .map(|c| (int(&c["id"]), point(&c["center"])))
        .collect();
    for (c, call) in arr(calls).iter().enumerate() {
        let level = call["level"].as_str().unwrap();
        let k = int(&call["k"]);
        let source = if level == "base" { &proj } else { &base };
        let names: Vec<i64> = arr(&call["names"]).iter().map(int).collect();
        let rows: Vec<Point> = names
            .iter()
            .map(|n| {
                *source
                    .get(n)
                    .unwrap_or_else(|| panic!("{at}: no row for {n}"))
            })
            .collect();
        for (s, step) in arr(&call["steps"]).iter().enumerate() {
            let centres: Vec<(ClusterId, Point)> = arr(&step["in"])
                .iter()
                .map(|c| {
                    let c = arr(c);
                    (int(&c[0]), [float(&c[1]), float(&c[2])])
                })
                .collect();
            report.steps += 1;
            let place = format!("{at}, k-means call {c} ({level} k {k}), step {s}");
            for (r, (row, recorded)) in rows.iter().zip(arr(&step["assign"])).enumerate() {
                report.rows += 1;
                let verdict = tie_namer::name(row, &centres, int(recorded));
                let row_at = format!("{place}, row {r} ({level} name {})", names[r]);
                match verdict {
                    Verdict::Agrees => {}
                    Verdict::Tie { .. } => report.ties.push(format!("{row_at}: {verdict}")),
                    Verdict::NotATie { .. } => {
                        report.step_findings.push(format!("{row_at}: {verdict}"))
                    }
                }
            }
            for close in arr(&step["closest"]) {
                let d = arr(&close["dist"]);
                let gap = float(&d[1]) - float(&d[0]);
                if report.closest_gap.as_ref().is_none_or(|(g, _)| gap < *g) {
                    report.closest_gap = Some((
                        gap,
                        format!(
                            "{place}, row {}, centres {:?}, Python's distances bits {:#018x} and {:#018x}",
                            int(&close["row"]),
                            arr(&close["ids"]).iter().map(int).collect::<Vec<_>>(),
                            d[0].as_u64().unwrap(),
                            d[1].as_u64().unwrap()
                        ),
                    ));
                }
            }
        }
    }
}

/// Runs the chain over every recorded update. `moderated_out(tick)` is the
/// moderated-out set the fold is given at that update.
pub fn run_chain(
    name: &str,
    votes: &[Vote],
    doc: &Value,
    moderated_out: impl Fn(&Value) -> BTreeSet<Tid>,
) -> Report {
    assert_eq!(
        votes.len() as i64,
        int(&doc["n_votes"]),
        "{name}: votes read"
    );
    let mut report = Report::default();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut state = KmeansState::default();
    for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];
        let matrix = fold(&order, prefix, &moderated_out(tick));
        let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this_pca = pca(&matrix, start);
        let proj: Vec<(Pid, Point)> = matrix
            .rows()
            .iter()
            .copied()
            .zip(project(&matrix, &this_pca))
            .collect();
        // Counted from the votes, so a moderated-out comment still counts.
        let counts = vote_counts_before_moderation(matrix.rows(), prefix);
        let input = KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        };
        let out = kmeans_update(&input, &state);
        let differ = &mut report.differ;

        let py_pids: Vec<Pid> = arr(&tick["proj_pids"]).iter().map(pid).collect();
        discrete(
            differ,
            &format!("{at}: row order"),
            &matrix.rows().to_vec(),
            &py_pids,
        );
        let py_counts: Vec<(Pid, u64)> = arr(&tick["vote_counts"])
            .iter()
            .map(|pc| (pid(&pc[0]), int(&pc[1]) as u64))
            .collect();
        discrete(
            differ,
            &format!("{at}: vote counts"),
            &counts.as_slice().to_vec(),
            &py_counts,
        );
        discrete(
            differ,
            &format!("{at}: comment count"),
            &matrix.n_cols(),
            &(int(&tick["n_comments"]) as usize),
        );
        let py_in: BTreeSet<Pid> = arr(&tick["in_conv"]).iter().map(pid).collect();
        discrete(
            differ,
            &format!("{at}: in-conversation set"),
            &out.state.in_conv,
            &py_in,
        );
        let py_base: Vec<BaseCluster> = clusters(&tick["base_clusters"], pid);
        discrete(
            differ,
            &format!("{at}: base clusters"),
            &ids_members(&out.state.base_clusters),
            &ids_members(&py_base),
        );
        let py_groups: BTreeMap<usize, Vec<GroupCluster>> =
            by_k(&tick["group_clusterings"], |v| clusters(v, int));
        discrete(
            differ,
            &format!("{at}: the k tried"),
            &out.state.group_clusterings.keys().collect::<Vec<_>>(),
            &py_groups.keys().collect::<Vec<_>>(),
        );
        for (k, gc) in &py_groups {
            if let Some(rust) = out.state.group_clusterings.get(k) {
                discrete(
                    differ,
                    &format!("{at} k {k}: groups"),
                    &ids_members(rust),
                    &ids_members(gc),
                );
            }
        }
        let py_smoother = SmootherState {
            last_k: opt_k(&tick["smoother"]["last_k"]),
            last_k_count: int(&tick["smoother"]["last_k_count"]) as u32,
            smoothed_k: opt_k(&tick["smoother"]["smoothed_k"]),
        };
        discrete(
            differ,
            &format!("{at}: smoother"),
            &out.state.smoother,
            &py_smoother,
        );
        discrete(
            differ,
            &format!("{at}: chosen k"),
            &out.chosen_k,
            &py_smoother.smoothed_k,
        );
        let py_chosen: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
        discrete(
            differ,
            &format!("{at}: chosen groups"),
            &ids_members(&out.group_clusters),
            &ids_members(&py_chosen),
        );

        let projections = report.floats.entry("projections").or_default();
        for ((p, rust), py) in proj.iter().zip(arr(&tick["proj"])) {
            let py = point(py);
            for i in 0..2 {
                projections.add(rust[i], py[i], &format!("{at} participant {} [{i}]", p.0));
            }
        }
        report.floats.entry("base centres").or_default().centres(
            &out.state.base_clusters,
            &py_base,
            &at,
        );
        let py_sil = by_k(&tick["silhouettes"], float);
        for (k, gc) in &py_groups {
            if let Some(rust) = out.state.group_clusterings.get(k) {
                report.floats.entry("group centres").or_default().centres(
                    rust,
                    gc,
                    &format!("{at} k {k}"),
                );
            }
            if let (Some(r), Some(p)) = (out.silhouettes.get(k), py_sil.get(k)) {
                report
                    .floats
                    .entry("silhouettes")
                    .or_default()
                    .add(*r, *p, &format!("{at} k {k}"));
            }
        }
        replay_steps(&at, tick, &mut report);
        report.chosen_k.push(out.chosen_k);

        order = matrix.into_order();
        previous_pca = Some(this_pca);
        state = out.state;
    }
    report
}

/// The moderated-out set the engine actually held at an update.
pub fn engine_moderated_out(tick: &Value) -> BTreeSet<Tid> {
    arr(&tick["mod_out_effective"])
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect()
}

/// The moderated-out set the moderation poll returned at an update: the
/// conversation's true current set.
pub fn polled_moderated_out(tick: &Value) -> BTreeSet<Tid> {
    arr(&tick["moderation_given"])
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect()
}
