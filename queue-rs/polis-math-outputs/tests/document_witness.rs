//! The document writer against the Python engine: for every recorded update,
//! this crate's whole chain (the fold with the moderation the update was
//! given, the PCA warm from the previous update, the projections, k-means
//! with the silhouette and the smoother, representativeness and consensus,
//! the tallies, the comment geometry, the comment priorities from the
//! previous update's group votes) is run from the same votes, its outputs are
//! written as the `math_main` document (`polis_math_outputs::document`), and
//! that document is compared with the one the Python poller stores for the
//! same update (`tests/fixtures/document/`, made by
//! `make_document_witness.py` there: `to_dict` and the writer's empty view,
//! through the service's encoder and back, with its key order kept).
//!
//! Nothing recorded from Python enters the chain but the votes and the
//! moderation poll each update was given, and one field goes in from
//! Python's own document: the wall-clock `math_tick`, which this crate has
//! no clock for. Every other field is the writer's own, `vote_stats`,
//! `proj` and `participant_info` included, and nothing is left out.
//!
//! Rules: every object's keys in the same order; every integer, string,
//! boolean and null equal; an integer never where Python has a float or the
//! other way; a float from the geometry (the PCA's leaves, `proj`, the
//! base and group clusters' centres, the comment priorities, which read
//! the extremity) within the certification's tolerance (`1e-6 + 1e-4 *
//! max`) against the engine as served; every other float (the tallies'
//! consensus, representativeness and consensus, the integer-derived
//! statistics) equal as Postgres stores it, which is its bits except that
//! negative zero is zero; and `participant_info`'s correlations, and only
//! they, within the rounding of their one dot product
//! (`support::correlation_within_roundoff`, at most 1e-9). Those
//! correlations were once held equal as stored, when the crate computed
//! their dot products with a port of the recording platform's BLAS kernel;
//! it carries no port now and adds each product in one written order, so
//! their last bits are its own (`src/participant_info.rs`, the note on the
//! dot product). When every float is equal in its bits, the text the writer
//! encodes is the engine's encoded text, byte for byte; when the only floats
//! that are not are correlations within that rounding, the text with each of
//! them written as the engine's is the engine's, byte for byte.
//!
//! A NaN or an infinity is never in a document: the writer refuses it (its
//! own test is in `src/document/tests.rs`); the recorder records an update
//! whose document the engine's encoder could not write without one as
//! refused, and none is.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use polis_math_outputs::comment_geometry::{CommentGeometry, project_comments};
use polis_math_outputs::document::{
    Document, DocumentInputs, EmptyContract, Json, Moderation, Object, document, python_set_order,
};
use polis_math_outputs::priorities::{CommentPriorities, comment_priorities};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{Tallies, tallies};
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, KmeansState, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::{Repness, repness, unfold_groups};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, fold, pca, project};
use support::fixtures::text as fixture;
use support::recorded::{Floats, export_votes, try_export_votes};
use support::sha256::sha256_hex;

static VW: LazyLock<&'static str> = LazyLock::new(|| fixture("vw/votes.csv"));
static BIODIVERSITY: LazyLock<&'static str> =
    LazyLock::new(|| fixture("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
/// The engine's empty-output contract, its one statement; the writer is given
/// it (it reads no file).
static EMPTY_STATEMENT: LazyLock<&'static str> =
    LazyLock::new(|| fixture("empty-contract/pc-zerovote-01-empty.json"));
macro_rules! recording {
    ($name:literal) => {
        fixture(concat!("document/", $name, ".json"))
    };
}

macro_rules! degenerate {
    ($csv:literal) => {
        fixture(concat!("degenerate/", $csv))
    };
}

macro_rules! input {
    ($csv:literal) => {
        fixture(concat!("document-inputs/", $csv))
    };
}

fn get<'a>(v: &'a Json, key: &str) -> &'a Json {
    match v {
        Json::Object(o) => o.get(key).unwrap_or_else(|| panic!("no {key}")),
        _ => panic!("not an object looking for {key}"),
    }
}

fn arr(v: &Json) -> &[Json] {
    match v {
        Json::Array(a) => a,
        _ => panic!("not an array: {v:?}"),
    }
}

fn int(v: &Json) -> i64 {
    match v {
        Json::Int(i) => *i,
        _ => panic!("not an integer: {v:?}"),
    }
}

fn text(v: &Json) -> &str {
    match v {
        Json::Str(s) => s,
        _ => panic!("not a string: {v:?}"),
    }
}

/// The recorder's form back to a value: `{"o": [[k, v], ...]}` an object in
/// that order, `{"f": hex}` a float by its bits.
fn decode(v: &Json) -> Json {
    match v {
        Json::Object(o) if o.len() == 1 && o.get("o").is_some() => Json::Object(
            arr(get(v, "o"))
                .iter()
                .map(|e| {
                    let e = arr(e);
                    (text(&e[0]).to_owned(), decode(&e[1]))
                })
                .collect::<Object>(),
        ),
        Json::Object(o) if o.len() == 1 && o.get("f").is_some() => Json::Float(f64::from_bits(
            u64::from_str_radix(text(get(v, "f")), 16).unwrap(),
        )),
        Json::Object(_) => panic!("an object the recorder does not write: {v:?}"),
        Json::Array(a) => Json::Array(a.iter().map(decode).collect()),
        other => other.clone(),
    }
}

fn tids(v: &Json) -> BTreeSet<Tid> {
    arr(v)
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect()
}

/// Python's update_moderation on the poll it was given: each set replaced
/// only by a poll that names some, applied from then on.
fn moderate(m: &mut Moderation, poll: &Json) {
    if matches!(poll, Json::Null) {
        return;
    }
    let kept = |previous: &BTreeSet<Tid>, polled: BTreeSet<Tid>| {
        if polled.is_empty() {
            previous.clone()
        } else {
            polled
        }
    };
    m.mod_out = kept(&m.mod_out, tids(get(poll, "mod_out_tids")));
    m.mod_in = kept(&m.mod_in, tids(get(poll, "mod_in_tids")));
    m.meta = kept(&m.meta, tids(get(poll, "meta_tids")));
    let ptpts: BTreeSet<Pid> = arr(get(poll, "mod_out_ptpts"))
        .iter()
        .map(|p| Pid(i32::try_from(int(p)).unwrap()))
        .collect();
    if !ptpts.is_empty() {
        m.mod_out_ptpts = ptpts;
    }
    m.applied = true;
}

/// Is the float at this place (`<case> update <n>: <path>`) from the
/// geometry?
fn geometric(at: &str) -> bool {
    let at = at.split_once(": ").map_or(at, |(_, path)| path);
    [
        ".pca.",
        ".proj.",
        ".base-clusters.x",
        ".base-clusters.y",
        ".comment-priorities.",
    ]
    .iter()
    .any(|p| at.starts_with(p))
        || ((at.starts_with(".group-clusters[") || at.starts_with(".group_clusters["))
            && at.contains("].center"))
}

/// Is the float at this place one of `participant_info`'s correlations (the
/// one dot product the engine hands to BLAS, compared within its rounding)?
/// Nothing else is: the product feeds no other field.
fn a_correlation(at: &str) -> bool {
    let at = at.split_once(": ").map_or(at, |(_, path)| path);
    at.starts_with(".participant_info.") && at.contains(".group_correlations.")
}

/// Is the list at this place one of the engine's sets of ids (the
/// moderation lists)?
fn a_set(at: &str) -> bool {
    let at = at.split_once(": ").map_or(at, |(_, path)| path);
    [
        ".moderation.mod_out_tids",
        ".moderation.mod_in_tids",
        ".moderation.meta_tids",
        ".moderation.mod_out_ptpts",
        ".mod-out",
        ".mod-in",
        ".meta-tids",
    ]
    .contains(&at)
}

#[derive(Default)]
struct Found {
    /// Moderation lists with Python's members in another order.
    set_order: Vec<String>,
    discrete: usize,
    exact: usize,
    /// Floats equal as stored but not in their bits (only negative zero).
    zero_signs: usize,
    geometry: Floats,
    /// `participant_info`'s correlations, within their dot product's
    /// rounding.
    correlations: Floats,
    differ: Vec<String>,
}

impl Found {
    fn walk(&mut self, at: &str, rust: &Json, python: &Json) {
        match (rust, python) {
            (Json::Object(r), Json::Object(p)) => {
                self.discrete += 1;
                let rk: Vec<&str> = r.keys().collect();
                let pk: Vec<&str> = p.keys().collect();
                if rk != pk {
                    self.differ
                        .push(format!("{at}: keys\n  rust   {rk:?}\n  python {pk:?}"));
                    return;
                }
                for ((k, rv), (_, pv)) in r.entries().iter().zip(p.entries()) {
                    self.walk(&format!("{at}.{k}"), rv, pv);
                }
            }
            (Json::Array(r), Json::Array(p)) if a_set(at) && r != p => {
                self.discrete += 1;
                let sorted = |a: &[Json]| {
                    let mut v: Vec<i64> = a.iter().map(int).collect();
                    v.sort_unstable();
                    v
                };
                if sorted(r) == sorted(p) {
                    self.set_order
                        .push(format!("{at}: rust {r:?}, python {p:?}"));
                } else {
                    self.differ
                        .push(format!("{at}:\n  rust   {r:?}\n  python {p:?}"));
                }
            }
            (Json::Array(r), Json::Array(p)) => {
                self.discrete += 1;
                if r.len() != p.len() {
                    self.differ.push(format!(
                        "{at}: {} entries against Python's {}",
                        r.len(),
                        p.len()
                    ));
                    return;
                }
                for (i, (rv, pv)) in r.iter().zip(p).enumerate() {
                    self.walk(&format!("{at}[{i}]"), rv, pv);
                }
            }
            (Json::Float(r), Json::Float(p)) => {
                if geometric(at) {
                    self.geometry.add(*r, *p, at);
                } else if a_correlation(at) {
                    self.correlations.add_correlation(*r, *p, at);
                } else {
                    self.exact += 1;
                    if r.to_bits() != p.to_bits() {
                        if r == p {
                            self.zero_signs += 1;
                        } else {
                            self.differ.push(format!(
                                "{at}:\n  rust   {r:e} ({:#018x})\n  python {p:e} ({:#018x})",
                                r.to_bits(),
                                p.to_bits()
                            ));
                        }
                    }
                }
            }
            (r, p) => {
                self.discrete += 1;
                if r != p {
                    self.differ
                        .push(format!("{at}:\n  rust   {r:?}\n  python {p:?}"));
                }
            }
        }
    }
}

/// The bound on a correlation is its dot product's rounding and no wider, and
/// no other float is given it: 0.500 against 0.504 is past it, the rounding
/// itself is inside it, and the same pair anywhere else in the document is
/// held to its own rule (equal as stored).
#[test]
fn a_correlation_of_0_500_against_0_504_is_a_difference() {
    let at = "update 1: .participant_info.7.group_correlations.0";
    let mut found = Found::default();
    found.walk(at, &Json::Float(0.500), &Json::Float(0.504));
    assert_eq!(
        found.correlations.over.len(),
        1,
        "{:?}",
        found.correlations.over
    );
    let mut found = Found::default();
    found.walk(at, &Json::Float(1.000_000_000_000_000_2), &Json::Float(1.0));
    assert!(found.correlations.over.is_empty() && found.differ.is_empty());
    assert_eq!(found.correlations.bits_differ, 1);
    // The rounding is the correlations' only: one unit in the last place
    // anywhere else is a difference.
    for elsewhere in [
        "update 1: .participant_info.7.n_votes",
        "update 1: .repness.0[0].repness",
        "update 1: .consensus.agree[0].p-success",
    ] {
        let mut found = Found::default();
        found.walk(
            elsewhere,
            &Json::Float(1.000_000_000_000_000_2),
            &Json::Float(1.0),
        );
        assert_eq!(found.differ.len(), 1, "{elsewhere}");
        assert_eq!(found.correlations.values, 0, "{elsewhere}");
    }
}

/// `written` with every correlation of its `participant_info` that is the
/// engine's within its dot product's rounding replaced by the engine's own
/// value. Nothing else is touched, and a correlation past the rounding stays
/// as written, for the byte comparison (and `Found`) to refuse.
fn with_engine_correlations(written: &Object, python: &Json) -> Object {
    fn substitute(at: &str, rust: &Json, python: &Json) -> Json {
        match (rust, python) {
            (Json::Object(r), Json::Object(p)) => {
                let mut out = Object::new();
                for (k, rv) in r.entries() {
                    let v = match p.get(k) {
                        Some(pv) => substitute(&format!("{at}.{k}"), rv, pv),
                        None => rv.clone(),
                    };
                    out.set(k, v);
                }
                Json::Object(out)
            }
            (Json::Float(r), Json::Float(p))
                if a_correlation(at) && support::correlation_within_roundoff(*r, *p) =>
            {
                Json::Float(*p)
            }
            (r, _) => r.clone(),
        }
    }
    let mut out = written.clone();
    if let (Some(info), Json::Object(p)) = (written.get("participant_info"), python)
        && let Some(engine) = p.get("participant_info")
    {
        out.set(
            "participant_info",
            substitute(".participant_info", info, engine),
        );
    }
    out
}

/// What one case found.
#[derive(Default)]
struct Report {
    updates: usize,
    found: Found,
    /// Updates whose every float is equal in its bits.
    bit_equal: usize,
    /// Updates whose every float is equal in its bits but, at most,
    /// correlations within their dot product's rounding; and of those, the
    /// ones whose encoded text, with each such correlation written as the
    /// engine's, is the engine's byte for byte.
    equal_but_rounding: usize,
    byte_equal: usize,
    byte_differ: Vec<String>,
}

fn run(name: &str, csv: &str, recording: &str) -> Report {
    let rec: Json = serde_json::from_str(recording).unwrap();
    assert_eq!(
        sha256_hex(csv.as_bytes()),
        text(get(&rec, "votes_csv_sha256")),
        "{name}: the CSV is the one the recording was made from"
    );
    let votes = export_votes(csv);
    assert_eq!(
        votes.len() as i64,
        int(get(&rec, "n_votes")),
        "{name}: votes"
    );
    let zid = int(get(&rec, "zid"));
    let contract = EmptyContract::from_statement(*EMPTY_STATEMENT).unwrap();
    let mut report = Report::default();
    let mut order = Order::default();
    let mut previous_pca: Option<Pca> = None;
    let mut state = KmeansState::default();
    let mut held: Option<Tallies> = None;
    let mut moderation = Moderation::default();
    for tick in arr(get(&rec, "ticks")) {
        let u = int(get(tick, "tick"));
        let at = format!("{name} update {u}");
        let Json::Object(t) = tick else {
            panic!("{at}: not an object")
        };
        assert!(
            t.get("refused").is_none(),
            "{at}: the engine refused its document"
        );
        let python = decode(get(tick, "document"));
        let prefix = &votes[..usize::try_from(int(get(tick, "n_votes_so_far"))).unwrap()];
        moderate(&mut moderation, get(tick, "poll"));
        let last_updated = prefix.iter().map(|v| v.created).max().unwrap_or(0);
        let matrix = fold(&order, prefix, &moderation.mod_out);
        let raw = fold_raw(&order, prefix);
        assert_eq!(raw.matrix().rows(), matrix.rows());
        assert_eq!(raw.matrix().cols(), matrix.cols());
        let this_pca: Pca;
        let kmeans: KmeansOutput;
        let rep: Option<Repness>;
        let t: Tallies;
        let geometry: CommentGeometry;
        let priorities: CommentPriorities;
        if prefix.is_empty() {
            // The engine's recompute returns before any step: nothing is
            // computed and nothing carried changes.
            this_pca = pca(&matrix, &[]);
            kmeans = KmeansOutput {
                state: state.clone(),
                silhouettes: Default::default(),
                chosen_k: None,
                group_clusters: Vec::new(),
            };
            rep = None;
            t = Tallies::default();
            geometry = CommentGeometry::default();
            priorities = CommentPriorities::default();
        } else {
            let start = previous_pca.as_ref().map_or(&[][..], |p| &p.comps[..]);
            this_pca = pca(&matrix, start);
            let proj: Vec<(Pid, Point)> = matrix
                .rows()
                .iter()
                .copied()
                .zip(project(&matrix, &this_pca))
                .collect();
            let counts = vote_counts_before_moderation(matrix.rows(), prefix);
            kmeans = kmeans_update(
                &KmeansInput {
                    proj: &proj,
                    vote_counts: &counts,
                    n_comments: matrix.n_cols(),
                },
                &state,
            );
            let groups =
                unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters).unwrap();
            rep = Some(repness(&matrix, &groups, &moderation.mod_out).unwrap());
            t = tallies(&raw, &kmeans).unwrap();
            geometry = project_comments(&this_pca).unwrap();
            priorities = comment_priorities(held.as_ref(), &geometry, &moderation.meta, &matrix);
            if priorities.keeps_this_update_s_group_votes() {
                held = Some(t.clone());
            }
        }
        let Json::Object(py) = &python else {
            panic!("{at}: the document is not an object")
        };
        let inputs = DocumentInputs {
            zid,
            raw: &raw,
            pca: &this_pca,
            geometry: &geometry,
            kmeans: &kmeans,
            repness: rep.as_ref(),
            tallies: &t,
            priorities: &priorities,
            moderation: &moderation,
            arrival_order: matrix.cols(),
            last_updated,
            math_tick: int(py.get("math_tick").unwrap()),
            empty_contract: &contract,
        };
        let written = document(&inputs).unwrap_or_else(|e| panic!("{at}: {e}"));
        let before = (
            report.found.differ.len(),
            report.found.geometry.bits_differ,
            report.found.zero_signs,
        );
        let correlations_before = report.found.correlations.bits_differ;
        report.found.walk(
            &format!("{at}: "),
            &Json::Object(written.value.clone()),
            &python,
        );
        report.updates += 1;
        if (
            report.found.differ.len(),
            report.found.geometry.bits_differ,
            report.found.zero_signs,
        ) == before
        {
            if report.found.correlations.bits_differ == correlations_before {
                report.bit_equal += 1;
            }
            report.equal_but_rounding += 1;
            // The engine's bytes hold its correlations to their bits; the
            // crate's are the engine's within the rounding of one dot
            // product (the header says why). The text compared has each such
            // correlation written as the engine's, so everything else of the
            // document is still held to the engine's bytes.
            let bytes = Document {
                value: with_engine_correlations(&written.value, &python),
            }
            .to_python_json();
            if sha256_hex(bytes.as_bytes()) == text(get(tick, "encoded_sha256"))
                && bytes.len() as i64 == int(get(tick, "encoded_bytes"))
            {
                report.byte_equal += 1;
            } else {
                report.byte_differ.push(at.clone());
            }
        }
        if !prefix.is_empty() {
            order = matrix.into_order();
            previous_pca = Some(this_pca);
            state = kmeans.state;
        }
    }
    report
}

/// Runs a case and holds it to the rules; `set_order` is where (`update <n>:
/// <path>`) a moderation list is allowed Python's members in another order:
/// a known difference, named in each test that allows one.
fn certify(name: &str, csv: &str, recording: &str, set_order: &[&str]) {
    let r = run(name, csv, recording);
    let f = &r.found;
    println!(
        "{name}: {} updates; {} discrete values, {} exact floats ({} negative zeros equal as stored), {} geometry floats ({} differ in their bits, largest difference {:e} at {}), {} correlations ({} differ in their bits, largest difference {:e} at {}); {} updates equal in every bit, {} equal but for correlations within their rounding, {} of those byte for byte with the engine's correlations written",
        r.updates,
        f.discrete,
        f.exact,
        f.zero_signs,
        f.geometry.values,
        f.geometry.bits_differ,
        f.geometry.max_abs,
        f.geometry.max_at,
        f.correlations.values,
        f.correlations.bits_differ,
        f.correlations.max_abs,
        f.correlations.max_at,
        r.bit_equal,
        r.equal_but_rounding,
        r.byte_equal
    );
    for d in f.differ.iter().take(20) {
        println!("{name}: DIFFERENCE {d}");
    }
    for o in f.geometry.over.iter().take(20) {
        println!("{name}: OVER TOLERANCE {o}");
    }
    for o in f.correlations.over.iter().take(20) {
        println!("{name}: CORRELATION PAST ITS DOT PRODUCT'S ROUNDING {o}");
    }
    for b in &r.byte_differ {
        println!("{name}: BYTES DIFFER {b}");
    }
    for s in &f.set_order {
        println!("{name}: SET ORDER {s}");
    }
    let places: Vec<String> = f
        .set_order
        .iter()
        .map(|s| {
            let s = s.strip_prefix(&format!("{name} ")).unwrap_or(s);
            s.split_once(": rust").map_or(s, |(p, _)| p).to_owned()
        })
        .collect();
    assert_eq!(
        places, set_order,
        "{name}: the moderation lists in another order than Python's"
    );
    assert!(r.updates > 0, "{name}: no update");
    assert!(
        f.differ.is_empty(),
        "{name}: {} differences, the first: {}",
        f.differ.len(),
        f.differ[0]
    );
    assert!(
        f.geometry.over.is_empty(),
        "{name}: {} geometry floats past the tolerance",
        f.geometry.over.len()
    );
    assert!(
        f.correlations.over.is_empty(),
        "{name}: {} correlations past their dot product's rounding",
        f.correlations.over.len()
    );
    assert!(
        r.byte_differ.is_empty(),
        "{name}: equal in every bit (but, at most, correlations within their rounding) and not in its bytes: {:?}",
        r.byte_differ
    );
}

#[test]
fn vw_in_ten_updates_never_moderated_matches_python() {
    certify("vw-10", *VW, recording!("vw-10"), &[]);
}

/// The known difference: a set the moderation poll did not replace. The
/// engine keeps the previous set when the poll names none (its kept-set
/// rule), and copies the conversation at each step of each update
/// (`update_votes`, `update_moderation`, `recompute`: three copies), and a
/// copy of a set of ids whose ids share a slot of its table swaps them. The
/// writer writes the order of a set the poll made this update (made in
/// ascending order, copied once). Smallest input: meta comments 3 and 11
/// (slot 3 of eight: 11 takes slot 0) polled at update 2 and kept at update
/// 3: Python writes [3, 11] at update 2 and [11, 3] at update 3; the writer
/// writes [3, 11] at both. The same for the moderated-in 13 and 21 (slot 5)
/// kept at update 4 (at update 5, six copies later, the orders agree again).
const KEPT_SETS_IN_ANOTHER_ORDER: [&str; 4] = [
    "update 3: .moderation.meta_tids",
    "update 3: .meta-tids",
    "update 4: .moderation.mod_in_tids",
    "update 4: .mod-in",
];

#[test]
fn vw_in_five_updates_with_moderation_and_meta_matches_python() {
    certify(
        "vw-moderation-5",
        *VW,
        recording!("vw-moderation-5"),
        &KEPT_SETS_IN_ANOTHER_ORDER,
    );
}

#[test]
fn biodiversity_in_six_updates_matches_python() {
    certify(
        "biodiversity-6",
        *BIODIVERSITY,
        recording!("biodiversity-6"),
        &[],
    );
}

#[test]
fn the_public_battery_s_vw_single_cut_matches_python() {
    certify(
        "battery-vw-single-cut",
        *VW,
        recording!("battery-vw-single-cut"),
        &[],
    );
}

#[test]
fn the_public_battery_s_vw_first_56_votes_one_by_one_match_python() {
    certify(
        "battery-vw-every-vote-56",
        *VW,
        recording!("battery-vw-every-vote-56"),
        &[],
    );
}

#[test]
fn zero_votes_match_python_s_complete_empty_structure() {
    certify(
        "zero-votes",
        degenerate!("zero-votes.csv"),
        recording!("zero-votes"),
        &[],
    );
}

/// No vote, with comments moderated in and out and a meta comment: the
/// complete empty structure with the moderation lists it was given.
#[test]
fn zero_votes_with_comments_moderated_match_python_s_complete_empty_structure() {
    certify(
        "zero-votes-comments-moderated",
        degenerate!("zero-votes.csv"),
        recording!("zero-votes-comments-moderated"),
        &[],
    );
}

#[test]
fn zero_votes_then_votes_never_moderated_match_python() {
    certify(
        "zero-then-two-base-clusters",
        degenerate!("two-base-clusters.csv"),
        recording!("zero-then-two-base-clusters"),
        &[],
    );
}

#[test]
fn degenerate_conversations_match_python() {
    for (name, csv) in [
        ("one-participant", degenerate!("one-participant.csv")),
        ("one-comment", degenerate!("one-comment.csv")),
        ("one-base-cluster", degenerate!("one-base-cluster.csv")),
        ("two-base-clusters", degenerate!("two-base-clusters.csv")),
    ] {
        let recording = match name {
            "one-participant" => recording!("one-participant"),
            "one-comment" => recording!("one-comment"),
            "one-base-cluster" => recording!("one-base-cluster"),
            _ => recording!("two-base-clusters"),
        };
        certify(name, csv, recording, &[]);
    }
}

#[test]
fn a_set_of_ids_is_ordered_as_cpython_iterates_it() {
    let rec: Json = serde_json::from_str(fixture("document/set-orders.json")).unwrap();
    let ints = |v: &Json| arr(v).iter().map(int).collect::<Vec<_>>();
    let cases = arr(get(&rec, "cases"));
    // The recorder's cases: six named, two for each of seven sizes, three
    // more (make_document_witness.py).
    assert_eq!(cases.len(), 23);
    for case in cases {
        let name = text(get(case, "name"));
        let iterated = ints(get(case, "iterated"));
        assert_eq!(
            python_set_order(&ints(get(case, "inserted"))),
            iterated,
            "{name}"
        );
        assert_eq!(
            python_set_order(&iterated),
            ints(get(case, "after_deepcopy")),
            "{name}: after a copy"
        );
    }
}

/// Python's documents in a recording, decoded, update by update.
fn python_documents(recording: &str) -> Vec<Json> {
    let rec: Json = serde_json::from_str(recording).unwrap();
    arr(get(&rec, "ticks"))
        .iter()
        .map(|tick| decode(get(tick, "document")))
        .collect()
}

/// Every `repness_full.group_repness[g][i].group_id` the recording's
/// documents hold: (written as a float, written as an integer).
fn group_ids_written(recording: &str) -> (usize, usize) {
    let mut n = (0, 0);
    for doc in python_documents(recording) {
        let Json::Object(o) = &doc else {
            panic!("a document that is not an object")
        };
        let Some(full) = o.get("repness_full") else {
            continue;
        };
        let Json::Object(groups) = get(full, "group_repness") else {
            panic!("group_repness is not an object")
        };
        for (_, entries) in groups.entries() {
            for e in arr(entries) {
                match get(e, "group_id") {
                    Json::Float(_) => n.0 += 1,
                    Json::Int(_) => n.1 += 1,
                    v => panic!("a group_id that is not a number: {v:?}"),
                }
            }
        }
    }
    n
}

/// `repness_full`'s `group_id` is written `0.0` (a float) by the engine
/// when a participant with a vote is in no group and every group has a vote
/// on every voted comment, in ascending order: pandas makes the mapped
/// column float64 (`delphi/polismath/pca_kmeans_rep/repness.py` line 254)
/// and `reindex` returns the counts with that float level when nothing is
/// missing from them (line 323). The writer writes the same: each case's
/// every update equal by the rules, and where every float is equal in its
/// bits (but, at most, correlations within their dot product's rounding,
/// which the bytes compared carry as the engine's), the engine's bytes (the
/// first five: every update). Smallest input:
/// `float-group-id`, 16 participants and 17 disagree votes in one update,
/// the sixteenth participant in no group (nobody has reached the vote
/// threshold): Python writes `"group_id": 0.0`; before the writer
/// reproduced it, it wrote `0`.
#[test]
fn group_id_is_written_as_a_float_where_the_engine_writes_one() {
    for (name, csv, recording, every_update_byte_for_byte) in [
        (
            "float-group-id",
            input!("float-group-id.csv"),
            recording!("float-group-id"),
            true,
        ),
        (
            "alldisagree-1",
            input!("alldisagree-1.csv"),
            recording!("alldisagree-1"),
            true,
        ),
        (
            "alldisagree-22",
            input!("alldisagree-22.csv"),
            recording!("alldisagree-22"),
            true,
        ),
        (
            "allpass-11",
            input!("allpass-11.csv"),
            recording!("allpass-11"),
            true,
        ),
        (
            "zeromod-28",
            input!("zeromod-28.csv"),
            recording!("zeromod-28"),
            true,
        ),
        (
            "zerothen-10",
            input!("zerothen-10.csv"),
            recording!("zerothen-10"),
            false,
        ),
    ] {
        let (floats, _) = group_ids_written(recording);
        assert!(
            floats > 0,
            "{name}: Python writes no group_id as a float, so the case does not test it"
        );
        certify(name, csv, recording, &[]);
        if every_update_byte_for_byte {
            let r = run(name, csv, recording);
            assert_eq!(
                r.byte_equal, r.updates,
                "{name}: not every update is the engine's bytes (with the engine's correlations written where the crate's are within their rounding)"
            );
        }
    }
}

/// Everywhere else the engine writes `group_id` as an integer: on the
/// public fixtures' recordings no group_id is a float (and each of those
/// documents is held to Python's by the tests above).
#[test]
fn group_id_is_an_integer_on_the_public_fixtures_recordings() {
    for (name, recording) in [
        ("vw-10", recording!("vw-10")),
        ("vw-moderation-5", recording!("vw-moderation-5")),
        ("biodiversity-6", recording!("biodiversity-6")),
        ("battery-vw-single-cut", recording!("battery-vw-single-cut")),
        (
            "battery-vw-every-vote-56",
            recording!("battery-vw-every-vote-56"),
        ),
        ("one-base-cluster", recording!("one-base-cluster")),
        ("two-base-clusters", recording!("two-base-clusters")),
    ] {
        let (floats, ints) = group_ids_written(recording);
        assert_eq!(floats, 0, "{name}: a group_id written as a float");
        assert!(ints > 0, "{name}: no group_id at all");
    }
}

/// Two inputs the reader refuses by name, where the Python engine writes a
/// document. Both are kept refused:
///
/// - A vote of 2 (`refused-vote-not-a-choice`): the contracts' decoder
///   decodes the convention's agree, disagree and pass only, as every typed
///   reader of votes does (the server's vote convention throws on one by
///   default; the capture from the atoms refuses a stored one,
///   `AtomsError::Undecodable`). The engine
///   reads it by its sign (`Conversation.update_votes`: above 0 is agree),
///   so its document counts this 2 as an agree. Reproducing that would put a
///   sign rule outside the vote convention module, in a reader the math
///   worker does not use (its reader is the contracts'); it is a question
///   for the founder, not a fix.
/// - Participant 2147483648 (`refused-id-past-i32`): `Pid` is an `i32`,
///   as `votes.pid` and `participants.pid` are `INTEGER` in the schema, so
///   no stored row can carry it; the engine's ids are Python ints and its
///   document holds it.
///
/// Python's documents for both are recorded, and what they hold is pinned
/// here so the refusal is a known difference, not a silent one.
#[test]
fn a_vote_that_is_not_a_choice_and_an_id_past_i32_are_refused_by_name() {
    assert_eq!(
        try_export_votes(input!("refused-vote-not-a-choice.csv")).unwrap_err(),
        "vote 2 is not a choice"
    );
    assert_eq!(
        try_export_votes(input!("refused-id-past-i32.csv")).unwrap_err(),
        "pid 2147483648: number too large to fit in target type"
    );
    let parse = |s: &str| serde_json::from_str::<Json>(s).unwrap();
    for (name, csv, recording) in [
        (
            "refused-vote-not-a-choice",
            input!("refused-vote-not-a-choice.csv"),
            recording!("refused-vote-not-a-choice"),
        ),
        (
            "refused-id-past-i32",
            input!("refused-id-past-i32.csv"),
            recording!("refused-id-past-i32"),
        ),
    ] {
        let rec: Json = serde_json::from_str(recording).unwrap();
        assert_eq!(
            sha256_hex(csv.as_bytes()),
            text(get(&rec, "votes_csv_sha256")),
            "{name}: the CSV is the one the recording was made from"
        );
        let docs = python_documents(recording);
        assert_eq!(docs.len(), 1, "{name}: one update");
        let doc = &docs[0];
        match name {
            "refused-vote-not-a-choice" => {
                // The 2 is counted as an agree: two agrees on comment 0.
                assert_eq!(get(doc, "user-vote-counts"), &parse(r#"{"0": 2, "1": 1}"#));
                assert_eq!(
                    get(get(doc, "votes-base"), "0"),
                    &parse(r#"{"A": [2], "D": [0], "S": [2]}"#)
                );
            }
            _ => {
                assert_eq!(
                    get(doc, "user-vote-counts"),
                    &parse(r#"{"0": 2, "2147483648": 1}"#)
                );
                assert_eq!(get(doc, "in-conv"), &parse("[0, 2147483648]"));
            }
        }
    }
}
