//! Representativeness and consensus certified against the Python engine's
//! own output on the public fixtures (`tests/fixtures/repness/`, made by
//! `tests/fixtures/recorded/make_recorded_witness.py --repness`; see
//! `PROVENANCE.txt` there).
//!
//! For every update of every recording, given Python's groups (its k-means
//! output, members as participant ids) and its moderated-out set:
//!
//! 1. the fold of the vote prefix (from the previous update's order) must be
//!    Python's matrix: the same rows, the same columns, the column order equal
//!    to the engine's `tid_arrival_order`, and the FNV-1a 64 digest of every
//!    cell's bits equal (so the fold, and with it the vote sign, is Python's
//!    before anything else is compared);
//! 2. `repness`, `consensus` and `repness_full` must equal Python's by value:
//!    the same keys at every path, every list in the same order, every integer
//!    and string equal, and **every float equal as f64 bits** (no tolerance:
//!    there is no floating-point sum in this step, so a difference is a
//!    defect, not noise);
//! 3. the consensus candidates (every qualifying row, its metric's bits, in
//!    row order) must be Python's, and nothing may have been printed (the
//!    engine's caught-error path never fired).
//!
//! Each recording's export is the one included here: its SHA-256 must equal
//! the recording's `votes_csv_sha256`.
//!
//! Not recorded, so not tested here: the two empty shapes, no groups at all
//! and groups with no clustered vote (no recording has an update of either
//! shape; they are covered by the unit tests in `src/repness/tests.rs` only).
//! Nor the public battery's vw uniform 8 cuts
//! with a restart after update 4. A faithful reload needs the full vote
//! history replayed, which the recorder does not do; that entry is covered
//! by the certification harness once `math-chain` emits these fields.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use polis_pca_kmeans::kmeans::{BaseCluster, Cluster, GroupCluster};
use polis_pca_kmeans::repness::{Group, Repness, consensus_stats, repness, unfold_groups};
use polis_pca_kmeans::votes::SOURCE_AGREE_EXPORT;
use polis_pca_kmeans::{Matrix, Order, Pid, Tid, Vote, fold};
use serde_json::Value;
use support::recorded::{arr, engine_moderated_out, export_votes, int};

/// The public vw export (agree = +1), decoded through the contracts' typed choice.
const VW_VOTES: &str = include_str!("fixtures/vw/votes.csv");
/// The public biodiversity export, read where the repository keeps it.
const BIODIVERSITY_VOTES: &str = include_str!(
    "../../../delphi/real_data/r4tykwac8thvzv35jrn53-biodiversity/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"
);

#[derive(Clone, Copy)]
enum Source {
    Vw,
    Biodiversity,
}

const RECORDINGS: [(&str, Source, &str); 8] = [
    (
        "vw-10",
        Source::Vw,
        include_str!("fixtures/repness/vw-10.json"),
    ),
    (
        "vw-moderation-5",
        Source::Vw,
        include_str!("fixtures/repness/vw-moderation-5.json"),
    ),
    (
        "biodiversity-6",
        Source::Biodiversity,
        include_str!("fixtures/repness/biodiversity-6.json"),
    ),
    (
        "battery-vw-uniform8",
        Source::Vw,
        include_str!("fixtures/repness/battery-vw-uniform8.json"),
    ),
    (
        "battery-vw-front-loaded6",
        Source::Vw,
        include_str!("fixtures/repness/battery-vw-front-loaded6.json"),
    ),
    (
        "battery-vw-single-cut",
        Source::Vw,
        include_str!("fixtures/repness/battery-vw-single-cut.json"),
    ),
    (
        "battery-vw-every-vote-56",
        Source::Vw,
        include_str!("fixtures/repness/battery-vw-every-vote-56.json"),
    ),
    (
        "battery-biodiversity-uniform8",
        Source::Biodiversity,
        include_str!("fixtures/repness/battery-biodiversity-uniform8.json"),
    ),
];

fn votes(source: Source) -> Vec<Vote> {
    export_votes(match source {
        Source::Vw => VW_VOTES,
        Source::Biodiversity => BIODIVERSITY_VOTES,
    })
}

fn recording(name: &str) -> (Source, Value) {
    let (_, source, text) = RECORDINGS.iter().find(|r| r.0 == name).unwrap();
    (*source, serde_json::from_str(text).unwrap())
}

fn tids(v: &Value) -> Vec<Tid> {
    arr(v).iter().map(|t| Tid(int(t) as i32)).collect()
}

fn pids(v: &Value) -> Vec<Pid> {
    arr(v).iter().map(|p| Pid(int(p) as i32)).collect()
}

/// FNV-1a 64 over every cell's bits, row-major, as little-endian u64s.
fn cells_fnv(m: &Matrix) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in m.values() {
        for byte in v.to_bits().to_le_bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// A recorded float: `{"f64": "<16 hex digits>", "dec": "<repr>"}`.
fn recorded_bits(v: &Value) -> Option<u64> {
    let o = v.as_object()?;
    if o.len() != 2 || !o.contains_key("dec") {
        return None;
    }
    u64::from_str_radix(o.get("f64")?.as_str()?, 16).ok()
}

#[derive(Default)]
struct Tally {
    floats: usize,
    discrete: usize,
    differ: Vec<String>,
}

impl Tally {
    fn diff(&mut self, at: &str, rust: impl std::fmt::Debug, python: impl std::fmt::Debug) {
        self.differ
            .push(format!("{at}:\n  rust   {rust:?}\n  python {python:?}"));
    }

    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, rust: &T, python: &T) {
        self.discrete += 1;
        if rust != python {
            self.diff(at, rust, python);
        }
    }

    /// Rust's value against Python's recorded one: same keys, same list
    /// order, equal integers and strings, floats equal as bits.
    fn walk(&mut self, at: &str, rust: &Value, python: &Value) {
        if let Some(bits) = recorded_bits(python) {
            self.floats += 1;
            match rust.as_f64() {
                Some(r) if rust.is_f64() && r.to_bits() == bits => {}
                _ => self.diff(at, rust, format!("{:#018x} ({})", bits, python["dec"])),
            }
            return;
        }
        match (rust, python) {
            (Value::Object(r), Value::Object(p)) => {
                let rk: Vec<&String> = r.keys().collect();
                let mut pk: Vec<&String> = p.keys().collect();
                pk.sort();
                if rk != pk {
                    self.diff(&format!("{at} keys"), rk, pk);
                    return;
                }
                for (k, rv) in r {
                    self.walk(&format!("{at}/{k}"), rv, &p[k]);
                }
            }
            (Value::Array(r), Value::Array(p)) => {
                if r.len() != p.len() {
                    self.diff(&format!("{at} length"), r.len(), p.len());
                    return;
                }
                for (i, (rv, pv)) in r.iter().zip(p).enumerate() {
                    self.walk(&format!("{at}/{i}"), rv, pv);
                }
            }
            _ => {
                self.discrete += 1;
                let same = match (rust.as_i64(), python.as_i64()) {
                    (Some(a), Some(b)) => a == b && !rust.is_f64() && !python.is_f64(),
                    _ => rust == python,
                };
                if !same {
                    self.diff(at, rust, python);
                }
            }
        }
    }
}

fn parse_clusters<N>(v: &Value, member: impl Fn(&Value) -> N) -> Vec<Cluster<N>> {
    arr(v)
        .iter()
        .map(|c| Cluster {
            id: int(&c["id"]),
            members: arr(&c["members"]).iter().map(&member).collect(),
            center: [0.0, 0.0],
        })
        .collect()
}

/// Runs every update of one recording; returns what it found, and, per
/// update, the Rust matrix, result and moderated-out set for further checks.
fn certify(name: &str) -> (Tally, Vec<(Matrix, Repness, BTreeSet<Tid>)>) {
    let (source, doc) = recording(name);
    let votes = votes(source);
    assert_eq!(
        votes.len() as i64,
        int(&doc["n_votes"]),
        "{name}: votes read"
    );
    let mut tally = Tally::default();
    let mut order = Order::default();
    let mut updates = Vec::new();
    for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let rep = &tick["repness"];
        let mod_out: BTreeSet<Tid> = tids(&rep["mod_out"]).into_iter().collect();
        tally.check(
            &format!("{at}: moderated-out set"),
            &mod_out,
            &engine_moderated_out(tick),
        );
        let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];
        let matrix = fold(&order, prefix, &mod_out);

        // 1. The matrix is Python's, cell for cell.
        tally.check(
            &format!("{at}: rows"),
            &matrix.rows().to_vec(),
            &pids(&rep["matrix"]["rows"]),
        );
        tally.check(
            &format!("{at}: columns"),
            &matrix.cols().to_vec(),
            &tids(&rep["matrix"]["cols"]),
        );
        tally.check(
            &format!("{at}: tid_arrival_order"),
            &matrix.cols().to_vec(),
            &tids(&rep["tid_arrival_order"]),
        );
        tally.check(
            &format!("{at}: cells digest"),
            &cells_fnv(&matrix),
            &rep["matrix"]["cells_fnv"].as_u64().unwrap(),
        );

        // The groups: Python's, and the unfold of its clusters gives them.
        let groups: Vec<Group> = arr(&rep["groups_unfolded"])
            .iter()
            .map(|g| Group {
                id: int(&g["id"]),
                members: pids(&g["members"]),
            })
            .collect();
        let base: Vec<BaseCluster> = parse_clusters(&tick["base_clusters"], |m| Pid(int(m) as i32));
        let chosen: Vec<GroupCluster> = parse_clusters(&tick["group_clusters"], int);
        tally.check(
            &format!("{at}: unfolded groups"),
            &unfold_groups(&chosen, &base).unwrap(),
            &groups,
        );

        // 2. Every output, by value, floats by their bits.
        let out = repness(&matrix, &groups, &mod_out)
            .unwrap_or_else(|e| panic!("{at}: the function failed: {e}"));
        let mine = out.to_document();
        let served = &rep["served"];
        for field in ["repness", "consensus", "repness_full"] {
            tally.walk(&format!("{at} {field}"), &mine[field], &served[field]);
        }
        let order_of_groups: Vec<String> = out
            .group_repness
            .iter()
            .map(|(g, _)| g.to_string())
            .collect();
        let python_order: Vec<String> = arr(&rep["group_order"])
            .iter()
            .map(|g| g.as_str().unwrap().to_owned())
            .collect();
        tally.check(
            &format!("{at}: group order"),
            &order_of_groups,
            &python_order,
        );
        // Consensus is evaluated when the per-comment statistics exist: not on
        // the no-groups shape (no comment_repness) nor on the groups-with-no-
        // clustered-vote shape (comment_repness empty).
        let evaluated = rep["consensus_evaluated"].as_bool().unwrap();
        tally.check(
            &format!("{at}: consensus evaluated"),
            &out.comment_repness.as_ref().is_some_and(|c| !c.is_empty()),
            &evaluated,
        );

        // 3. The consensus candidates, and nothing printed.
        let stats = consensus_stats(&matrix, &mod_out).unwrap();
        for (side, idx) in [("agree", 0usize), ("disagree", 1)] {
            let cand = &rep["consensus_candidates"][side];
            if cand.is_null() {
                tally.check(
                    &format!("{at}: {side} candidates"),
                    &stats.is_empty(),
                    &true,
                );
                continue;
            }
            let rust_rows: Vec<(i32, u64)> = stats
                .iter()
                .filter_map(|s| {
                    let (p, z) = if idx == 0 {
                        (s.pa, s.pat)
                    } else {
                        (s.pd, s.pdt)
                    };
                    (p > 0.5 && z > polis_pca_kmeans::repness::Z_90)
                        .then_some((s.tid.0, (p * z).to_bits()))
                })
                .collect();
            let python_rows: Vec<(i32, u64)> = arr(&cand["rows"])
                .iter()
                .map(|r| (int(&r[0]) as i32, recorded_bits(&r[1]).unwrap()))
                .collect();
            tally.check(
                &format!("{at}: {side} candidates"),
                &rust_rows,
                &python_rows,
            );
            tally.check(
                &format!("{at}: {side} Python's list is the rule"),
                &cand["served_matches_rule"].as_bool(),
                &evaluated.then_some(true),
            );
        }
        tally.check(&format!("{at}: printed"), &arr(&rep["printed"]).len(), &0);

        order = matrix.order().clone();
        updates.push((matrix, out, mod_out));
    }
    (tally, updates)
}

fn assert_certified(name: &str) {
    let (tally, updates) = certify(name);
    println!(
        "{name}: {} updates, {} floats equal in their bits, {} discrete values, {} differences",
        updates.len(),
        tally.floats,
        tally.discrete,
        tally.differ.len()
    );
    for d in tally.differ.iter().take(20) {
        println!("{name}: DIFFERENCE {d}");
    }
    assert!(tally.floats > 0, "{name}: no float was compared");
    assert!(
        tally.differ.is_empty(),
        "{name}: {} differences from Python (the first 20 printed above)",
        tally.differ.len()
    );
}

#[test]
fn vw_ten_updates_match_python_bit_for_bit() {
    assert_certified("vw-10");
}

#[test]
fn vw_with_moderation_matches_python_bit_for_bit() {
    assert_certified("vw-moderation-5");
}

#[test]
fn biodiversity_six_updates_match_python_bit_for_bit() {
    assert_certified("biodiversity-6");
}

#[test]
fn battery_vw_uniform8_matches_python_bit_for_bit() {
    assert_certified("battery-vw-uniform8");
}

#[test]
fn battery_vw_front_loaded6_matches_python_bit_for_bit() {
    assert_certified("battery-vw-front-loaded6");
}

#[test]
fn battery_vw_single_cut_matches_python_bit_for_bit() {
    assert_certified("battery-vw-single-cut");
}

#[test]
fn battery_vw_every_vote_56_matches_python_bit_for_bit() {
    assert_certified("battery-vw-every-vote-56");
}

#[test]
fn battery_biodiversity_uniform8_matches_python_bit_for_bit() {
    assert_certified("battery-biodiversity-uniform8");
}

/// The two shapes of an exact consensus tie, from public data: updates 2 to
/// 5 of the every-vote prefix have five or fewer qualifying agree rows, all
/// exactly tied, in an arrival order that is not tid order; from update 6
/// there are more than five and the tie straddles the cap. The order Rust
/// keeps (descending, exact ties in row order, the first five) must be
/// Python's in both.
#[test]
fn consensus_ties_of_both_shapes_keep_pythons_order() {
    let (_, doc) = recording("battery-vw-every-vote-56");
    let ticks = arr(&doc["ticks"]);
    let (tally, updates) = certify("battery-vw-every-vote-56");
    assert!(tally.differ.is_empty(), "{:?}", tally.differ.first());
    let mut five_or_fewer = 0;
    let mut straddling = 0;
    for (t, ((_, out, _), tick)) in updates.iter().zip(ticks).enumerate() {
        let cand = &tick["repness"]["consensus_candidates"]["agree"];
        if cand.is_null() {
            continue;
        }
        let ties = arr(&cand["ties"]);
        let kept: Vec<i32> = out.consensus.agree.iter().map(|e| e.tid.0).collect();
        let by_rule: Vec<i32> = arr(&cand["kept_by_rule"])
            .iter()
            .map(|x| int(x) as i32)
            .collect();
        assert_eq!(kept, by_rule, "update {}", t + 1);
        if cand["shape"] == "five-or-fewer" && !ties.is_empty() {
            five_or_fewer += 1;
        }
        if ties.iter().any(|x| x["straddles_cap"] == true) {
            straddling += 1;
        }
    }
    let early: Vec<i32> = updates[4]
        .1
        .consensus
        .agree
        .iter()
        .map(|e| e.tid.0)
        .collect();
    assert_eq!(
        early,
        vec![24, 19, 47, 57, 27],
        "update 5: row order, not tid order"
    );
    println!(
        "every-vote prefix: {five_or_fewer} updates with a tie among five or fewer, {straddling} with a tie straddling the cap"
    );
    assert!(five_or_fewer >= 4);
    assert!(straddling >= 1);
}

/// A recording's export as written: (timestamp, voter, comment, the raw
/// `vote` cell), in time order (stable, as `export_votes` orders them). No
/// decoding: the sign self-check reads the cell as the export wrote it.
fn raw_export(source: Source) -> Vec<(i64, Pid, Tid, i32)> {
    let csv = match source {
        Source::Vw => VW_VOTES,
        Source::Biodiversity => BIODIVERSITY_VOTES,
    };
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, cell) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut rows: Vec<(i64, Pid, Tid, i32)> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            (
                cells[time].parse().unwrap(),
                Pid(cells[pid].parse().unwrap()),
                Tid(cells[tid].parse().unwrap()),
                cells[cell].parse().unwrap(),
            )
        })
        .collect();
    rows.sort_by_key(|r| r.0);
    rows
}

/// SHA-256 (FIPS 180-4), written out so the test needs no new dependency;
/// checked against the standard vectors in `sha256_is_sha256`.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for block in msg.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for (k, wi) in K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k)
                .wrapping_add(*wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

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
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

/// Each recording was made from the export this test includes: the SHA-256
/// of the included CSV equals the recording's `votes_csv_sha256`.
#[test]
fn the_included_exports_are_the_recorded_ones() {
    for (name, source, text) in RECORDINGS {
        let doc: Value = serde_json::from_str(text).unwrap();
        let csv = match source {
            Source::Vw => VW_VOTES,
            Source::Biodiversity => BIODIVERSITY_VOTES,
        };
        assert_eq!(
            sha256_hex(csv.as_bytes()),
            doc["votes_csv_sha256"].as_str().unwrap(),
            "{name}: the included export is not the one recorded"
        );
    }
}

/// The sign self-check: at every update of vw, vw with moderation and
/// biodiversity, the comment with the most agrees among those not moderated
/// out, counted from the export's raw `vote` column against the export's
/// declared agree value (`SOURCE_AGREE_EXPORT`, parsed; nothing decoded, so
/// the expectation shares nothing with the fold's input path), must have the
/// same agrees AND disagrees in Rust's consensus statistics. A flip in the
/// decoder or the fold swaps the two.
#[test]
fn sign_self_check_the_most_agreed_comment_reads_as_agreed() {
    let agree: i32 = SOURCE_AGREE_EXPORT.parse().unwrap();
    for name in ["vw-10", "vw-moderation-5", "biodiversity-6"] {
        let (source, doc) = recording(name);
        let rows = raw_export(source);
        let (_, updates) = certify(name);
        for (t, ((matrix, _, mod_out), tick)) in updates.iter().zip(arr(&doc["ticks"])).enumerate()
        {
            let prefix = &rows[..int(&tick["n_votes_so_far"]) as usize];
            // The last raw cell of each participant on each comment (rows are
            // in time order; a later one at the same time wins).
            let mut last: BTreeMap<(Pid, Tid), i32> = BTreeMap::new();
            for (_, pid, tid, cell) in prefix {
                last.insert((*pid, *tid), *cell);
            }
            let mut counts: BTreeMap<Tid, (u64, u64)> = BTreeMap::new();
            for ((_, tid), cell) in &last {
                let c = counts.entry(*tid).or_default();
                if *cell == agree {
                    c.0 += 1;
                } else if *cell != 0 {
                    assert_eq!(cell.abs(), agree.abs(), "{name}: a cell that is not a vote");
                    c.1 += 1;
                }
            }
            let (tid, (agrees, disagrees)) = counts
                .iter()
                .filter(|(tid, _)| !mod_out.contains(tid))
                .max_by_key(|(tid, c)| (c.0, std::cmp::Reverse(**tid)))
                .map(|(t, c)| (*t, *c))
                .unwrap();
            assert!(
                agrees > disagrees,
                "{name} update {}: the check would not see a flip",
                t + 1
            );
            let stats = consensus_stats(matrix, mod_out).unwrap();
            let s = stats.iter().find(|s| s.tid == tid).unwrap();
            assert_eq!(
                (s.na, s.nd),
                (agrees, disagrees),
                "{name} update {}: comment {} reads flipped or miscounted; stop (vote sign)",
                t + 1,
                tid.0
            );
        }
    }
}
