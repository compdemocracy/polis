//! What the three certified outputs' tests share (`tests/pca.rs`,
//! `tests/kmeans.rs`, `tests/repness.rs`): the cases, the Rust chain over a
//! case's schedule, each output's Rust value in its recording's shape, and
//! the judgement of a case by its output's rule table.
//!
//! The cases: the public vw export (2 updates) and biodiversity export (6
//! updates), built here from the exports in `delphi/real_data` (copied into
//! `tests/fixtures/real-data/`, read at run time) and held by
//! the SHA-256 each recording names; and the 19 generated short cases
//! (`tests/fixtures/generated/`). Every case passes its sign self-check when
//! it is read (`Case::from_json` refuses a flipped case), and every vote
//! enters as polis-contracts' typed `VoteChoice`, decoded in the case's
//! declared sign.
//!
//! The recordings (`tests/fixtures/{pca,kmeans,repness}/<case id>.json`) are
//! the Python engine's, made by the reference runner
//! (`parity_reference.py`, which is not in this workspace); `PROVENANCE.txt`
//! in each folder says how.
//!
//! The chain: polis-pca-kmeans' fold, PCA, projections, k-means (with the
//! silhouettes and the k smoother) and representativeness, each update warm
//! from the one before, nothing of Python's going in, as
//! `polis-pca-kmeans/tests/degenerate_updates.rs` runs it, with the
//! moderated-out set of each update as the Python engine holds it
//! ([`engine_moderated_out`]).
//!
//! A difference on a case is never loosened: each test names the
//! differences it expects, case by case, with why, and fails if any other
//! difference appears or a named one goes away.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

#[path = "../support/fixtures.rs"]
mod fixtures;

use fixtures::text;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use polis_math_parity::case::{Case, ExportParts, LoadedCase, SelfCheck, Tier};
use polis_math_parity::compare::{Report, compare_updates, float};
use polis_math_parity::recording::Recording;
use polis_math_parity::rule::RuleTable;
use polis_math_parity::votes::VoteChoice;
use polis_pca_kmeans::kmeans::{
    Cluster, KmeansInput, KmeansOutput, KmeansState, VoteCounts, kmeans_update,
    vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{
    Consensus, ConsensusEntry, Repness, RepnessError, repness, unfold_groups,
};
use polis_pca_kmeans::smoother::SmootherState;
use polis_pca_kmeans::{Matrix, Order, Pca, Pid, Tid, fold, pca, project};
use serde_json::{Map, Value, json};

/// Where a case comes from.
pub enum Source {
    /// A generated case file, as checked in.
    Generated(&'static str),
    /// A public export: its repository path, its votes and comments files,
    /// and the schedule the recordings were made with.
    Export {
        dataset: &'static str,
        file: &'static str,
        votes: &'static str,
        comments: &'static str,
        schedule: Schedule,
    },
}

/// A public case's schedule, as the record script cuts it.
#[derive(Clone, Copy)]
pub enum Schedule {
    /// The cumulative vote counts of each update.
    Cuts(&'static [u64]),
    /// This many equal updates, at `floor(i * n / ticks)` votes.
    Ticks(u64),
}

/// One case and its three recordings.
pub struct Fixture {
    pub id: &'static str,
    pub source: Source,
    pub pca: &'static str,
    pub kmeans: &'static str,
    pub repness: &'static str,
}

macro_rules! generated {
    ($id:literal) => {
        Fixture {
            id: $id,
            source: Source::Generated(text(concat!("generated/", $id, ".json"))),
            pca: text(concat!("pca/", $id, ".json")),
            kmeans: text(concat!("kmeans/", $id, ".json")),
            repness: text(concat!("repness/", $id, ".json")),
        }
    };
}

macro_rules! export {
    ($id:literal, $dataset:literal, $stem:literal, $schedule:expr) => {
        Fixture {
            id: $id,
            source: Source::Export {
                dataset: $dataset,
                file: concat!($stem, "-votes.csv"),
                votes: text(&format!("real-data/{}-votes.csv", file_name($stem))),
                comments: text(&format!("real-data/{}-comments.csv", file_name($stem))),
                schedule: $schedule,
            },
            pca: text(concat!("pca/", $id, ".json")),
            kmeans: text(concat!("kmeans/", $id, ".json")),
            repness: text(concat!("repness/", $id, ".json")),
        }
    };
}

/// Every short case: the two public ones, then the generated ones in the
/// generator's catalogue order.
pub static FIXTURES: LazyLock<Vec<Fixture>> = LazyLock::new(|| {
    vec![
        export!(
            "public-vw",
            "vw",
            "delphi/real_data/r6vbnhffkxbd7ifmfbdrd-vw/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd",
            Schedule::Cuts(&[2341, 4683])
        ),
        export!(
            "public-biodiversity",
            "biodiversity",
            "delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53",
            Schedule::Ticks(6)
        ),
        generated!("generated-zero-votes"),
        generated!("generated-one-participant"),
        generated!("generated-one-comment"),
        generated!("generated-one-participant-one-comment"),
        generated!("generated-all-passes"),
        generated!("generated-constant-column"),
        generated!("generated-voted-on-everything"),
        generated!("generated-everyone-on-everything"),
        generated!("generated-ties-everywhere"),
        generated!("generated-moderated-out"),
        generated!("generated-all-moderated-out"),
        generated!("generated-moderated-out-and-back-in"),
        generated!("generated-meta-comments"),
        generated!("generated-revotes"),
        generated!("generated-equal-time-opposite-votes"),
        generated!("generated-out-of-order-commits"),
        generated!("generated-few-comments-few-participants"),
        generated!("generated-very-sparse"),
        generated!("generated-very-dense"),
    ]
});

/// The last part of a path: the export's file name, as copied into this
/// crate's `tests/fixtures/real-data/`.
fn file_name(stem: &str) -> &str {
    stem.rsplit('/').next().unwrap_or(stem)
}

pub fn fixture(id: &str) -> &'static Fixture {
    FIXTURES
        .iter()
        .find(|f| f.id == id)
        .unwrap_or_else(|| panic!("no case {id}"))
}

/// The comment with the most agrees in an export's comments file (the
/// first such, in file order): counted by the export, not from its votes
/// file. The reference runner's `export_self_check` chooses the same.
fn export_self_check(comments_csv: &str) -> SelfCheck {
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

/// The case, read as a file is read (so its sign self-check has run), with
/// its file's SHA-256.
pub fn load(f: &Fixture) -> LoadedCase {
    match &f.source {
        Source::Generated(text) => Case::from_json(text.as_bytes()).unwrap(),
        Source::Export {
            dataset,
            file,
            votes,
            comments,
            schedule,
        } => {
            let n = votes.lines().skip(1).filter(|l| !l.is_empty()).count() as u64;
            let counts: Vec<u64> = match schedule {
                Schedule::Cuts(c) => c.to_vec(),
                Schedule::Ticks(t) => (1..=*t).map(|i| i * n / t).collect(),
            };
            let case = Case::from_export_votes_csv(
                votes,
                ExportParts {
                    id: f.id.to_owned(),
                    dataset: (*dataset).to_owned(),
                    file: (*file).to_owned(),
                    // Recorded with nothing moderated: no comment flags.
                    comments: vec![],
                    schedule: counts
                        .into_iter()
                        .map(|votes| polis_math_parity::case::Cut {
                            votes,
                            math_tick: None,
                            comments: None,
                        })
                        .collect(),
                    self_check: export_self_check(comments),
                    tier: Tier::Short,
                },
            )
            .unwrap();
            Case::from_json(case.to_json().unwrap().as_bytes()).unwrap()
        }
    }
}

/// A recording, checked to be of this case (its id, its file's SHA-256,
/// one value per update) and of this output.
pub fn recording(text: &str, output: &str, case: &LoadedCase) -> Recording {
    let r = Recording::from_json(text.as_bytes()).unwrap();
    assert_eq!(r.output.as_str(), output, "{}", case.case.id);
    r.check_against(case)
        .unwrap_or_else(|e| panic!("{}: {output}: {e}", case.case.id));
    r
}

/// The comments table's `mod` value of a comment moderated out.
const MODERATED_OUT: i8 = -1;

/// The moderated-out set the Python engine holds at each update, from the
/// case's comment flags in force there: the engine's moderation poll lists
/// the comments whose `mod` is moderated out (`PostgresClient.poll_moderation`;
/// a meta comment is not moderated out by it), and
/// `Conversation.update_moderation` takes that list only when it is not
/// empty, else keeps the set it had. So when the last moderated-out comment
/// is moderated back in, the engine keeps it out. This reproduces that, as
/// the engine does it today (a question for the owner of the math, not a
/// fix to make here); `tests/repness.rs` states it on the generated case
/// that moderates a comment out and back in.
pub fn engine_moderated_out(case: &Case) -> Vec<BTreeSet<Tid>> {
    let mut held = BTreeSet::new();
    (0..case.schedule.len())
        .map(|update| {
            let polled = polled_moderated_out(case, update);
            if !polled.is_empty() {
                held = polled;
            }
            held.clone()
        })
        .collect()
}

/// The moderation poll's list at one update: every comment whose flags in
/// force there say moderated out.
pub fn polled_moderated_out(case: &Case, update: usize) -> BTreeSet<Tid> {
    case.comments_at(update)
        .unwrap_or(&[])
        .iter()
        .filter(|c| c.moderated == MODERATED_OUT)
        .map(|c| Tid(c.tid))
        .collect()
}

/// What one update of the Rust chain gives.
pub struct Update {
    pub mod_out: BTreeSet<Tid>,
    pub matrix: Matrix,
    pub pca: Pca,
    pub proj: Vec<(Pid, [f64; 2])>,
    pub counts: VoteCounts,
    pub kmeans: KmeansOutput,
    pub repness: Result<Repness, RepnessError>,
}

fn choice(c: VoteChoice) -> polis_pca_kmeans::VoteChoice {
    match c {
        VoteChoice::Agree => polis_pca_kmeans::VoteChoice::Agree,
        VoteChoice::Disagree => polis_pca_kmeans::VoteChoice::Disagree,
        VoteChoice::Pass => polis_pca_kmeans::VoteChoice::Pass,
    }
}

/// The Rust chain over the case's schedule, with the moderated-out sets
/// `moderated_out` gives (one per update).
pub fn run_chain_with(case: &Case, moderated_out: &[BTreeSet<Tid>]) -> Vec<Update> {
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
    let mut previous: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut out = Vec::with_capacity(case.schedule.len());
    for (update, mod_out) in moderated_out.iter().enumerate() {
        let prefix = &votes[..case.votes_at(update).unwrap().len()];
        let matrix = fold(&order, prefix, mod_out);
        let start = previous.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this_pca = pca(&matrix, start);
        let proj: Vec<(Pid, [f64; 2])> = matrix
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
        let repness = repness(&matrix, &groups, mod_out);
        order = matrix.order().clone();
        previous = Some(this_pca.clone());
        state = kmeans.state.clone();
        out.push(Update {
            mod_out: mod_out.clone(),
            matrix,
            pca: this_pca,
            proj,
            counts,
            kmeans,
            repness,
        });
    }
    out
}

/// The Rust chain with the engine's moderated-out sets.
pub fn run_chain(case: &Case) -> Vec<Update> {
    run_chain_with(case, &engine_moderated_out(case))
}

fn pids(rows: &[Pid]) -> Value {
    rows.iter().map(|p| json!(p.0)).collect()
}

fn floats(xs: &[f64]) -> Value {
    xs.iter().map(|x| float(*x)).collect()
}

/// The `pca` output (the reference runner's `_pca_output`): the matrix's
/// columns, the centre and components on the engine's axis, the
/// participants' projections in the matrix's row order.
pub fn pca_value(u: &Update) -> Value {
    json!({
        "cols": u.matrix.cols().iter().map(|t| json!(t.0)).collect::<Vec<_>>(),
        "center": floats(&u.pca.center),
        "comps": u.pca.comps.iter().map(|c| floats(c)).collect::<Vec<_>>(),
        "proj_pids": pids(u.matrix.rows()),
        "proj": u.proj.iter().map(|(_, xy)| floats(xy)).collect::<Vec<_>>(),
    })
}

fn clusters_value<N>(cs: &[Cluster<N>], member: impl Fn(&N) -> Value, centres: bool) -> Value {
    cs.iter()
        .map(|c| {
            let mut o = Map::new();
            o.insert("id".to_owned(), json!(c.id));
            o.insert(
                "members".to_owned(),
                c.members.iter().map(&member).collect(),
            );
            if centres {
                o.insert("center".to_owned(), floats(&c.center));
            }
            Value::Object(o)
        })
        .collect()
}

/// The smoother's integers. Untouched since the start (nothing chosen yet,
/// this crate's default state), the engine holds its empty dict.
fn smoother_value(s: &SmootherState) -> Value {
    if *s == SmootherState::default() {
        return json!({});
    }
    json!({
        "last_k": s.last_k,
        "last_k_count": s.last_k_count,
        "smoothed_k": s.smoothed_k,
    })
}

/// The `kmeans` output: the shape of `tests/chain.rs` (the reference
/// runner's `_kmeans_output`).
pub fn kmeans_value(u: &Update) -> Value {
    let out = &u.kmeans;
    let pid = |p: &Pid| json!(p.0);
    json!({
        "proj_pids": pids(u.matrix.rows()),
        "vote_counts": u.counts.as_slice().iter().map(|(p, n)| json!([p.0, n])).collect::<Vec<_>>(),
        "n_comments": u.matrix.n_cols(),
        "proj": u.proj.iter().map(|(_, xy)| floats(xy)).collect::<Vec<_>>(),
        "in_conv": out.state.in_conv.iter().map(pid).collect::<Vec<_>>(),
        "base_clusters": clusters_value(&out.state.base_clusters, pid, true),
        "group_clusterings": out.state.group_clusterings.iter()
            .map(|(k, g)| (k.to_string(), clusters_value(g, |m| json!(m), true)))
            .collect::<Map<String, Value>>(),
        "silhouettes": out.silhouettes.iter()
            .map(|(k, s)| (k.to_string(), float(*s)))
            .collect::<Map<String, Value>>(),
        "smoother": smoother_value(&out.state.smoother),
        "chosen_k": out.chosen_k,
        "group_clusters": clusters_value(&out.group_clusters, |m| json!(m), false),
    })
}

/// The consensus with each entry's rank, `p-success * p-test` (the product
/// the selection sorts by), as the reference runner records it.
fn ranked_consensus(c: &Consensus) -> Value {
    let side = |entries: &[ConsensusEntry]| -> Value {
        entries
            .iter()
            .map(|e| {
                json!({
                    "tid": e.tid.0,
                    "n-success": e.n_success,
                    "n-trials": e.n_trials,
                    "p-success": float(e.p_success),
                    "p-test": float(e.p_test),
                    "rank": float(e.p_success * e.p_test),
                })
            })
            .collect()
    };
    json!({ "agree": side(&c.agree), "disagree": side(&c.disagree) })
}

/// The `repness` output (the reference runner's `_repness_output`): the
/// served `repness`, the ranked `consensus`, `repness_full` without its
/// `consensus_comments` (the same lists as `consensus`), the moderated-out
/// set, the group order and whether consensus was evaluated. A Rust error
/// (invalid input to representativeness) is written as `rust_error`, so it
/// is reported as a difference, never hidden.
pub fn repness_value(u: &Update) -> Value {
    let mod_out: Vec<Value> = u.mod_out.iter().map(|t| json!(t.0)).collect();
    let r = match &u.repness {
        Ok(r) => r,
        Err(e) => return json!({ "mod_out": mod_out, "rust_error": e.to_string() }),
    };
    let doc = r.to_document();
    let mut full = doc["repness_full"].as_object().cloned().unwrap_or_default();
    full.remove("consensus_comments");
    json!({
        "mod_out": mod_out,
        "group_order": r.group_repness.iter().map(|(g, _)| g.to_string()).collect::<Vec<_>>(),
        "consensus_evaluated": r.comment_repness.as_ref().is_some_and(|c| !c.is_empty()),
        "repness": doc["repness"],
        "consensus": ranked_consensus(&r.consensus),
        "repness_full": Value::Object(full),
    })
}

/// A difference a test expects on one case: the update and the path the
/// comparer reports it at, and why.
pub struct Named {
    pub case: &'static str,
    pub why: &'static str,
    pub at: &'static [(usize, &'static str)],
}

/// The report of one case for one output.
pub fn judge(
    f: &Fixture,
    output: &str,
    table: &RuleTable,
    value: impl Fn(&Update) -> Value,
) -> Report {
    let case = load(f);
    let text = match output {
        "pca" => f.pca,
        "kmeans" => f.kmeans,
        "repness" => f.repness,
        other => panic!("no recording of {other}"),
    };
    let rec = recording(text, output, &case);
    let rust: Vec<Value> = run_chain(&case.case).iter().map(value).collect();
    compare_updates(table, &rust, &rec.updates)
}

/// Prints a report: every float field, every difference and every tie.
pub fn print(id: &str, report: &Report) {
    for (field, s) in &report.floats {
        println!(
            "{id}: {field}: {} floats, {} differ in their bits, largest difference {:e} ({:?}), over the tolerance {}",
            s.values, s.bits_differ, s.max_abs, s.max_abs_at, s.over
        );
    }
    for d in &report.differences {
        println!("{id}: DIFFERENCE {}", serde_json::to_string(d).unwrap());
    }
    for t in &report.ties {
        println!("{id}: TIE {}", serde_json::to_string(t).unwrap());
    }
}

/// Every short case judged: the cases `named` lists must give exactly the
/// differences named there (update and path, in the comparer's order), and
/// every other case none at all. Prints every report first.
pub fn every_case_by_the_rule_table(
    output: &str,
    table: &RuleTable,
    value: impl Fn(&Update) -> Value + Copy,
    named: &[Named],
) {
    for n in named {
        fixture(n.case);
    }
    let mut failures = Vec::new();
    for f in FIXTURES.iter() {
        let report = judge(f, output, table, value);
        print(f.id, &report);
        let found: Vec<(usize, String)> = report
            .differences
            .iter()
            .map(|d| (d.update, d.path.clone()))
            .collect();
        match named.iter().find(|n| n.case == f.id) {
            None if report.agrees() => println!("{}: {output}: agrees", f.id),
            None => failures.push(format!("{}: {} differences", f.id, found.len())),
            Some(n) => {
                let want: Vec<(usize, String)> =
                    n.at.iter().map(|(u, p)| (*u, (*p).to_owned())).collect();
                if found == want {
                    println!(
                        "{}: {output}: the named differences, and only those ({})",
                        f.id, n.why
                    );
                } else {
                    failures.push(format!(
                        "{}: the differences are not the named ones:\n  found {found:?}\n  named {want:?}",
                        f.id
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{output}:\n{}", failures.join("\n"));
}
