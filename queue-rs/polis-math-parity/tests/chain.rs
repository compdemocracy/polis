//! The chain comparison of polis-pca-kmeans' `chain_witness.rs`, re-expressed
//! through this crate: the public vw (2 updates) and biodiversity (6 updates)
//! exports become cases (read in the export's declared sign, held by their
//! SHA-256, passing the sign self-check from their comments files); the
//! crate's fold, PCA, projections, k-means, silhouette and k-smoother run over
//! each case's schedule with every carried result passed forward, exactly as
//! that test runs them; each update's result is written as JSON in the shape
//! of the Python recording (`polis-pca-kmeans/tests/fixtures/kmeans`, floats
//! there stored as their bits and decoded here); and the one comparer judges
//! the two with a rule table of the same tolerances: every discrete value
//! exact, every float within `1e-6 + 1e-4 * max(|rust|, |python|)`.
//!
//! The verdict must be the one `chain_witness.rs` gives: no difference. A
//! second test changes the recording by hand and checks that the comparer
//! reports each change, so the first cannot pass by comparing nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::sync::LazyLock;
use support::fixtures::text;

use polis_math_parity::case::{Case, Cut, ExportParts, SelfCheck, Tier};
use polis_math_parity::compare::{DiffKind, Report, compare_updates, float};
use polis_math_parity::rule::{Rule, RuleTable, Tolerance};
use polis_math_parity::votes::VoteChoice;
use polis_pca_kmeans::kmeans::{
    Cluster, KmeansInput, KmeansState, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, fold, pca, project};
use serde_json::{Map, Value, json};

static VW: LazyLock<(&'static str, &'static str, &'static str)> = LazyLock::new(|| {
    (
        "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv",
        text("real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-votes.csv"),
        text("real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv"),
    )
});
static VW_PYTHON: LazyLock<&'static str> = LazyLock::new(|| text("chain/vw.json"));
static BIODIVERSITY: LazyLock<(&'static str, &'static str, &'static str)> = LazyLock::new(|| {
    (
        "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
        text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"),
        text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-comments.csv"),
    )
});
static BIODIVERSITY_PYTHON: LazyLock<&'static str> =
    LazyLock::new(|| text("chain/biodiversity.json"));
/// The rule table: `chain_witness.rs`'s comparison, as rules.
fn rules() -> RuleTable {
    let float = Rule::Float(Tolerance::REPLAY);
    RuleTable::new("kmeans-chain", Rule::Exact)
        .unwrap()
        .with("/proj/*/*", float.clone())
        .unwrap()
        .with("/base_clusters/*/center/*", float.clone())
        .unwrap()
        .with("/group_clusterings/*/*/center/*", float.clone())
        .unwrap()
        .with("/silhouettes/*", float)
        .unwrap()
}

/// The comment with the most agrees in an export's comments file (the
/// first such, in file order), as the sign self-check: counted by the
/// export, not from its votes file.
fn self_check(comments_csv: &str) -> SelfCheck {
    let mut lines = comments_csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (tid, agrees, disagrees) = (at("comment-id"), at("agrees"), at("disagrees"));
    let mut best: Option<SelfCheck> = None;
    for line in lines.filter(|l| !l.is_empty()) {
        // The comment's text is the last column; the counts come before it.
        let cells: Vec<&str> = line.splitn(header.len(), ',').collect();
        let check = SelfCheck {
            tid: cells[tid].parse().unwrap(),
            agrees: cells[agrees].parse().unwrap(),
            disagrees: cells[disagrees].parse().unwrap(),
        };
        if best.is_none_or(|b| check.agrees > b.agrees) {
            best = Some(check);
        }
    }
    best.unwrap()
}

fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an integer: {v}"))
}

fn arr(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap_or_else(|| panic!("not an array: {v}"))
}

/// A float the recording stores as its 64 bits, as this crate's formats
/// write floats.
fn bits(v: &Value) -> Value {
    float(f64::from_bits(
        v.as_u64().unwrap_or_else(|| panic!("not float bits: {v}")),
    ))
}

fn point_bits(v: &Value) -> Value {
    Value::Array(arr(v).iter().map(bits).collect())
}

/// The case of one export, its schedule the recording's updates.
fn case_of(
    dataset: &str,
    (file, votes_csv, comments_csv): (&str, &str, &str),
    recording: &Value,
) -> Case {
    let schedule = arr(&recording["ticks"])
        .iter()
        .map(|t| Cut {
            votes: int(&t["n_votes_so_far"]) as u64,
            math_tick: None,
            comments: None,
        })
        .collect();
    let case = Case::from_export_votes_csv(
        votes_csv,
        ExportParts {
            id: format!("public-{dataset}"),
            dataset: dataset.to_owned(),
            file: file.to_owned(),
            // The recording folded the votes alone, with nothing moderated
            // out (chain_witness.rs does the same), so the case carries no
            // comment flags.
            comments: vec![],
            schedule,
            self_check: self_check(comments_csv),
            tier: Tier::Short,
        },
    )
    .unwrap();
    // The export the recording was made from.
    let polis_math_parity::case::Source::Public { sha256, .. } = &case.source else {
        panic!("not public")
    };
    assert_eq!(
        Value::String(sha256.clone()),
        recording["votes_csv_sha256"],
        "{dataset}: not the export the recording names"
    );
    assert_eq!(
        case.votes.len() as i64,
        int(&recording["n_votes"]),
        "{dataset}"
    );
    case
}

fn choice(c: VoteChoice) -> polis_pca_kmeans::VoteChoice {
    match c {
        VoteChoice::Agree => polis_pca_kmeans::VoteChoice::Agree,
        VoteChoice::Disagree => polis_pca_kmeans::VoteChoice::Disagree,
        VoteChoice::Pass => polis_pca_kmeans::VoteChoice::Pass,
    }
}

fn clusters_json<N>(cs: &[Cluster<N>], member: impl Fn(&N) -> Value, centres: bool) -> Value {
    Value::Array(
        cs.iter()
            .map(|c| {
                let mut o = Map::new();
                o.insert("id".to_owned(), json!(c.id));
                o.insert(
                    "members".to_owned(),
                    Value::Array(c.members.iter().map(&member).collect()),
                );
                if centres {
                    o.insert(
                        "center".to_owned(),
                        json!([float(c.center[0]), float(c.center[1])]),
                    );
                }
                Value::Object(o)
            })
            .collect(),
    )
}

/// The chain over the case's schedule, each update written as JSON.
fn rust_updates(case: &Case) -> Vec<Value> {
    let votes: Vec<polis_pca_kmeans::Vote> = case
        .votes
        .iter()
        .map(|v| polis_pca_kmeans::Vote {
            pid: Pid(v.pid),
            tid: Tid(v.tid),
            choice: choice(v.choice),
            created: v.created_ms,
        })
        .collect();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut out_updates = Vec::new();
    for (update, _) in case.schedule.iter().enumerate() {
        let prefix = &votes[..case.votes_at(update).unwrap().len()];
        let matrix = fold(&order, prefix, &BTreeSet::new());
        let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this_pca = pca(&matrix, start);
        let proj: Vec<(Pid, [f64; 2])> = matrix
            .rows()
            .iter()
            .copied()
            .zip(project(&matrix, &this_pca))
            .collect();
        let counts = vote_counts_before_moderation(matrix.rows(), prefix);
        let input = KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        };
        let out = kmeans_update(&input, &state);
        let pid = |p: &Pid| json!(p.0);
        out_updates.push(json!({
            "proj_pids": matrix.rows().iter().map(pid).collect::<Vec<_>>(),
            "vote_counts": counts.as_slice().iter().map(|(p, n)| json!([p.0, n])).collect::<Vec<_>>(),
            "n_comments": matrix.n_cols(),
            "proj": proj.iter().map(|(_, xy)| json!([float(xy[0]), float(xy[1])])).collect::<Vec<_>>(),
            "in_conv": out.state.in_conv.iter().map(pid).collect::<Vec<_>>(),
            "base_clusters": clusters_json(&out.state.base_clusters, pid, true),
            "group_clusterings": out.state.group_clusterings.iter()
                .map(|(k, g)| (k.to_string(), clusters_json(g, |m| json!(m), true)))
                .collect::<Map<String, Value>>(),
            "silhouettes": out.silhouettes.iter()
                .map(|(k, s)| (k.to_string(), float(*s)))
                .collect::<Map<String, Value>>(),
            "smoother": {
                "last_k": out.state.smoother.last_k,
                "last_k_count": out.state.smoother.last_k_count,
                "smoothed_k": out.state.smoother.smoothed_k,
            },
            "chosen_k": out.chosen_k,
            "group_clusters": clusters_json(&out.group_clusters, |m| json!(m), false),
        }));
        order = matrix.into_order();
        previous_pca = Some(this_pca);
        state = out.state;
    }
    out_updates
}

fn recorded_clusters(v: &Value, centres: bool) -> Value {
    Value::Array(
        arr(v)
            .iter()
            .map(|c| {
                let mut o = Map::new();
                o.insert("id".to_owned(), c["id"].clone());
                o.insert("members".to_owned(), c["members"].clone());
                if centres {
                    o.insert("center".to_owned(), point_bits(&c["center"]));
                }
                Value::Object(o)
            })
            .collect(),
    )
}

/// The recording's updates in the same shape, floats decoded from their bits.
fn python_updates(recording: &Value) -> Vec<Value> {
    arr(&recording["ticks"])
        .iter()
        .map(|t| {
            // The in-conversation set, as a set: sorted.
            let mut in_conv: Vec<i64> = arr(&t["in_conv"]).iter().map(int).collect();
            in_conv.sort_unstable();
            json!({
                "proj_pids": t["proj_pids"],
                "vote_counts": t["vote_counts"],
                "n_comments": t["n_comments"],
                "proj": arr(&t["proj"]).iter().map(point_bits).collect::<Vec<_>>(),
                "in_conv": in_conv,
                "base_clusters": recorded_clusters(&t["base_clusters"], true),
                "group_clusterings": t["group_clusterings"].as_object().unwrap().iter()
                    .map(|(k, g)| (k.clone(), recorded_clusters(g, true)))
                    .collect::<Map<String, Value>>(),
                "silhouettes": t["silhouettes"].as_object().unwrap().iter()
                    .map(|(k, s)| (k.clone(), bits(s)))
                    .collect::<Map<String, Value>>(),
                "smoother": t["smoother"],
                "chosen_k": t["smoother"]["smoothed_k"],
                "group_clusters": recorded_clusters(&t["group_clusters"], false),
            })
        })
        .collect()
}

fn both(dataset: &str, export: (&str, &str, &str), recording: &str) -> (Vec<Value>, Vec<Value>) {
    let recording: Value = serde_json::from_str(recording).unwrap();
    let case = case_of(dataset, export, &recording);
    (rust_updates(&case), python_updates(&recording))
}

fn print(dataset: &str, report: &Report) {
    for (field, stat) in &report.floats {
        println!(
            "{dataset}: {field}: {} floats, {} differ in their bits, largest difference {:e} ({:?})",
            stat.values, stat.bits_differ, stat.max_abs, stat.max_abs_at
        );
    }
    for d in &report.differences {
        println!(
            "{dataset}: DIFFERENCE {}",
            serde_json::to_string(d).unwrap()
        );
    }
    for t in &report.ties {
        println!("{dataset}: TIE {}", serde_json::to_string(t).unwrap());
    }
}

#[test]
fn the_chain_agrees_with_python_through_the_comparer() {
    let table = rules();
    let mut differences = 0;
    for (dataset, export, recording, updates) in [
        ("vw", *VW, *VW_PYTHON, 2),
        ("biodiversity", *BIODIVERSITY, *BIODIVERSITY_PYTHON, 6),
    ] {
        let (rust, python) = both(dataset, export, recording);
        assert_eq!(python.len(), updates, "{dataset}");
        let report = compare_updates(&table, &rust, &python);
        print(dataset, &report);
        assert_eq!(report.updates, updates);
        // Every kind of float was compared.
        for field in [
            "/proj/*/*",
            "/base_clusters/*/center/*",
            "/group_clusterings/*/*/center/*",
            "/silhouettes/*",
        ] {
            assert!(
                report.floats.get(field).is_some_and(|s| s.values > 0),
                "{dataset}: no {field}"
            );
        }
        differences += report.differences.len();
    }
    assert_eq!(
        differences, 0,
        "the comparer found differences (printed above)"
    );
}

#[test]
fn the_comparer_reports_a_changed_recording() {
    let (rust, mut python) = both("vw", *VW, *VW_PYTHON);
    let table = rules();
    // A projection moved by more than the tolerance.
    let x = python[1]["proj"][3][0].as_f64().unwrap();
    python[1]["proj"][3][0] = float(x + 1e-3);
    // A participant moved between base clusters' member lists.
    let moved = python[0]["base_clusters"][0]["members"][0].clone();
    python[0]["base_clusters"][1]["members"]
        .as_array_mut()
        .unwrap()
        .push(moved);
    // The chosen k written as a decimal.
    python[1]["chosen_k"] = float(python[1]["chosen_k"].as_f64().unwrap());
    let report = compare_updates(&table, &rust, &python);
    let found: Vec<(usize, String, DiffKind)> = report
        .differences
        .iter()
        .map(|d| (d.update, d.path.clone(), d.kind.clone()))
        .collect();
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(
        matches!(&found[0], (0, p, DiffKind::Length { .. }) if p == "/base_clusters/1/members")
    );
    assert!(matches!(&found[1], (1, p, DiffKind::Type { .. }) if p == "/chosen_k"));
    assert!(matches!(&found[2], (1, p, DiffKind::OverTolerance { .. }) if p == "/proj/3/0"));
    assert_eq!(report.floats["/proj/*/*"].over, 1);
}
