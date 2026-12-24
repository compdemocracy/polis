//! The two companion documents (`src/companions.rs`) certified against the
//! Python engine's own writer functions, `derive_bidtopid` and
//! `derive_ptptstats` (`delphi/polismath/poller/math_writer.py`), on the
//! public fixtures and on generated inputs (`tests/fixtures/companions/`,
//! made by `tests/fixtures/tallies/make_tallies_witness.py` with
//! `--companions` and `--generated-companions`; see `PROVENANCE.txt`
//! there).
//!
//! For every update of every recording:
//!
//! 1. **Given Python's inputs** (its projections, base clusters, chosen
//!    groups and user vote counts): bidToPid equal, every member; ptptstats'
//!    columns in the engine's order, every `pid`, `gid` and `n-votes` equal
//!    and in Python's order; every float within
//!    `1e-6 + 1e-4 * max(|rust|, |python|)`, the number that differ in
//!    their bits printed.
//! 2. **From this crate's own geometry**: the raw fold of the vote prefix,
//!    the PCA warm from the previous update on the moderated matrix, this
//!    crate's projections, and the user vote counts from this crate's
//!    tallies (`tallies_of`), with Python's groups (the k-means is certified
//!    elsewhere): the rows of the projection are Python's; every discrete
//!    value of both documents equal; every float within the same tolerance.
//!
//! The generated recording reaches what no public conversation does: more
//! than eight groups (the Clojure hash-map order), a member with no
//! projection, a participant with no vote count, a group whose centre is the
//! global centre, empty inputs. Each case is compared the same way, and the
//! group order of the hash-map cases is compared with Python's own
//! `clojure_hash_map_key_order`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use polis_math_outputs::companions::{
    BidToPid, PTPTSTATS_KEYS, Ptptstats, bid_to_pid_of, ptptstats_of,
};
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::tallies_of;
use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, GroupCluster, Point, clojure_hash_map_key_order,
};
use polis_pca_kmeans::{Order, Pca, Pid, Tid, pca, project};
use serde_json::Value;
use support::fixtures::text;
use support::recorded::{Floats, arr, export_votes, int};

static VW_VOTES: LazyLock<&'static str> = LazyLock::new(|| text("vw/votes.csv"));
static BIODIVERSITY_VOTES: LazyLock<&'static str> =
    LazyLock::new(|| text("real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv"));
static GENERATED: LazyLock<&'static str> = LazyLock::new(|| text("companions/generated.json"));
static RECORDINGS: LazyLock<[(&'static str, &'static str, &'static str); 5]> =
    LazyLock::new(|| {
        [
            ("vw-10", *VW_VOTES, text("companions/vw-10.json")),
            (
                "vw-moderation-5",
                *VW_VOTES,
                text("companions/vw-moderation-5.json"),
            ),
            (
                "biodiversity-6",
                *BIODIVERSITY_VOTES,
                text("companions/biodiversity-6.json"),
            ),
            (
                "battery-vw-single-cut",
                *VW_VOTES,
                text("companions/battery-vw-single-cut.json"),
            ),
            (
                "battery-vw-every-vote-56",
                *VW_VOTES,
                text("companions/battery-vw-every-vote-56.json"),
            ),
        ]
    });
fn pid(v: &Value) -> Pid {
    Pid(i32::try_from(int(v)).unwrap())
}

fn pids(v: &Value) -> Vec<Pid> {
    arr(v).iter().map(pid).collect()
}

fn tids(v: &Value) -> Vec<Tid> {
    arr(v).iter().map(|t| Tid(int(t) as i32)).collect()
}

/// A recorded float: `{"f64": its 16 hex digits of bits, "dec": repr}`.
fn bits(v: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(v["f64"].as_str().unwrap(), 16).unwrap())
}

fn proj(v: &Value) -> Vec<(Pid, Point)> {
    arr(v)
        .iter()
        .map(|e| (pid(&e[0]), [bits(&e[1]), bits(&e[2])]))
        .collect()
}

fn clusters<N>(v: &Value, member: impl Fn(&Value) -> N) -> Vec<Cluster<N>> {
    arr(v)
        .iter()
        .map(|c| Cluster {
            id: int(&c["id"]),
            members: arr(&c["members"]).iter().map(&member).collect(),
            center: [0.0, 0.0],
        })
        .collect()
}

fn counts(v: &Value) -> Vec<(Pid, u64)> {
    arr(v)
        .iter()
        .map(|e| (pid(&e[0]), e[1].as_u64().unwrap()))
        .collect()
}

#[derive(Default)]
struct Found {
    integers: usize,
    differ: Vec<String>,
    centricness: Floats,
    coreness: Floats,
    extremeness: Floats,
    rows_with_votes: usize,
}

impl Found {
    fn check<T: PartialEq + std::fmt::Debug>(&mut self, at: &str, rust: &T, python: &T) {
        if rust != python {
            self.differ
                .push(format!("{at}:\n  rust   {rust:?}\n  python {python:?}"));
        }
    }

    fn bid_to_pid(&mut self, at: &str, rust: &BidToPid, python: &Value) {
        let python: Vec<Vec<Pid>> = arr(python).iter().map(pids).collect();
        self.integers += python.iter().map(Vec::len).sum::<usize>();
        self.check(&format!("{at} bidToPid"), &rust.0, &python);
    }

    fn ptptstats(&mut self, at: &str, rust: &Ptptstats, python: &Value) {
        let keys: Vec<String> = arr(&python["keys"])
            .iter()
            .map(|k| k.as_str().unwrap().to_owned())
            .collect();
        if rust.is_empty() {
            // The engine writes {} with no rows: no columns at all.
            self.check(&format!("{at} ptptstats: empty"), &keys, &vec![]);
            return;
        }
        let expected: Vec<String> = PTPTSTATS_KEYS.iter().map(|k| (*k).to_owned()).collect();
        self.check(&format!("{at} ptptstats: columns"), &keys, &expected);
        if keys != expected {
            return;
        }
        let their_pid = pids(&python["pid"]);
        let their_gid: Vec<i64> = arr(&python["gid"]).iter().map(int).collect();
        let their_votes: Vec<Option<u64>> =
            arr(&python["n-votes"]).iter().map(Value::as_u64).collect();
        self.integers += 3 * their_pid.len();
        self.rows_with_votes += their_votes.iter().filter(|v| v.is_some()).count();
        self.check(&format!("{at} ptptstats: pid"), &rust.pid, &their_pid);
        self.check(&format!("{at} ptptstats: gid"), &rust.gid, &their_gid);
        self.check(
            &format!("{at} ptptstats: n-votes"),
            &rust.n_votes,
            &their_votes,
        );
        for (name, mine, floats) in [
            ("centricness", &rust.centricness, &mut self.centricness),
            ("coreness", &rust.coreness, &mut self.coreness),
            ("extremeness", &rust.extremeness, &mut self.extremeness),
        ] {
            let theirs: Vec<f64> = arr(&python[name]).iter().map(bits).collect();
            if mine.len() != theirs.len() {
                self.differ.push(format!(
                    "{at} ptptstats: {name} has {} values, python {}",
                    mine.len(),
                    theirs.len()
                ));
                continue;
            }
            for (i, (r, p)) in mine.iter().zip(&theirs).enumerate() {
                // A value that is not finite is refused before any tolerance:
                // infinity minus a finite number is infinity, which the
                // relative bound (itself infinite) would let through.
                if !r.is_finite() || !p.is_finite() {
                    self.differ.push(format!(
                        "{at} ptptstats {name} row {i} (pid {}): not finite: rust {r:e}, python {p:e}",
                        their_pid[i].0
                    ));
                    continue;
                }
                floats.add(
                    *r,
                    *p,
                    &format!("{at} ptptstats {name} row {i} (pid {})", their_pid[i].0),
                );
            }
        }
    }

    fn report(&self, name: &str) {
        println!(
            "{name}: {} integers equal, {} rows with a vote count, {} discrete differences",
            self.integers,
            self.rows_with_votes,
            self.differ.len()
        );
        for (kind, f) in [
            ("centricness", &self.centricness),
            ("coreness", &self.coreness),
            ("extremeness", &self.extremeness),
        ] {
            println!(
                "{name}: {kind}: {} floats, {} differ in their bits, largest difference {:e} ({})",
                f.values, f.bits_differ, f.max_abs, f.max_at
            );
            for o in f.over.iter().take(10) {
                println!("{name}: OVER THE TOLERANCE {o}");
            }
        }
        for d in self.differ.iter().take(20) {
            println!("{name}: DIFFERENCE {d}");
        }
    }

    fn assert_certified(&self, name: &str) {
        self.report(name);
        assert!(self.integers > 0, "{name}: nothing was compared");
        assert!(
            self.differ.is_empty(),
            "{name}: {} discrete differences",
            self.differ.len()
        );
        let over =
            self.centricness.over.len() + self.coreness.over.len() + self.extremeness.over.len();
        assert_eq!(over, 0, "{name}: floats over the tolerance");
    }
}

fn recording(name: &str) -> (&'static str, Value) {
    let (_, csv, text) = RECORDINGS.iter().find(|r| r.0 == name).unwrap();
    (csv, serde_json::from_str(text).unwrap())
}

/// 1. Given Python's own inputs.
fn given_pythons_inputs(name: &str) -> Found {
    let (_, doc) = recording(name);
    let mut found = Found::default();
    for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let types: Vec<&str> = arr(&tick["user_vote_count_key_types"])
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        // Python looks the counts up by the members' pids: had its keys been
        // strings, every n-votes would be None.
        found.check(&format!("{at}: vote count keys"), &types, &vec!["int"]);
        let base: Vec<BaseCluster> = clusters(&tick["base_clusters"], pid);
        let groups: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
        found.bid_to_pid(&at, &bid_to_pid_of(&base), &tick["bidtopid"]);
        let stats = ptptstats_of(
            &proj(&tick["proj"]),
            &base,
            &groups,
            &counts(&tick["user_vote_counts"]),
        )
        .unwrap_or_else(|e| panic!("{at}: refused: {e}"));
        found.ptptstats(&at, &stats, &tick["ptptstats"]);
    }
    found
}

/// 2. From this crate's own fold, PCA, projections and tallies.
fn from_rusts_geometry(name: &str) -> Found {
    let (csv, doc) = recording(name);
    let votes = export_votes(csv);
    assert_eq!(
        votes.len() as i64,
        int(&doc["n_votes"]),
        "{name}: votes read"
    );
    let mut found = Found::default();
    let mut order = Order::default();
    let mut previous: Option<Pca> = None;
    for (t, tick) in arr(&doc["ticks"]).iter().enumerate() {
        let at = format!("{name} update {}", t + 1);
        let prefix = &votes[..int(&tick["n_votes_so_far"]) as usize];
        let raw = fold_raw(&order, prefix);
        found.check(
            &format!("{at}: raw rows"),
            &raw.matrix().rows().to_vec(),
            &pids(&tick["raw_rows"]),
        );
        let mod_out: BTreeSet<Tid> = tids(&tick["mod_out_effective"]).into_iter().collect();
        let matrix = raw.moderated(&mod_out);
        let start = previous.as_ref().map_or(&[][..], |p| &p.comps[..]);
        let this = pca(&matrix, start);
        let mine: Vec<(Pid, Point)> = matrix
            .rows()
            .iter()
            .copied()
            .zip(project(&matrix, &this))
            .collect();
        let theirs = proj(&tick["proj"]);
        found.check(
            &format!("{at}: projection rows"),
            &mine.iter().map(|p| p.0).collect::<Vec<_>>(),
            &theirs.iter().map(|p| p.0).collect::<Vec<_>>(),
        );
        let base: Vec<BaseCluster> = clusters(&tick["base_clusters"], pid);
        let groups: Vec<GroupCluster> = clusters(&tick["group_clusters"], int);
        let tallies = tallies_of(&raw, &base, &groups)
            .unwrap_or_else(|e| panic!("{at}: tallies refused: {e}"));
        found.check(
            &format!("{at}: user vote counts"),
            &tallies.user_vote_counts,
            &counts(&tick["user_vote_counts"]),
        );
        found.bid_to_pid(&at, &bid_to_pid_of(&base), &tick["bidtopid"]);
        let stats = ptptstats_of(&mine, &base, &groups, &tallies.user_vote_counts)
            .unwrap_or_else(|e| panic!("{at}: refused: {e}"));
        found.ptptstats(&at, &stats, &tick["ptptstats"]);
        order = raw.order().clone();
        previous = Some(this);
    }
    found
}

macro_rules! certified {
    ($given:ident, $own:ident, $name:literal) => {
        #[test]
        fn $given() {
            given_pythons_inputs($name).assert_certified(concat!($name, ", given python's inputs"));
        }

        #[test]
        fn $own() {
            from_rusts_geometry($name)
                .assert_certified(concat!($name, ", from rust's own geometry"));
        }
    };
}

certified!(
    vw_ten_updates_given_pythons_inputs,
    vw_ten_updates_from_rusts_geometry,
    "vw-10"
);
certified!(
    vw_moderation_given_pythons_inputs,
    vw_moderation_from_rusts_geometry,
    "vw-moderation-5"
);
certified!(
    biodiversity_given_pythons_inputs,
    biodiversity_from_rusts_geometry,
    "biodiversity-6"
);
certified!(
    battery_single_cut_given_pythons_inputs,
    battery_single_cut_from_rusts_geometry,
    "battery-vw-single-cut"
);
certified!(
    battery_every_vote_given_pythons_inputs,
    battery_every_vote_from_rusts_geometry,
    "battery-vw-every-vote-56"
);

/// The vote counts reach ptptstats in every recording (a lookup by the
/// wrong key type would make every n-votes none, and still compare equal).
#[test]
fn every_recorded_row_has_a_vote_count() {
    for (name, _, text) in *RECORDINGS {
        let doc: Value = serde_json::from_str(text).unwrap();
        let mut rows = 0;
        for tick in arr(&doc["ticks"]) {
            if let Some(v) = tick["ptptstats"].get("n-votes") {
                for n in arr(v) {
                    assert!(n.as_u64().is_some(), "{name}: a row with no vote count");
                    rows += 1;
                }
            }
        }
        assert!(rows > 0, "{name}: no rows");
    }
}

#[test]
fn generated_cases_match_python() {
    let doc: Value = serde_json::from_str(*GENERATED).unwrap();
    let mut found = Found::default();
    let mut hash_ordered = 0;
    for case in arr(&doc["cases"]) {
        let at = case["name"].as_str().unwrap();
        let base: Vec<BaseCluster> = clusters(&case["base_clusters"], pid);
        let groups: Vec<GroupCluster> = clusters(&case["group_clusters"], int);
        found.bid_to_pid(at, &bid_to_pid_of(&base), &case["bidtopid"]);
        let stats = ptptstats_of(
            &proj(&case["proj"]),
            &base,
            &groups,
            &counts(&case["user_vote_counts"]),
        )
        .unwrap_or_else(|e| panic!("{at}: refused: {e}"));
        found.ptptstats(at, &stats, &case["ptptstats"]);
        if let Some(order) = case["group_order"].as_array() {
            hash_ordered += 1;
            let ids: Vec<i64> = groups.iter().map(|g| g.id).collect();
            let python: Vec<i64> = order.iter().map(int).collect();
            found.check(
                &format!("{at}: hash-map order"),
                &clojure_hash_map_key_order(&ids),
                &python,
            );
            let mut visited: Vec<i64> = stats.gid.clone();
            visited.dedup();
            found.check(&format!("{at}: groups visited"), &visited, &python);
        }
    }
    assert_eq!(hash_ordered, 2, "the two cases with more than eight groups");
    found.assert_certified("generated");
}
