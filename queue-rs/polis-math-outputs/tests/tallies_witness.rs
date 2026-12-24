//! The tallies certified against the Python engine's own output on the
//! public fixtures (`tests/fixtures/tallies/`, made by
//! `tests/fixtures/tallies/make_tallies_witness.py`; see `PROVENANCE.txt`
//! there).
//!
//! For every update of every recording, given Python's base clusters and
//! chosen group clusters:
//!
//! 1. the raw fold of the vote prefix (from the previous update's order) must
//!    be Python's `raw_rating_mat`: the same rows, the same columns, and the
//!    FNV-1a 64 digest of every cell's bits equal (so the matrix the tallies
//!    count, and with it the vote sign, is Python's before anything else is
//!    compared); and its moderated matrix keeps the same rows and columns as
//!    Python's `rating_mat`;
//! 2. the groups unfolded must be Python's;
//! 3. every tally must equal Python's: the served group votes and the copy
//!    the comment priorities read (every group id in Python's order, every
//!    `n-members`, every comment's A, D and S), the group-informed consensus
//!    (`group-aware-consensus`) of every comment **equal as f64 bits**, every
//!    votes-base vector, and every user vote count in Python's order. No
//!    tolerance: every count is an integer and the consensus is one product
//!    computed in the engine's order, so a difference is a defect.
//!
//! The zero-vote conversation is compared with the engine's empty contract
//! (`delphi/scripts/schedules/pc-zerovote-01-empty.json`, the one statement
//! of it): all four fields are empty there and here.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use polis_math_outputs::raw::{RawMatrix, fold_raw};
use polis_math_outputs::tallies::{Ads, Tallies, tallies_of};
use polis_pca_kmeans::kmeans::{BaseCluster, Cluster, GroupCluster};
use polis_pca_kmeans::repness::unfold_groups;
use polis_pca_kmeans::{Order, Pid, Tid, Vote};
use serde_json::Value;
use support::fixtures::text;
use support::recorded::{arr, export_votes, int};
use support::sha256::sha256_hex;

/// The public vw export (agree = +1), decoded through the contracts' typed choice.
static VW_VOTES: LazyLock<&'static str> = LazyLock::new(|| text("vw/votes.csv"));
/// The public biodiversity export, as copied into `tests/fixtures/real-data/`.
static BIODIVERSITY_VOTES: LazyLock<&'static str> =
    LazyLock::new(|| text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
/// The engine's empty-output contract.
static EMPTY_CONTRACT: LazyLock<&'static str> =
    LazyLock::new(|| text("empty-contract/pc-zerovote-01-empty.json"));
#[derive(Clone, Copy)]
enum Source {
    Vw,
    Biodiversity,
}

static RECORDINGS: LazyLock<[(&'static str, Source, &'static str); 5]> = LazyLock::new(|| {
    [
        ("vw-10", Source::Vw, text("tallies/vw-10.json")),
        (
            "vw-moderation-5",
            Source::Vw,
            text("tallies/vw-moderation-5.json"),
        ),
        (
            "biodiversity-6",
            Source::Biodiversity,
            text("tallies/biodiversity-6.json"),
        ),
        (
            "battery-vw-single-cut",
            Source::Vw,
            text("tallies/battery-vw-single-cut.json"),
        ),
        (
            "battery-vw-every-vote-56",
            Source::Vw,
            text("tallies/battery-vw-every-vote-56.json"),
        ),
    ]
});
fn votes(source: Source) -> Vec<Vote> {
    export_votes(match source {
        Source::Vw => *VW_VOTES,
        Source::Biodiversity => *BIODIVERSITY_VOTES,
    })
}

fn tids(v: &Value) -> Vec<Tid> {
    arr(v).iter().map(|t| Tid(int(t) as i32)).collect()
}

fn pids(v: &Value) -> Vec<Pid> {
    arr(v).iter().map(|p| Pid(int(p) as i32)).collect()
}

fn count(v: &Value) -> u64 {
    v.as_u64()
        .expect("a recorded count is a non-negative integer")
}

/// FNV-1a 64 over every cell's bits, row-major, as little-endian u64s.
fn cells_fnv(raw: &RawMatrix) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for v in raw.matrix().values() {
        for byte in v.to_bits().to_le_bytes() {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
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

#[derive(Default)]
struct Found {
    floats: usize,
    integers: usize,
    differ: Vec<String>,
}

impl Found {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, rust: &T, python: &T) {
        if rust != python {
            self.differ
                .push(format!("{at}:\n  rust   {rust:?}\n  python {python:?}"));
        }
    }

    /// One copy of the group votes: Python's list
    /// `[[gid, n-members, [[tid, A, D, S], ...]], ...]` in its order.
    fn group_votes(
        &mut self,
        at: &str,
        rust: &std::collections::BTreeMap<i64, polis_math_outputs::tallies::GroupVotes>,
        python: &Value,
        cols: &[Tid],
    ) {
        let python = arr(python);
        let order: Vec<String> = python
            .iter()
            .map(|g| g[0].as_str().unwrap().to_owned())
            .collect();
        let mine: Vec<String> = rust.keys().map(|g| g.to_string()).collect();
        self.check(&format!("{at}: group order"), &mine, &order);
        for g in python {
            let gid: i64 = g[0].as_str().unwrap().parse().unwrap();
            let Some(votes) = rust.get(&gid) else {
                self.differ
                    .push(format!("{at}: group {gid} is not in rust's"));
                continue;
            };
            self.integers += 1;
            self.check(
                &format!("{at}: group {gid} n-members"),
                &(votes.n_members as u64),
                &count(&g[1]),
            );
            let entries = arr(&g[2]);
            // Python's comments are the matrix's columns, in column order.
            let their_cols: Vec<Tid> = entries.iter().map(|e| Tid(int(&e[0]) as i32)).collect();
            self.check(
                &format!("{at}: group {gid} comments"),
                &their_cols,
                &cols.to_vec(),
            );
            // Rust's whole key set, both ways, before any value: a comment
            // Rust holds and Python does not is a difference too.
            self.check(
                &format!("{at}: group {gid} comment count"),
                &votes.votes.len(),
                &entries.len(),
            );
            self.check(
                &format!("{at}: group {gid} comment set"),
                &votes.votes.keys().copied().collect::<BTreeSet<Tid>>(),
                &their_cols.iter().copied().collect::<BTreeSet<Tid>>(),
            );
            for e in entries {
                let tid = Tid(int(&e[0]) as i32);
                self.integers += 3;
                let python = Ads {
                    agree: count(&e[1]),
                    disagree: count(&e[2]),
                    seen: count(&e[3]),
                };
                self.check(
                    &format!("{at}: group {gid} comment {}", tid.0),
                    &votes.votes.get(&tid).copied(),
                    &Some(python),
                );
            }
        }
    }
}

fn compare(at: &str, found: &mut Found, t: &Tallies, tick: &Value, cols: &[Tid]) {
    found.group_votes(
        &format!("{at} group-votes"),
        &t.group_votes,
        &tick["group_votes"],
        cols,
    );
    found.group_votes(
        &format!("{at} priorities' group votes"),
        &t.priority_group_votes,
        &tick["group_votes_priorities"],
        cols,
    );

    // group-aware-consensus: the same comments, in Python's (column) order,
    // every value equal in its bits.
    let gac = arr(&tick["group_aware_consensus"]);
    let their: Vec<Tid> = gac.iter().map(|e| Tid(int(&e[0]) as i32)).collect();
    let expected_order: Vec<Tid> = cols
        .iter()
        .copied()
        .filter(|c| t.gac.contains_key(c))
        .collect();
    found.check(
        &format!("{at} group-aware-consensus: comments"),
        &expected_order,
        &their,
    );
    found.check(
        &format!("{at} group-aware-consensus: count"),
        &t.gac.len(),
        &gac.len(),
    );
    found.check(
        &format!("{at} group-aware-consensus: comment set"),
        &t.gac.keys().copied().collect::<BTreeSet<Tid>>(),
        &their.iter().copied().collect::<BTreeSet<Tid>>(),
    );
    for e in gac {
        let tid = Tid(int(&e[0]) as i32);
        let bits = u64::from_str_radix(e[1]["f64"].as_str().unwrap(), 16).unwrap();
        found.floats += 1;
        found.check(
            &format!(
                "{at} group-aware-consensus: comment {} ({})",
                tid.0, e[1]["dec"]
            ),
            &t.gac.get(&tid).map(|x| format!("{:016x}", x.to_bits())),
            &Some(format!("{bits:016x}")),
        );
    }

    // votes-base: the same comments in column order, every vector equal.
    let vb = arr(&tick["votes_base"]);
    let their: Vec<Tid> = vb.iter().map(|e| Tid(int(&e[0]) as i32)).collect();
    found.check(
        &format!("{at} votes-base: comments"),
        &their,
        &cols.to_vec(),
    );
    found.check(
        &format!("{at} votes-base: count"),
        &t.votes_base.len(),
        &vb.len(),
    );
    found.check(
        &format!("{at} votes-base: comment set"),
        &t.votes_base.keys().copied().collect::<BTreeSet<Tid>>(),
        &their.iter().copied().collect::<BTreeSet<Tid>>(),
    );
    for e in vb {
        let tid = Tid(int(&e[0]) as i32);
        let vec = |i: usize| arr(&e[i]).iter().map(count).collect::<Vec<u64>>();
        let python = (vec(1), vec(2), vec(3));
        found.integers += 3 * python.0.len();
        let mine = t
            .votes_base
            .get(&tid)
            .map(|b| (b.agree.clone(), b.disagree.clone(), b.seen.clone()));
        found.check(
            &format!("{at} votes-base: comment {}", tid.0),
            &mine,
            &Some(python),
        );
    }

    // user-vote-counts, in Python's order.
    let python: Vec<(Pid, u64)> = arr(&tick["user_vote_counts"])
        .iter()
        .map(|e| (Pid(int(&e[0]) as i32), count(&e[1])))
        .collect();
    found.integers += python.len();
    found.check(
        &format!("{at} user-vote-counts"),
        &t.user_vote_counts,
        &python,
    );
}

fn certify(name: &str) -> (Found, usize) {
    let (_, source, text) = RECORDINGS.iter().find(|r| r.0 == name).unwrap();
    let doc: Value = serde_json::from_str(text).unwrap();
    let csv = match source {
        Source::Vw => *VW_VOTES,
        Source::Biodiversity => *BIODIVERSITY_VOTES,
    };
    assert_eq!(
        sha256_hex(csv.as_bytes()),
        doc["votes_csv_sha256"].as_str().unwrap(),
        "{name}: the export is the one the recording was made from"
    );
    let votes = votes(*source);
    assert_eq!(
        votes.len() as i64,
        int(&doc["n_votes"]),
        "{name}: votes read"
    );
    let mut found = Found::default();
    let mut order = Order::default();
    let ticks = arr(&doc["ticks"]);
    for (t, tick) in ticks.iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];
        let raw = fold_raw(&order, prefix);

        // 1. The raw matrix is Python's, cell for cell.
        found.check(
            &format!("{at}: raw rows"),
            &raw.matrix().rows().to_vec(),
            &pids(&tick["raw"]["rows"]),
        );
        found.check(
            &format!("{at}: raw columns"),
            &raw.matrix().cols().to_vec(),
            &tids(&tick["raw"]["cols"]),
        );
        found.check(
            &format!("{at}: raw cells digest"),
            &cells_fnv(&raw),
            &tick["raw"]["cells_fnv"].as_u64().unwrap(),
        );
        let mod_out: BTreeSet<Tid> = tids(&tick["mod_out_effective"]).into_iter().collect();
        let moderated = raw.moderated(&mod_out);
        found.check(
            &format!("{at}: moderated rows"),
            &moderated.rows().to_vec(),
            &pids(&tick["rating_rows"]),
        );
        found.check(
            &format!("{at}: moderated columns"),
            &moderated.cols().to_vec(),
            &tids(&tick["rating_cols"]),
        );

        // 2. The groups, unfolded, are Python's.
        let base: Vec<BaseCluster> = parse_clusters(&tick["base_clusters"], |m| Pid(int(m) as i32));
        let groups: Vec<GroupCluster> = parse_clusters(&tick["group_clusters"], int);
        let unfolded: Vec<(i64, Vec<Pid>)> = unfold_groups(&groups, &base)
            .unwrap()
            .into_iter()
            .map(|g| (g.id, g.members))
            .collect();
        let python: Vec<(i64, Vec<Pid>)> = arr(&tick["groups_unfolded"])
            .iter()
            .map(|g| (int(&g["id"]), pids(&g["members"])))
            .collect();
        found.check(&format!("{at}: unfolded groups"), &unfolded, &python);

        // 3. The tallies.
        let tallies = tallies_of(&raw, &base, &groups)
            .unwrap_or_else(|e| panic!("{at}: the tallies were refused: {e}"));
        compare(&at, &mut found, &tallies, tick, raw.matrix().cols());

        order = raw.order().clone();
    }
    (found, ticks.len())
}

fn assert_certified(name: &str) {
    let (found, updates) = certify(name);
    println!(
        "{name}: {updates} updates, {} integers equal, {} consensus values equal in their bits, {} differences",
        found.integers,
        found.floats,
        found.differ.len()
    );
    for d in found.differ.iter().take(20) {
        println!("{name}: DIFFERENCE {d}");
    }
    assert!(found.integers > 0, "{name}: nothing was compared");
    assert!(
        found.differ.is_empty(),
        "{name}: {} differences from Python (the first 20 printed above)",
        found.differ.len()
    );
}

#[test]
fn vw_ten_updates_match_python() {
    assert_certified("vw-10");
}

#[test]
fn vw_with_moderation_matches_python() {
    assert_certified("vw-moderation-5");
}

#[test]
fn biodiversity_six_updates_match_python() {
    assert_certified("biodiversity-6");
}

#[test]
fn the_battery_single_cut_matches_python() {
    assert_certified("battery-vw-single-cut");
}

/// The early updates have one participant, one comment and one group.
#[test]
fn the_battery_every_vote_prefix_matches_python_from_one_vote() {
    assert_certified("battery-vw-every-vote-56");
}

/// The moderation recording exercises the raw matrix: a moderated-out
/// comment with votes, whose tallies count those votes.
#[test]
fn a_moderated_out_comment_is_tallied_as_voted_in_the_recording() {
    let (_, _, text) = RECORDINGS
        .iter()
        .find(|r| r.0 == "vw-moderation-5")
        .unwrap();
    let doc: Value = serde_json::from_str(text).unwrap();
    let tick = &arr(&doc["ticks"])[1];
    let mod_out = tids(&tick["mod_out_effective"]);
    assert!(!mod_out.is_empty(), "update 2 holds a moderated-out set");
    let seen_on_moderated: u64 = arr(&tick["group_votes"])
        .iter()
        .flat_map(|g| arr(&g[2]).iter())
        .filter(|e| mod_out.contains(&Tid(int(&e[0]) as i32)))
        .map(|e| count(&e[1]) + count(&e[2]))
        .sum();
    assert!(
        seen_on_moderated > 0,
        "the recording's moderated-out comments carry agree or disagree votes"
    );
}

/// The shared SHA-256 (`support/sha256.rs`), against the standard vectors.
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

#[test]
fn zero_votes_give_the_engines_empty_contract() {
    let contract: Value = serde_json::from_str(*EMPTY_CONTRACT).unwrap();
    let empty = &contract["empty_output"];
    let t = tallies_of(&fold_raw(&Order::default(), &[]), &[], &[]).unwrap();
    for (field, is_empty) in [
        ("group-votes", t.group_votes.is_empty()),
        ("group-aware-consensus", t.gac.is_empty()),
        ("votes-base", t.votes_base.is_empty()),
        ("user-vote-counts", t.user_vote_counts.is_empty()),
    ] {
        assert_eq!(
            empty[field],
            Value::Object(Default::default()),
            "{field} in the contract"
        );
        assert!(is_empty, "{field} is empty here");
    }
    assert!(t.priority_group_votes.is_empty());
}
