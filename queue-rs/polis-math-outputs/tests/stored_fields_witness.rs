//! The two stored fields this crate now writes, `vote_stats` and `proj`,
//! against the Python engine's own stored documents
//! (`tests/fixtures/document/`, made by `make_document_witness.py` there:
//! every update of every recording), each value by its bits.
//!
//! - **`vote_stats`** is [`polis_math_outputs::vote_stats`] of the matrix
//!   before moderation, folded from the same votes in the same carried
//!   order, or `{}` before the engine has computed it (no vote and no
//!   moderation applied). Integer counts and one division per entry: the
//!   written text is the engine's, byte for byte.
//! - **`participant_info`** is [`polis_math_outputs::participant_info`] of the
//!   moderated matrix with **the engine's own groups** (the document's
//!   `group_clusters`: each group's participants, in its order). Every count,
//!   group, key and order is equal, and every correlation is the engine's
//!   within the rounding of one dot product
//!   (`support::correlation_within_roundoff`, at most 1e-9), not by
//!   its bits. The engine computes the covariances as a matrix-vector product
//!   that NumPy hands to BLAS (`cblas_dgemv`), whose kernel fuses each
//!   multiply-add on the recording platform and is another on x86; this
//!   crate carries no port of a kernel and adds the same products in one
//!   written order, each rounded and then added. So a correlation can differ
//!   from the recorded one in its last bits, which is why this test, which
//!   once held every correlation to its bits with a ported kernel, holds it
//!   to that rounding and no wider (0.500 against 0.504 is a difference, as
//!   its own test shows), and prints how many differ in their bits and by
//!   how much. No other field is given the bound. The
//!   worked case: a correlation the engine stores as exactly 1.0 (a
//!   participant whose valid values are the group's means) is
//!   1.0000000000000002 from a sequential unfused dot product. The
//!   participants' means and standard deviations are still in NumPy's order
//!   for the engine's Fortran-ordered matrix.
//! - **`proj`** is [`polis_math_outputs::projection`] of the moderated
//!   matrix with **the engine's own PCA**: the centre and components read
//!   from the same stored document (the centre restored from the served axis,
//!   both put back from the comments' arrival order into the matrix's column
//!   order). The engine's projection step (`_sparse_projections`) is ordered
//!   arithmetic; its power step is a BLAS product, whose order is the BLAS
//!   kernel's. So the projection is compared with the PCA held fixed, and it
//!   is equal to the bit; a document written from this crate's own PCA holds
//!   `proj` within the geometry tolerance (`tests/document_witness.rs`), as
//!   it holds the rest of the PCA.
//!
//! Each comparison is of the text Python's `json.dumps` writes for the
//! value (`Json::to_python_json`): a float by its shortest repr, so two
//! floats write the same text only when they are the same bits (negative zero
//! included). Each test also shows the comparison failing on a value one bit
//! or one count away (for a correlation: one beyond the rounding). Those
//! comparisons write both sides with this crate's writer; the last test
//! compares the three fields' text with Python's own bytes (their SHA-256
//! and length, recorded from Python), `participant_info`'s with each
//! correlation that is the engine's within the rounding written as the
//! engine's.
//!
//! No vote is written; the votes are read from the public exports and the
//! generated conversations through the vote convention module
//! (`export_votes` decodes with the export's convention).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;

use polis_math_outputs::document::{Json, Object};
use polis_math_outputs::participant_info::{participant_info, to_json as participant_info_json};
use polis_math_outputs::projection::participant_projections;
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::vote_stats::vote_stats;
use polis_pca_kmeans::axis::restore_axis;
use polis_pca_kmeans::kmeans::Cluster;
use polis_pca_kmeans::{Order, Pca, Pid, Tid, VoteChoice};
use support::fixtures::text as fixture;
use support::recorded::export_votes;
use support::sha256::sha256_hex;

/// Every recording of `tests/fixtures/document/` with the votes it was made
/// from.
const CASES: [(&str, &str); 12] = [
    ("vw-10", "vw/votes.csv"),
    ("vw-moderation-5", "vw/votes.csv"),
    (
        "biodiversity-6",
        "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv",
    ),
    ("battery-vw-single-cut", "vw/votes.csv"),
    ("battery-vw-every-vote-56", "vw/votes.csv"),
    ("zero-votes", "degenerate/zero-votes.csv"),
    ("zero-votes-comments-moderated", "degenerate/zero-votes.csv"),
    (
        "zero-then-two-base-clusters",
        "degenerate/two-base-clusters.csv",
    ),
    ("one-participant", "degenerate/one-participant.csv"),
    ("one-comment", "degenerate/one-comment.csv"),
    ("one-base-cluster", "degenerate/one-base-cluster.csv"),
    ("two-base-clusters", "degenerate/two-base-clusters.csv"),
];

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

fn float(v: &Json) -> f64 {
    match v {
        Json::Float(f) => *f,
        _ => panic!("not a float: {v:?}"),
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

/// One recorded update, with what the comparison needs of it.
struct Update {
    at: String,
    python: Json,
    raw: polis_math_outputs::raw::RawMatrix,
    mod_out: BTreeSet<Tid>,
    applied: bool,
}

/// Every update of a recording: the matrices folded from the votes in the
/// carried order, and the moderation the engine holds (each set replaced only
/// by a poll that names some; applied from the first poll on).
fn updates(name: &str, csv: &str) -> Vec<Update> {
    let rec: Json = serde_json::from_str(fixture(&format!("document/{name}.json"))).unwrap();
    assert_eq!(
        sha256_hex(csv.as_bytes()),
        text(get(&rec, "votes_csv_sha256")),
        "{name}: the CSV is the one the recording was made from"
    );
    let votes = export_votes(csv);
    let mut order = Order::default();
    let mut mod_out = BTreeSet::new();
    let mut applied = false;
    let mut out = Vec::new();
    for tick in arr(get(&rec, "ticks")) {
        let u = int(get(tick, "tick"));
        let poll = get(tick, "poll");
        if !matches!(poll, Json::Null) {
            let polled = tids(get(poll, "mod_out_tids"));
            if !polled.is_empty() {
                mod_out = polled;
            }
            applied = true;
        }
        let prefix = &votes[..usize::try_from(int(get(tick, "n_votes_so_far"))).unwrap()];
        let raw = fold_raw(&order, prefix);
        if !prefix.is_empty() {
            order = raw.order().clone();
        }
        out.push(Update {
            at: format!("{name} update {u}"),
            python: decode(get(tick, "document")),
            raw,
            mod_out: mod_out.clone(),
            applied,
        });
    }
    out
}

fn python_text(v: &Json) -> String {
    v.to_python_json().expect("a stored value holds no NaN")
}

/// `vote_stats` as the writer writes it: the counts, or `{}` before the
/// engine has computed them.
fn rust_vote_stats(u: &Update) -> Json {
    if u.raw.matrix().n_rows() > 0 || u.applied {
        vote_stats(&u.raw).to_json()
    } else {
        Json::Object(Object::new())
    }
}

#[test]
fn vote_stats_equal_the_engine_s_in_every_recorded_update_to_the_bit() {
    let (mut updates_seen, mut ratios, mut empty) = (0, 0, 0);
    for (name, csv) in CASES {
        for u in updates(name, fixture(csv)) {
            let python = get(&u.python, "vote_stats");
            let rust = rust_vote_stats(&u);
            assert_eq!(
                python_text(&rust),
                python_text(python),
                "{}: vote_stats",
                u.at
            );
            if let Json::Object(o) = python {
                if o.is_empty() {
                    empty += 1;
                } else {
                    ratios += [
                        get(python, "comment_stats"),
                        get(python, "participant_stats"),
                    ]
                    .iter()
                    .map(|s| match s {
                        Json::Object(o) => o.len(),
                        _ => 0,
                    })
                    .sum::<usize>();
                }
            }
            updates_seen += 1;
        }
    }
    println!(
        "vote_stats: {updates_seen} updates equal byte for byte ({ratios} per-comment and per-participant entries, {empty} updates before the engine computed them)"
    );
    assert_eq!(updates_seen, 91);
    assert_eq!(empty, 1, "zero-then-two-base-clusters update 1 only");
}

/// The engine's `n_pass` is the number of cells with no vote, and on real
/// data that is not the number of passes: counting the passes instead fails
/// the comparison. (The oddity is reproduced, not corrected.)
#[test]
fn counting_the_passes_as_n_pass_would_differ_from_the_engine() {
    let u = updates("vw-10", fixture("vw/votes.csv")).remove(0);
    let python = get(&u.python, "vote_stats");
    let passes = u
        .raw
        .matrix()
        .values()
        .iter()
        .filter(|v| **v == VoteChoice::Pass.semantic_value())
        .count() as i64;
    let empty_cells = u
        .raw
        .matrix()
        .values()
        .iter()
        .filter(|v| v.is_nan())
        .count() as i64;
    let stored = int(get(python, "n_pass"));
    println!(
        "{}: n_pass {stored}; cells with no vote {empty_cells}; passes {passes}",
        u.at
    );
    assert_eq!(stored, empty_cells);
    assert_ne!(stored, passes);
    let mut wrong = vote_stats(&u.raw);
    wrong.n_pass = u64::try_from(passes).unwrap();
    assert_ne!(python_text(&wrong.to_json()), python_text(python));
}

/// The engine's own PCA for the update, in the matrix's column order on the
/// engine's axis: its stored centre restored (`restore_axis`, exact) and its
/// components, both put back from the order the document writes them in (the
/// comments' arrival order, `tids`; left as they are when that order does
/// not cover them, as the engine leaves them).
fn engine_pca(doc: &Json, cols: &[Tid]) -> Pca {
    let pca = get(doc, "pca");
    let center = arr(get(pca, "center"));
    let comps: Vec<&[Json]> = arr(get(pca, "comps")).iter().map(arr).collect();
    let written: Vec<Tid> = arr(get(doc, "tids"))
        .iter()
        .map(|t| Tid(i32::try_from(int(t)).unwrap()))
        .collect();
    let place: Vec<usize> = cols
        .iter()
        .filter_map(|c| written.iter().position(|t| t == c))
        .collect();
    let permuted = place.len() == center.len() && written.len() == center.len();
    let at = |j: usize| if permuted { place[j] } else { j };
    Pca {
        center: (0..center.len())
            .map(|j| restore_axis(float(&center[at(j)])))
            .collect(),
        comps: comps
            .iter()
            .map(|c| (0..c.len()).map(|j| float(&c[at(j)])).collect())
            .collect(),
    }
}

fn proj_json(points: &[(polis_pca_kmeans::Pid, [f64; 2])]) -> Json {
    let mut o = Object::new();
    for (p, xy) in points {
        o.set(
            &p.0.to_string(),
            Json::Array(vec![Json::Float(xy[0]), Json::Float(xy[1])]),
        );
    }
    Json::Object(o)
}

#[test]
fn proj_from_the_engine_s_own_pca_equals_its_stored_proj_to_the_bit() {
    let (mut updates_seen, mut points, mut none) = (0, 0, 0);
    let mut one_bit_away = None;
    for (name, csv) in CASES {
        for u in updates(name, fixture(csv)) {
            let Json::Object(doc) = &u.python else {
                panic!("{}: not an object", u.at)
            };
            let moderated = u.raw.moderated(&u.mod_out);
            if moderated.n_rows() == 0 {
                // No vote: the engine's recompute returned before its PCA,
                // and it writes no proj.
                assert!(doc.get("proj").is_none(), "{}: a proj with no vote", u.at);
                none += 1;
                continue;
            }
            let pca = engine_pca(&u.python, moderated.cols());
            let rust = participant_projections(&moderated, &pca);
            let python = get(&u.python, "proj");
            assert_eq!(
                python_text(&proj_json(&rust)),
                python_text(python),
                "{}: proj",
                u.at
            );
            points += rust.len();
            updates_seen += 1;
            if one_bit_away.is_none() && rust.iter().any(|(_, xy)| xy[0] != 0.0) {
                one_bit_away = Some((rust, python.clone()));
            }
        }
    }
    println!(
        "proj: {updates_seen} updates equal byte for byte ({points} participants' positions), {none} with no vote and no proj"
    );
    assert_eq!(updates_seen + none, 91);
    // One coordinate one bit away is a difference the comparison reports.
    let (mut rust, python) = one_bit_away.unwrap();
    let i = rust.iter().position(|(_, xy)| xy[0] != 0.0).unwrap();
    rust[i].1[0] = f64::from_bits(rust[i].1[0].to_bits() ^ 1);
    assert_ne!(python_text(&proj_json(&rust)), python_text(&python));
}

/// The engine's own groups from its document's `group_clusters` (members are
/// participants), as clusters: each group one base cluster of its members.
fn engine_groups(
    doc: &Json,
) -> (
    Vec<polis_pca_kmeans::kmeans::GroupCluster>,
    Vec<polis_pca_kmeans::kmeans::BaseCluster>,
) {
    let Json::Object(o) = doc else {
        panic!("not an object")
    };
    let Some(groups) = o.get("group_clusters") else {
        return (Vec::new(), Vec::new());
    };
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    for (i, g) in arr(groups).iter().enumerate() {
        let id = int(get(g, "id"));
        let base_id = i64::try_from(i).unwrap();
        bs.push(Cluster {
            id: base_id,
            members: arr(get(g, "members"))
                .iter()
                .map(|p| Pid(i32::try_from(int(p)).unwrap()))
                .collect(),
            center: [0.0, 0.0],
        });
        gs.push(Cluster {
            id,
            members: vec![base_id],
            center: [0.0, 0.0],
        });
    }
    (gs, bs)
}

/// Every part of the two values equal, each correlation within the rounding
/// of its one dot product (`support::correlation_within_roundoff`: the
/// engine's BLAS kernel fuses and orders the product by platform, the crate
/// adds it in one written order): (correlations compared, correlations equal
/// by bits, largest difference).
fn compare_info(at: &str, rust: &Json, python: &Json, seen: &mut (usize, usize, f64)) {
    match (rust, python) {
        (Json::Object(r), Json::Object(p)) => {
            let rk: Vec<&str> = r.keys().collect();
            let pk: Vec<&str> = p.keys().collect();
            assert_eq!(rk, pk, "{at}: keys");
            for ((k, rv), (_, pv)) in r.entries().iter().zip(p.entries()) {
                compare_info(&format!("{at}.{k}"), rv, pv, seen);
            }
        }
        (Json::Float(r), Json::Float(p)) => {
            assert!(
                at.contains(".group_correlations."),
                "{at}: a float outside the correlations"
            );
            seen.0 += 1;
            if r.to_bits() == p.to_bits() {
                seen.1 += 1;
            }
            let d = (r - p).abs();
            seen.2 = seen.2.max(d);
            assert!(
                support::correlation_within_roundoff(*r, *p),
                "{at}: rust {r:?} ({:#018x}), python {p:?} ({:#018x})",
                r.to_bits(),
                p.to_bits()
            );
        }
        (r, p) => assert_eq!(r, p, "{at}"),
    }
}

/// The first correlation of the first entry, changed by `change`.
fn change_first_correlation(info: &mut Json, change: impl Fn(f64) -> f64) {
    let Json::Object(o) = info else {
        panic!("not an object")
    };
    let (first, _) = o.entries()[0].clone();
    let Some(Json::Object(mut entry)) = o.get(&first).cloned() else {
        panic!("not an entry")
    };
    let Some(Json::Object(mut c)) = entry.get("group_correlations").cloned() else {
        panic!("no group_correlations")
    };
    let (gid, r) = c.entries()[0].clone();
    let Json::Float(r) = r else {
        panic!("not a float")
    };
    c.set(&gid, Json::Float(change(r)));
    entry.set("group_correlations", Json::Object(c));
    o.set(&first, Json::Object(entry));
}

#[test]
fn participant_info_from_the_engine_s_own_groups_equals_its_stored_participant_info() {
    let (mut updates_seen, mut absent) = (0, 0);
    let mut seen = (0_usize, 0_usize, 0.0_f64);
    let mut last = None;
    for (name, csv) in CASES {
        for u in updates(name, fixture(csv)) {
            let Json::Object(doc) = &u.python else {
                panic!("{}: not an object", u.at)
            };
            let moderated = u.raw.moderated(&u.mod_out);
            let (groups, bases) = engine_groups(&u.python);
            let rust = participant_info(&moderated, &groups, &bases)
                .map(|info| participant_info_json(&info))
                .filter(Json::truthy);
            match (rust, doc.get("participant_info")) {
                (None, None) => absent += 1,
                (Some(r), Some(p)) => {
                    compare_info(&format!("{} .participant_info", u.at), &r, p, &mut seen);
                    last = Some((r, p.clone()));
                    updates_seen += 1;
                }
                (r, p) => panic!("{}: rust {r:?}, python {p:?}", u.at),
            }
        }
    }
    println!(
        "participant_info: {updates_seen} updates equal (counts, groups, keys and order), {absent} with none; {} correlations, {} equal by their bits, largest difference {:e}",
        seen.0, seen.1, seen.2
    );
    assert_eq!(updates_seen + absent, 91);
    assert_eq!(seen.0, 6800, "the recordings' correlations");
    // The correlations are no longer held to their bits (the header says
    // why). One bit away is inside the rounding; 0.004 away is a difference
    // the comparison reports.
    let (rust, python) = last.clone().unwrap();
    let mut one_bit = rust.clone();
    change_first_correlation(&mut one_bit, |r| f64::from_bits(r.to_bits() ^ 1));
    compare_info("one bit away", &one_bit, &python, &mut (0, 0, 0.0));
    let mut beyond = rust.clone();
    change_first_correlation(&mut beyond, |r| r + 0.004);
    let caught = std::panic::catch_unwind(|| {
        compare_info("beyond the rounding", &beyond, &python, &mut (0, 0, 0.0));
    });
    assert!(caught.is_err());
    compare_info("unchanged", &rust, &python, &mut (0, 0, 0.0));
    // A count one away is a difference the comparison reports.
    let (mut rust, python) = last.unwrap();
    let Json::Object(o) = &mut rust else {
        panic!("not an object")
    };
    let (first, _) = o.entries()[0].clone();
    let Some(Json::Object(entry)) = o.get(&first).cloned() else {
        panic!("not an entry")
    };
    let mut entry = entry;
    let Some(Json::Int(n)) = entry.get("n_pass").cloned() else {
        panic!("no n_pass")
    };
    entry.set("n_pass", Json::Int(n + 1));
    o.set(&first, Json::Object(entry));
    let caught = std::panic::catch_unwind(|| {
        compare_info("one count away", &rust, &python, &mut (0, 0, 0.0));
    });
    assert!(caught.is_err());
}

/// The bound on a correlation is the rounding of one dot product and no
/// wider: 0.500 against 0.504 is a difference, in the comparison and in the
/// bound itself, and so is a correlation against a count or a missing one.
#[test]
fn a_correlation_of_0_500_against_0_504_is_a_difference() {
    let info = |r: f64| {
        let mut c = Object::new();
        c.set("0", Json::Float(r));
        let mut entry = Object::new();
        entry.set("n_votes", Json::Int(3));
        entry.set("group_correlations", Json::Object(c));
        let mut o = Object::new();
        o.set("7", Json::Object(entry));
        Json::Object(o)
    };
    assert!(!support::correlation_within_roundoff(0.500, 0.504));
    assert!(!support::correlation_within_roundoff(0.504, 0.500));
    let caught = std::panic::catch_unwind(|| {
        compare_info(
            "0.500 against 0.504",
            &info(0.500),
            &info(0.504),
            &mut (0, 0, 0.0),
        );
    });
    assert!(caught.is_err());
    // The rounding itself passes: the unfused sum's 1.0000000000000002
    // against the engine's 1.0, and a value against itself.
    compare_info(
        "rounding",
        &info(1.000_000_000_000_000_2),
        &info(1.0),
        &mut (0, 0, 0.0),
    );
    compare_info("same", &info(0.5), &info(0.5), &mut (0, 0, 0.0));
    // Just outside the bound, and not finite.
    assert!(support::correlation_within_roundoff(0.5, 0.5 + 9e-10));
    assert!(!support::correlation_within_roundoff(0.5, 0.5 + 2e-9));
    assert!(!support::correlation_within_roundoff(f64::NAN, f64::NAN));
    assert!(!support::correlation_within_roundoff(
        f64::INFINITY,
        f64::INFINITY
    ));
}

/// `rust` with every correlation that is the engine's within the rounding of
/// its dot product replaced by the engine's own value, and how many were not
/// the engine's bits. Anything else that differs is left as it is, for the
/// byte comparison to refuse; a correlation beyond the rounding fails here.
fn with_engine_correlations(at: &str, rust: &Json, engine: &Json) -> (Json, usize) {
    match (rust, engine) {
        (Json::Object(r), Json::Object(e)) => {
            let mut out = Object::new();
            let mut differ = 0;
            for (k, rv) in r.entries() {
                let v = match e.get(k) {
                    Some(ev) => {
                        let (v, d) = with_engine_correlations(&format!("{at}.{k}"), rv, ev);
                        differ += d;
                        v
                    }
                    None => rv.clone(),
                };
                out.set(k, v);
            }
            (Json::Object(out), differ)
        }
        (Json::Float(r), Json::Float(e)) if at.contains(".group_correlations.") => {
            assert!(
                support::correlation_within_roundoff(*r, *e),
                "{at}: rust {r:?}, python {e:?}: beyond the dot product's rounding"
            );
            (Json::Float(*e), usize::from(r.to_bits() != e.to_bits()))
        }
        (r, _) => (r.clone(), 0),
    }
}

/// The three fields' text against **Python's own bytes**: the SHA-256 and
/// length of `json.dumps` of each field of each recorded document, made by
/// Python from the recording (`tests/fixtures/python-bytes/field-bytes.json`).
/// The tests above write both sides with this crate's writer, so a float the
/// writer spelled otherwise than Python would be spelled the same otherwise on
/// both sides; this one has only Rust's text on one side.
#[test]
fn every_written_field_is_python_s_bytes_in_every_recorded_update() {
    let rec: Json = serde_json::from_str(fixture("python-bytes/field-bytes.json")).unwrap();
    let python = get(&rec, "updates");
    let mut seen = [0_usize; 3];
    let mut correlations_differ = 0_usize;
    let same = |at: &str, field: &str, rust: &Json| {
        let want = get(get(python, at), field);
        let written = python_text(rust);
        assert_eq!(
            written.len() as i64,
            int(get(want, "bytes")),
            "{at}: {field} length"
        );
        assert_eq!(
            sha256_hex(written.as_bytes()),
            text(get(want, "sha256")),
            "{at}: {field} bytes"
        );
    };
    for (name, csv) in CASES {
        for u in updates(name, fixture(csv)) {
            same(&u.at, "vote_stats", &rust_vote_stats(&u));
            seen[0] += 1;
            let moderated = u.raw.moderated(&u.mod_out);
            if moderated.n_rows() > 0 {
                let pca = engine_pca(&u.python, moderated.cols());
                same(
                    &u.at,
                    "proj",
                    &proj_json(&participant_projections(&moderated, &pca)),
                );
                seen[1] += 1;
            }
            let (groups, bases) = engine_groups(&u.python);
            if let Some(info) = participant_info(&moderated, &groups, &bases)
                .map(|info| participant_info_json(&info))
                .filter(Json::truthy)
            {
                // Python's bytes hold the engine's correlations to their
                // bits, and the crate's are the engine's only within the
                // rounding of one dot product (the header says why). So the
                // text compared is the crate's value with each correlation
                // that is the engine's within that rounding written as the
                // engine's: the counts, groups, keys, order and float
                // spelling are held to Python's bytes, the correlations to
                // the rounding.
                let Json::Object(doc) = &u.python else {
                    panic!("{}: not an object", u.at)
                };
                let engine = doc.get("participant_info").unwrap();
                let (as_engine, differ) = with_engine_correlations(&u.at, &info, engine);
                correlations_differ += differ;
                same(&u.at, "participant_info", &as_engine);
                seen[2] += 1;
            }
        }
    }
    println!(
        "Python's bytes: vote_stats in {} updates, proj in {}, participant_info in {} ({correlations_differ} correlations within the dot product's rounding and not the engine's bits, written as the engine's)",
        seen[0], seen[1], seen[2]
    );
    let Json::Object(all) = python else {
        panic!("not an object")
    };
    let recorded = |field: &str| {
        all.entries()
            .iter()
            .filter(|(_, fields)| matches!(fields, Json::Object(f) if f.get(field).is_some()))
            .count()
    };
    assert_eq!(
        seen,
        [
            recorded("vote_stats"),
            recorded("proj"),
            recorded("participant_info")
        ]
    );
    assert_eq!(seen, [91, 88, 88]);
}
