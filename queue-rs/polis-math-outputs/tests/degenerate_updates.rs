//! Empty and degenerate updates: the whole chain of this crate (the fold,
//! the PCA and projections, k-means with the silhouette and the smoother,
//! representativeness and consensus, the tallies, the comment geometry)
//! against the Python engine (`delphi/polismath`, unchanged) on generated
//! conversations that are degenerate on purpose: no vote at all; one
//! participant; one comment; participants who all vote alike (one base
//! cluster); two camps who vote opposite ways (two base clusters, so each
//! group is one base cluster and the silhouette is 0.0); and no vote at the
//! first update followed by the two camps.
//!
//! The inputs are the CSV files in `tests/fixtures/degenerate/` (export
//! convention, agree = +1, decoded through the contracts' typed choice);
//! Python's results were recorded from them by the two recorders beside the
//! other recordings (`PROVENANCE.txt` in that folder says how):
//! `<case>.chain.json` (the PCA's projections, k-means, the silhouettes,
//! the smoother, representativeness) and `<case>.tallies.json` (the tallies
//! and the document the engine writes, through the service's encoder).
//!
//! Rules: every discrete value equal; the tallies' consensus product and
//! every representativeness float equal in their bits; the geometry (the
//! participants' and comments' projections, the centres, the components)
//! within the certification's tolerance (`1e-6 + 1e-4 * max`) against the
//! engine as served, with how many differ in their bits printed.
//!
//! The document: no document writer is here. What is pinned is (1) the
//! digest of the engine's empty contract, computed here by the engine's own
//! rule from its one statement (`delphi/scripts/schedules/pc-zerovote-01-empty.json`),
//! equal to what the engine's `contract_sha256()` printed; (2) at a zero-vote
//! update the engine's document is that contract; and (3) of the contract's
//! fields, exactly three are not what this crate's functions give at that
//! update, the PCA's three leaves, so whoever writes the document must write
//! the contract's values there and not the functions'.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use polis_math_outputs::comment_geometry::{CommentGeometry, project_comments};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{GroupVotes, Tallies, tallies};
use polis_pca_kmeans::axis::emit_axis;
use polis_pca_kmeans::kmeans::{
    Cluster, ClusterId, KmeansInput, KmeansOutput, KmeansState, Point, VoteCounts, kmeans_update,
    vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{Repness, repness, unfold_groups};
use polis_pca_kmeans::smoother::SmootherState;
use polis_pca_kmeans::{Matrix, Order, Pca, Pid, Tid, fold, pca, project};
use serde_json::{Value, json};
use support::fixtures::text;
use support::recorded::{Floats, arr, export_votes, int, pid, point};
use support::sha256::sha256_hex;

/// The engine's empty-output contract, its one statement.
static EMPTY_CONTRACT: LazyLock<&'static str> =
    LazyLock::new(|| text("empty-contract/pc-zerovote-01-empty.json"));
/// What the engine's `contract_sha256()` printed when the recordings were
/// made (also in every `*.tallies.json` as `empty_contract_sha256`).
const EMPTY_CONTRACT_SHA256: &str =
    "bd98990fee333f661d11ddfad76b87240fb6bb050c7cc8d2399410f7f5000e74";

struct Case {
    name: &'static str,
    csv: &'static str,
    chain: &'static str,
    tallies: &'static str,
}

macro_rules! case {
    ($name:literal, $csv:literal) => {
        Case {
            name: $name,
            csv: text(concat!("degenerate/", $csv)),
            chain: text(concat!("degenerate/", $name, ".chain.json")),
            tallies: text(concat!("degenerate/", $name, ".tallies.json")),
        }
    };
}

static CASES: LazyLock<[Case; 6]> = LazyLock::new(|| {
    [
        case!("zero-votes", "zero-votes.csv"),
        case!("one-participant", "one-participant.csv"),
        case!("one-comment", "one-comment.csv"),
        case!("one-base-cluster", "one-base-cluster.csv"),
        case!("two-base-clusters", "two-base-clusters.csv"),
        case!("zero-then-two-base-clusters", "two-base-clusters.csv"),
    ]
});

fn case(name: &str) -> &'static Case {
    CASES.iter().find(|c| c.name == name).unwrap()
}

/// Everything one update of the chain gives.
struct Update {
    matrix: Matrix,
    pca: Pca,
    proj: Vec<(Pid, Point)>,
    /// The vote counts k-means was given (`KmeansInput::vote_counts`).
    counts: VoteCounts,
    kmeans: KmeansOutput,
    repness: Repness,
    tallies: Tallies,
    geometry: CommentGeometry,
}

/// What a run found.
#[derive(Default)]
struct Found {
    discrete: usize,
    differ: Vec<String>,
    floats: BTreeMap<&'static str, Floats>,
    /// Floats compared by their bits (representativeness, consensus).
    exact_floats: usize,
}

impl Found {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, rust: &T, python: &T) {
        self.discrete += 1;
        if rust != python {
            self.differ
                .push(format!("{at}:\n  rust   {rust:?}\n  python {python:?}"));
        }
    }

    fn float(&mut self, kind: &'static str, rust: f64, python: f64, at: &str) {
        self.floats.entry(kind).or_default().add(rust, python, at);
    }

    /// Rust's value against Python's recorded one, where Python's floats are
    /// recorded as `{"f64": hex bits, "dec": repr}`: the same keys, the same list
    /// order, equal integers and strings, floats equal in their bits.
    fn walk(&mut self, at: &str, rust: &Value, python: &Value) {
        if let Some(bits) = python
            .get("f64")
            .and_then(Value::as_str)
            .map(|h| u64::from_str_radix(h, 16).unwrap())
        {
            self.exact_floats += 1;
            match rust.as_f64() {
                Some(r) if rust.is_f64() && r.to_bits() == bits => {}
                _ => self.differ.push(format!(
                    "{at}:\n  rust   {rust}\n  python {bits:#018x} ({})",
                    python["dec"]
                )),
            }
            return;
        }
        match (rust, python) {
            (Value::Object(r), Value::Object(p)) => {
                let rk: BTreeSet<&String> = r.keys().collect();
                let pk: BTreeSet<&String> = p.keys().collect();
                if rk != pk {
                    self.check(&format!("{at} keys"), &rk, &pk);
                    return;
                }
                for (k, rv) in r {
                    self.walk(&format!("{at}/{k}"), rv, &p[k]);
                }
            }
            (Value::Array(r), Value::Array(p)) => {
                if r.len() != p.len() {
                    self.check(&format!("{at} length"), &r.len(), &p.len());
                    return;
                }
                for (i, (rv, pv)) in r.iter().zip(p).enumerate() {
                    self.walk(&format!("{at}/{i}"), rv, pv);
                }
            }
            _ => {
                let same = match (rust.as_i64(), python.as_i64()) {
                    (Some(a), Some(b)) => a == b && !rust.is_f64() && !python.is_f64(),
                    _ => rust == python,
                };
                self.discrete += 1;
                if !same {
                    self.differ
                        .push(format!("{at}:\n  rust   {rust}\n  python {python}"));
                }
            }
        }
    }

    fn assert_clean(&self, name: &str) {
        for (kind, f) in &self.floats {
            println!(
                "{name}: {kind}: {} floats, {} differ in their bits, largest difference {:e} ({})",
                f.values, f.bits_differ, f.max_abs, f.max_at
            );
        }
        println!(
            "{name}: {} discrete values and {} floats compared by their bits, {} differences",
            self.discrete,
            self.exact_floats,
            self.differ.len()
        );
        for d in &self.differ {
            println!("{name}: DIFFERENCE {d}");
        }
        let over: Vec<&String> = self.floats.values().flat_map(|f| f.over.iter()).collect();
        for o in &over {
            println!("{name}: OVER THE TOLERANCE {o}");
        }
        assert!(self.discrete > 0, "{name}: nothing was compared");
        assert!(
            self.differ.is_empty() && over.is_empty(),
            "{name}: {} differences and {} floats over the tolerance (printed above)",
            self.differ.len(),
            over.len()
        );
    }
}

/// Runs this crate's chain over a case's updates (the cuts of its
/// recordings), each update warm from the one before, nothing of Python's
/// going in. No comment is moderated out in any case.
fn run(case: &Case) -> (Vec<Update>, Value, Value) {
    let chain: Value = serde_json::from_str(case.chain).unwrap();
    let tallies_doc: Value = serde_json::from_str(case.tallies).unwrap();
    for doc in [&chain, &tallies_doc] {
        assert_eq!(
            sha256_hex(case.csv.as_bytes()),
            doc["votes_csv_sha256"].as_str().unwrap(),
            "{}: the CSV is the one the recording was made from",
            case.name
        );
    }
    let votes = export_votes(case.csv);
    assert_eq!(
        votes.len() as i64,
        int(&chain["n_votes"]),
        "{}: votes read",
        case.name
    );
    let none: BTreeSet<Tid> = BTreeSet::new();
    let mut order = Order::default();
    let mut previous: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut updates = Vec::new();
    for tick in arr(&chain["ticks"]) {
        let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];
        let matrix = fold(&order, prefix, &none);
        let start = previous.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this_pca = pca(&matrix, start);
        let proj: Vec<(Pid, Point)> = matrix
            .rows()
            .iter()
            .copied()
            .zip(project(&matrix, &this_pca))
            .collect();
        let counts = vote_counts_before_moderation(matrix.rows(), prefix);
        let kmeans = kmeans_update(
            &KmeansInput {
                proj: &proj,
                vote_counts: &counts,
                n_comments: matrix.n_cols(),
            },
            &state,
        );
        let groups = unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters).unwrap();
        let repness = repness(&matrix, &groups, &none).unwrap();
        let raw = fold_raw(&order, prefix);
        assert_eq!(raw.matrix().rows(), matrix.rows());
        assert_eq!(raw.matrix().cols(), matrix.cols());
        let tallies = tallies(&raw, &kmeans).unwrap();
        let geometry = project_comments(&this_pca).unwrap();
        order = matrix.order().clone();
        previous = Some(this_pca.clone());
        state = kmeans.state.clone();
        updates.push(Update {
            matrix,
            pca: this_pca,
            proj,
            counts,
            kmeans,
            repness,
            tallies,
            geometry,
        });
    }
    (updates, chain, tallies_doc)
}

fn ids_members<N: Clone>(cs: &[Cluster<N>]) -> Vec<(ClusterId, Vec<N>)> {
    cs.iter().map(|c| (c.id, c.members.clone())).collect()
}

fn recorded_clusters<N>(v: &Value, member: impl Fn(&Value) -> N) -> Vec<Cluster<N>> {
    arr(v)
        .iter()
        .map(|c| Cluster {
            id: int(&c["id"]),
            members: arr(&c["members"]).iter().map(&member).collect(),
            center: point(&c["center"]),
        })
        .collect()
}

/// The smoother as recorded. An update that left it untouched from the
/// start records `{}` (the engine's empty dict), which is the state nothing
/// has been chosen in: this crate's default.
fn recorded_smoother(v: &Value) -> SmootherState {
    if v.as_object().is_some_and(|o| o.is_empty()) {
        return SmootherState::default();
    }
    let k = |x: &Value| x.as_u64().map(|k| k as usize);
    SmootherState {
        last_k: k(&v["last_k"]),
        last_k_count: int(&v["last_k_count"]) as u32,
        smoothed_k: k(&v["smoothed_k"]),
    }
}

/// One copy of the group votes in the recorder's form
/// `[[gid, n-members, [[tid, A, D, S], ...]], ...]`, comments in column order.
fn group_votes_form(groups: &BTreeMap<ClusterId, GroupVotes>, cols: &[Tid]) -> Value {
    Value::Array(
        groups
            .iter()
            .map(|(g, v)| {
                let votes: Vec<Value> = cols
                    .iter()
                    .map(|t| {
                        let a = v.votes[t];
                        json!([t.0, a.agree, a.disagree, a.seen])
                    })
                    .collect();
                json!([g.to_string(), v.n_members, votes])
            })
            .collect(),
    )
}

fn compare_chain(name: &str, found: &mut Found, updates: &[Update], chain: &Value) {
    for (t, (u, tick)) in updates.iter().zip(arr(&chain["ticks"])).enumerate() {
        let at = format!("{name} update {}", t + 1);
        let out = &u.kmeans;
        found.check(
            &format!("{at}: row order"),
            &u.matrix.rows().to_vec(),
            &arr(&tick["proj_pids"]).iter().map(pid).collect::<Vec<_>>(),
        );
        found.check(
            &format!("{at}: comment count"),
            &u.matrix.n_cols(),
            &(int(&tick["n_comments"]) as usize),
        );
        let counts: Vec<(Pid, u64)> = arr(&tick["vote_counts"])
            .iter()
            .map(|pc| (pid(&pc[0]), int(&pc[1]) as u64))
            .collect();
        // The vector k-means was given, not another copy of the counts.
        found.check(
            &format!("{at}: vote counts given to k-means"),
            &u.counts.as_slice().to_vec(),
            &counts,
        );
        found.check(
            &format!("{at}: in-conversation set"),
            &out.state.in_conv,
            &arr(&tick["in_conv"]).iter().map(pid).collect(),
        );
        let base = recorded_clusters(&tick["base_clusters"], pid);
        found.check(
            &format!("{at}: base clusters"),
            &ids_members(&out.state.base_clusters),
            &ids_members(&base),
        );
        for (r, p) in out.state.base_clusters.iter().zip(&base) {
            for i in 0..2 {
                found.float(
                    "base centres",
                    r.center[i],
                    p.center[i],
                    &format!("{at} base {} [{i}]", p.id),
                );
            }
        }
        let groupings: BTreeMap<usize, Vec<Cluster<ClusterId>>> = tick["group_clusterings"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), recorded_clusters(v, int)))
            .collect();
        found.check(
            &format!("{at}: the k tried"),
            &out.state
                .group_clusterings
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            &groupings.keys().copied().collect::<Vec<_>>(),
        );
        for (k, python) in &groupings {
            let Some(rust) = out.state.group_clusterings.get(k) else {
                continue;
            };
            found.check(
                &format!("{at} k {k}: groups"),
                &ids_members(rust),
                &ids_members(python),
            );
            for (r, p) in rust.iter().zip(python) {
                for i in 0..2 {
                    found.float(
                        "group centres",
                        r.center[i],
                        p.center[i],
                        &format!("{at} k {k} group {} [{i}]", p.id),
                    );
                }
            }
        }
        let silhouettes: BTreeMap<usize, u64> = tick["silhouettes"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.parse().unwrap(), v.as_u64().unwrap()))
            .collect();
        // The silhouette of each k, equal in its bits (it is 0.0 whenever
        // there is one label, or as many labels as base clusters).
        found.check(
            &format!("{at}: silhouettes (bits)"),
            &out.silhouettes
                .iter()
                .map(|(k, s)| (*k, s.to_bits()))
                .collect::<BTreeMap<_, _>>(),
            &silhouettes,
        );
        let smoother = recorded_smoother(&tick["smoother"]);
        found.check(&format!("{at}: smoother"), &out.state.smoother, &smoother);
        found.check(
            &format!("{at}: chosen k"),
            &out.chosen_k,
            &smoother.smoothed_k,
        );
        found.check(
            &format!("{at}: chosen groups"),
            &ids_members(&out.group_clusters),
            &ids_members(&recorded_clusters(&tick["group_clusters"], int)),
        );
        for ((p, rust), python) in u.proj.iter().zip(arr(&tick["proj"])) {
            let python = point(python);
            for i in 0..2 {
                found.float(
                    "participant projections",
                    rust[i],
                    python[i],
                    &format!("{at} participant {} [{i}]", p.0),
                );
            }
        }

        // Representativeness and consensus, as the engine's document
        // spells them, floats in their bits.
        let rep = &tick["repness"];
        let groups_unfolded: Vec<(ClusterId, Vec<Pid>)> = arr(&rep["groups_unfolded"])
            .iter()
            .map(|g| (int(&g["id"]), arr(&g["members"]).iter().map(pid).collect()))
            .collect();
        found.check(
            &format!("{at}: groups unfolded"),
            &unfold_groups(&out.group_clusters, &out.state.base_clusters)
                .unwrap()
                .into_iter()
                .map(|g| (g.id, g.members))
                .collect::<Vec<_>>(),
            &groups_unfolded,
        );
        let mine = u.repness.to_document();
        for field in ["repness", "consensus", "repness_full"] {
            found.walk(
                &format!("{at} {field}"),
                &mine[field],
                &rep["served"][field],
            );
        }
        found.check(
            &format!("{at}: consensus evaluated"),
            &u.repness
                .comment_repness
                .as_ref()
                .is_some_and(|c| !c.is_empty()),
            &rep["consensus_evaluated"].as_bool().unwrap(),
        );
        found.check(
            &format!("{at}: nothing printed by the engine"),
            &0,
            &arr(&rep["printed"]).len(),
        );
    }
}

fn compare_tallies(name: &str, found: &mut Found, updates: &[Update], doc: &Value) {
    for (t, (u, tick)) in updates.iter().zip(arr(&doc["ticks"])).enumerate() {
        let at = format!("{name} update {}", t + 1);
        let cols = u.matrix.cols();
        // Whole maps before any selection by column: a key outside the
        // columns would otherwise disappear.
        let col_set: BTreeSet<Tid> = cols.iter().copied().collect();
        for (copy, groups) in [
            ("group votes", &u.tallies.group_votes),
            (
                "the priorities' group votes",
                &u.tallies.priority_group_votes,
            ),
        ] {
            for (g, v) in groups {
                found.check(
                    &format!("{at}: {copy} group {g} comments"),
                    &v.votes.keys().copied().collect::<BTreeSet<_>>(),
                    &col_set,
                );
            }
        }
        found.check(
            &format!("{at}: votes-base comments"),
            &u.tallies
                .votes_base
                .keys()
                .copied()
                .collect::<BTreeSet<_>>(),
            &col_set,
        );
        found.check(
            &format!("{at}: group-informed consensus comments"),
            &u.tallies
                .gac
                .keys()
                .map(|t| t.0 as i64)
                .collect::<BTreeSet<_>>(),
            &arr(&tick["group_aware_consensus"])
                .iter()
                .map(|e| int(&e[0]))
                .collect(),
        );
        found.check(
            &format!("{at}: raw columns"),
            &cols.iter().map(|c| c.0 as i64).collect::<Vec<_>>(),
            &arr(&tick["raw"]["cols"]).iter().map(int).collect(),
        );
        found.check(
            &format!("{at}: raw rows"),
            &u.matrix
                .rows()
                .iter()
                .map(|p| p.0 as i64)
                .collect::<Vec<_>>(),
            &arr(&tick["raw"]["rows"]).iter().map(int).collect(),
        );
        found.check(
            &format!("{at}: group votes"),
            &group_votes_form(&u.tallies.group_votes, cols),
            &tick["group_votes"],
        );
        found.check(
            &format!("{at}: the priorities' group votes"),
            &group_votes_form(&u.tallies.priority_group_votes, cols),
            &tick["group_votes_priorities"],
        );
        let gac: Vec<(i64, String)> = cols
            .iter()
            .filter_map(|c| {
                u.tallies
                    .gac
                    .get(c)
                    .map(|v| (c.0 as i64, format!("{:016x}", v.to_bits())))
            })
            .collect();
        let python: Vec<(i64, String)> = arr(&tick["group_aware_consensus"])
            .iter()
            .map(|e| (int(&e[0]), e[1]["f64"].as_str().unwrap().to_owned()))
            .collect();
        found.exact_floats += python.len();
        found.check(
            &format!("{at}: group-informed consensus (bits)"),
            &gac,
            &python,
        );
        let votes_base = Value::Array(
            cols.iter()
                .map(|c| {
                    let b = &u.tallies.votes_base[c];
                    json!([c.0, b.agree, b.disagree, b.seen])
                })
                .collect(),
        );
        found.check(
            &format!("{at}: votes-base"),
            &votes_base,
            &tick["votes_base"],
        );
        let counts = Value::Array(
            u.tallies
                .user_vote_counts
                .iter()
                .map(|(p, n)| json!([p.0, n]))
                .collect(),
        );
        found.check(
            &format!("{at}: user-vote-counts"),
            &counts,
            &tick["user_vote_counts"],
        );

        // The document's counts, comment order and in-conversation set.
        let d = &tick["document"];
        found.check(
            &format!("{at}: document n"),
            &(u.matrix.n_rows() as i64),
            &int(&d["n"]),
        );
        found.check(
            &format!("{at}: document n-cmts"),
            &(u.matrix.n_cols() as i64),
            &int(&d["n-cmts"]),
        );
        found.check(
            &format!("{at}: document tids"),
            &cols.iter().map(|c| c.0 as i64).collect::<Vec<_>>(),
            &arr(&d["tids"]).iter().map(int).collect(),
        );
        let mut in_conv: Vec<i64> = arr(&d["in-conv"]).iter().map(int).collect();
        in_conv.sort_unstable();
        found.check(
            &format!("{at}: document in-conv"),
            &u.kmeans
                .state
                .in_conv
                .iter()
                .map(|p| p.0 as i64)
                .collect::<Vec<_>>(),
            &in_conv,
        );
        found.check(
            &format!("{at}: document group-clusters"),
            &u.kmeans
                .group_clusters
                .iter()
                .map(|g| (g.id, g.members.clone()))
                .collect::<Vec<_>>(),
            &arr(&d["group-clusters"])
                .iter()
                .map(|g| (int(&g["id"]), arr(&g["members"]).iter().map(int).collect()))
                .collect(),
        );
        found.check(
            &format!("{at}: document fields written"),
            &0,
            &arr(&d["absent"]).len(),
        );

        // The geometry as the document writes it (served axis), when the
        // update has votes; the zero-vote update is the contract's
        // (`zero_votes_give_the_engine_s_empty_contract`).
        if u.matrix.n_cols() == 0 {
            continue;
        }
        let p = &d["pca"];
        let center: Vec<f64> = arr(&p["center"])
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        found.check(
            &format!("{at}: centre length"),
            &u.pca.center.len(),
            &center.len(),
        );
        for (j, (r, py)) in u.pca.center.iter().zip(&center).enumerate() {
            found.float(
                "centre (served axis)",
                emit_axis(*r),
                *py,
                &format!("{at} [{j}]"),
            );
        }
        let comps = arr(&p["comps"]);
        found.check(
            &format!("{at}: component count"),
            &u.pca.comps.len(),
            &comps.len(),
        );
        for (k, (r, py)) in u.pca.comps.iter().zip(comps).enumerate() {
            found.check(
                &format!("{at}: component {k} length"),
                &r.len(),
                &arr(py).len(),
            );
            for (j, (a, b)) in r.iter().zip(arr(py)).enumerate() {
                found.float(
                    "components",
                    *a,
                    b.as_f64().unwrap(),
                    &format!("{at} comp {k} [{j}]"),
                );
            }
        }
        let served = u.geometry.served_projection();
        let projection = arr(&p["comment-projection"]);
        for (k, (r, py)) in served.iter().zip(projection).enumerate() {
            found.check(
                &format!("{at}: projection {k} length"),
                &r.len(),
                &arr(py).len(),
            );
            for (j, (a, b)) in r.iter().zip(arr(py)).enumerate() {
                found.float(
                    "comment projection (served axis)",
                    *a,
                    b.as_f64().unwrap(),
                    &format!("{at} [{k}][{j}]"),
                );
            }
        }
        let extremity = arr(&p["comment-extremity"]);
        found.check(
            &format!("{at}: extremity length"),
            &u.geometry.extremity.len(),
            &extremity.len(),
        );
        for (j, (a, b)) in u.geometry.extremity.iter().zip(extremity).enumerate() {
            found.float(
                "comment extremity",
                *a,
                b.as_f64().unwrap(),
                &format!("{at} [{j}]"),
            );
        }
    }
}

fn certify(name: &str) -> Vec<Update> {
    let c = case(name);
    let (updates, chain, tallies_doc) = run(c);
    assert_eq!(updates.len(), arr(&tallies_doc["ticks"]).len());
    let mut found = Found::default();
    compare_chain(name, &mut found, &updates, &chain);
    compare_tallies(name, &mut found, &updates, &tallies_doc);
    found.assert_clean(name);
    // Stronger than the rule, as observed: on these small inputs the engine
    // as served gives the same bits as this crate everywhere (its BLAS
    // reorders nothing on vectors this short). The tolerance stays the rule;
    // a recording made again on another machine that moves a last bit fails
    // here, and is then a finding to name, not a reason to drop this.
    for (kind, f) in &found.floats {
        assert_eq!(
            f.bits_differ, 0,
            "{name}: {kind}: a float differs in its bits"
        );
    }
    updates
}

#[test]
fn zero_votes_match_python() {
    let updates = certify("zero-votes");
    let u = &updates[0];
    assert_eq!((u.matrix.n_rows(), u.matrix.n_cols()), (0, 0));
    assert!(u.kmeans.state.base_clusters.is_empty() && u.kmeans.group_clusters.is_empty());
    assert_eq!(u.kmeans.chosen_k, None);
}

/// One participant: one base cluster, a k of 2 that gives one group, one
/// component.
#[test]
fn one_participant_matches_python() {
    let updates = certify("one-participant");
    for u in &updates {
        assert_eq!(u.matrix.n_rows(), 1);
        assert_eq!(u.pca.comps.len(), 1, "one row: one component");
        assert_eq!(u.kmeans.group_clusters.len(), 1);
    }
}

/// One comment: every participant in one base cluster, one component.
#[test]
fn one_comment_matches_python() {
    let updates = certify("one-comment");
    for u in &updates {
        assert_eq!(u.matrix.n_cols(), 1);
        assert_eq!(u.pca.comps.len(), 1, "one column: one component");
        assert_eq!(u.kmeans.state.base_clusters.len(), 1);
    }
}

/// Participants who all vote alike: one base cluster, the k of 2 gives one
/// group, the silhouette is 0.0.
#[test]
fn one_base_cluster_matches_python() {
    let updates = certify("one-base-cluster");
    for u in &updates {
        assert_eq!(u.kmeans.state.base_clusters.len(), 1);
        assert_eq!(u.kmeans.group_clusters.len(), 1);
        assert_eq!(
            u.kmeans.silhouettes.get(&2).map(|s| s.to_bits()),
            Some(0.0_f64.to_bits())
        );
    }
}

/// Two camps: two base clusters, the k of 2 makes each its own group, and
/// the silhouette is 0.0 (as many labels as base clusters), so k = 2 is
/// chosen on a score of 0.0.
#[test]
fn two_base_clusters_match_python_with_a_silhouette_of_zero() {
    let updates = certify("two-base-clusters");
    for u in &updates {
        assert_eq!(u.kmeans.state.base_clusters.len(), 2);
        assert_eq!(u.kmeans.group_clusters.len(), 2);
        assert_eq!(
            u.kmeans.silhouettes.get(&2).map(|s| s.to_bits()),
            Some(0.0_f64.to_bits())
        );
        assert_eq!(u.kmeans.chosen_k, Some(2));
        // Python's PCA on votes of rank one: the second component is the
        // first again (the deflated matrix is zero, and the power iteration
        // hands back its start), so every participant and comment lies on
        // the diagonal. Reproduced, and stated.
        assert_eq!(u.pca.comps.len(), 2);
        assert_eq!(u.pca.comps[0], u.pca.comps[1]);
    }
}

/// A first update with no vote, then the two camps: the zero-vote update's
/// components (one zero entry each) are handed on, and the next update
/// starts as from nothing.
#[test]
fn zero_votes_then_votes_match_python() {
    let updates = certify("zero-then-two-base-clusters");
    let plain = certify("two-base-clusters");
    assert_eq!(updates.len(), plain.len() + 1);
    for (a, b) in updates[1..].iter().zip(&plain) {
        assert_eq!(
            a.pca, b.pca,
            "the zero-vote update changes nothing after it"
        );
        assert_eq!(a.kmeans, b.kmeans);
    }
}

/// The empty contract's digest, by the engine's rule
/// (`polismath.empty_output.contract_sha256`): SHA-256 of the JSON of
/// `empty_output`, `legacy_absent_keys` and `legacy_absent_moderation` with sorted keys,
/// no spaces, ASCII.
#[test]
fn the_empty_contract_digest_is_the_engines() {
    let schedule: Value = serde_json::from_str(*EMPTY_CONTRACT).unwrap();
    let mut value = serde_json::Map::new();
    for key in [
        "empty_output",
        "legacy_absent_keys",
        "legacy_absent_moderation",
    ] {
        value.insert(key.to_owned(), schedule[key].clone());
    }
    let text = canonical(&Value::Object(value));
    assert!(text.is_ascii());
    assert_eq!(sha256_hex(text.as_bytes()), EMPTY_CONTRACT_SHA256);
    for c in CASES.iter() {
        let doc: Value = serde_json::from_str(c.tallies).unwrap();
        assert_eq!(
            doc["empty_contract_sha256"].as_str(),
            Some(EMPTY_CONTRACT_SHA256),
            "{}: the digest the engine printed",
            c.name
        );
    }
}

/// `json.dumps(v, sort_keys=True, separators=(",", ":"))` for the values the
/// contract holds: objects, arrays, ASCII strings with no escapes, and
/// integers. Anything else (a float, whose text Python writes its own way)
/// is refused, so a contract that grows one fails here first.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        canonical(&Value::String((*k).clone())),
                        canonical(&o[*k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::String(s) => {
            assert!(
                s.chars()
                    .all(|c| c.is_ascii() && c != '"' && c != '\\' && !c.is_control()),
                "a string the canonical form would escape: {s:?}"
            );
            format!("\"{s}\"")
        }
        Value::Number(n) => {
            assert!(n.is_i64() || n.is_u64(), "a float in the contract: {n}");
            n.to_string()
        }
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_owned(),
    }
}

/// At a zero-vote update the engine's document is its empty contract,
/// field for field; this crate's functions give each of the contract's
/// values except the PCA's three leaves, where they give what the engine's
/// own functions give (`_compute_pca` on an empty matrix: one centre entry
/// and components one zero wide, so one comment at the origin), and the
/// engine's document writes the contract's empty lists instead. So whoever
/// writes the document writes the contract there. The components are not
/// in the contract: the engine's document keeps `_compute_pca`'s `[[0.0], [0.0]]`
/// beside an empty centre, and this crate's components are the same.
#[test]
fn zero_votes_give_the_engine_s_empty_contract() {
    let schedule: Value = serde_json::from_str(*EMPTY_CONTRACT).unwrap();
    let contract = schedule["empty_output"].as_object().unwrap();
    for name in ["zero-votes", "zero-then-two-base-clusters"] {
        let c = case(name);
        let (updates, _, doc) = run(c);
        let u = &updates[0];
        let d = &arr(&doc["ticks"])[0]["document"];

        // The document is the contract.
        for (path, value) in contract {
            let written = match path.strip_prefix("pca.") {
                Some(leaf) => &d["pca"][leaf],
                None => &d[path.as_str()],
            };
            assert_eq!(
                written, value,
                "{name}: the document's {path} is the contract's"
            );
        }

        // What this crate's functions give for each field.
        let rep = u.repness.to_document();
        let gv = Value::Object(Default::default());
        let rust: BTreeMap<&str, Value> = [
            ("n", json!(u.matrix.n_rows())),
            ("n-cmts", json!(u.matrix.n_cols())),
            (
                "tids",
                json!(u.matrix.cols().iter().map(|t| t.0).collect::<Vec<_>>()),
            ),
            (
                "in-conv",
                json!(
                    u.kmeans
                        .state
                        .in_conv
                        .iter()
                        .map(|p| p.0)
                        .collect::<Vec<_>>()
                ),
            ),
            ("consensus", rep["consensus"].clone()),
            (
                "group-aware-consensus",
                if u.tallies.gac.is_empty() {
                    gv.clone()
                } else {
                    json!(null)
                },
            ),
            (
                "group-clusters",
                json!(
                    u.kmeans
                        .group_clusters
                        .iter()
                        .map(|g| g.id)
                        .collect::<Vec<_>>()
                ),
            ),
            (
                "group-votes",
                if u.tallies.group_votes.is_empty() {
                    gv.clone()
                } else {
                    json!(null)
                },
            ),
            (
                "user-vote-counts",
                if u.tallies.user_vote_counts.is_empty() {
                    gv.clone()
                } else {
                    json!(null)
                },
            ),
            (
                "votes-base",
                if u.tallies.votes_base.is_empty() {
                    gv.clone()
                } else {
                    json!(null)
                },
            ),
            (
                "pca.center",
                json!(
                    u.pca
                        .center
                        .iter()
                        .map(|c| emit_axis(*c))
                        .collect::<Vec<_>>()
                ),
            ),
            (
                "pca.comment-projection",
                json!(u.geometry.served_projection()),
            ),
            ("pca.comment-extremity", json!(u.geometry.extremity)),
            // Not this crate's: the poller's timestamp, 0 for no vote.
            ("lastVoteTimestamp", json!(0)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            rust.keys().copied().collect::<BTreeSet<_>>(),
            contract.keys().map(String::as_str).collect::<BTreeSet<_>>(),
            "every field of the contract is accounted for"
        );
        let differ: Vec<&str> = contract
            .iter()
            .filter(|(path, value)| rust[path.as_str()] != **value)
            .map(|(path, _)| path.as_str())
            .collect();
        assert_eq!(
            differ,
            vec![
                "pca.center",
                "pca.comment-extremity",
                "pca.comment-projection"
            ],
            "{name}: the fields whose contract value the document writer must write"
        );
        assert_eq!(u.pca.center, vec![0.0]);
        assert_eq!(u.pca.comps, vec![vec![0.0], vec![0.0]]);
        assert_eq!(u.geometry.projection, vec![[0.0, 0.0]]);
        let comps: Vec<Vec<f64>> = arr(&d["pca"]["comps"])
            .iter()
            .map(|c| arr(c).iter().map(|x| x.as_f64().unwrap()).collect())
            .collect();
        assert_eq!(
            comps, u.pca.comps,
            "{name}: the document's components are this crate's"
        );
        assert_eq!(d["mod-in"], json!([]));
        assert_eq!(d["mod-out"], json!([]));
    }
}

/// Stated, not a difference to fix: the document this recording holds for
/// its zero-vote update comes from calling the engine's update directly on
/// the empty matrix (the recorder's path, which reaches `_compute_pca` and
/// gives components one value wide, `[[0.0], [0.0]]`, beside an empty
/// centre), and `seed_from_document` refuses it: a component one value wide
/// against a centre of none. The poller does not store this shape: its
/// `recompute()` returns before the PCA on an empty matrix and stores two
/// empty components (`[[], []]`), which the seed reads
/// (`zero_vote_seed.rs`). The engine's own `Conversation.from_dict`
/// restores the direct shape and its next update with votes proceeds, as
/// `zero_votes_then_votes_match_python` shows for the update run straight
/// through.
#[test]
fn known_difference_a_seed_refuses_the_engine_s_zero_vote_document() {
    let (_, _, doc) = run(case("zero-then-two-base-clusters"));
    let stored = &arr(&doc["ticks"])[0]["document"];
    assert_eq!(stored["tids"], json!([]));
    assert_eq!(stored["pca"]["center"], json!([]));
    assert_eq!(stored["pca"]["comps"], json!([[0.0], [0.0]]));
    let refused = polis_pca_kmeans::seed_from_document(stored)
        .expect_err("the seed refuses the engine's zero-vote document today");
    assert!(
        refused
            .to_string()
            .contains("a component of 1 values for a centre of 0"),
        "{refused}"
    );
}

/// The SHA-256 above, against the standard vectors.
#[test]
fn sha256_is_sha256() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

/// The inputs say what they are named for, counted from the CSV files
/// themselves (so a regenerated input that no longer is degenerate fails).
#[test]
fn the_generated_inputs_are_what_they_are_named() {
    let shape = |name: &str| {
        let votes = export_votes(case(name).csv);
        let pids: BTreeSet<Pid> = votes.iter().map(|v| v.pid).collect();
        let tids: BTreeSet<Tid> = votes.iter().map(|v| v.tid).collect();
        (votes.len(), pids.len(), tids.len())
    };
    assert_eq!(shape("zero-votes"), (0, 0, 0));
    assert_eq!(shape("one-participant").1, 1);
    assert_eq!(shape("one-comment").2, 1);
}
