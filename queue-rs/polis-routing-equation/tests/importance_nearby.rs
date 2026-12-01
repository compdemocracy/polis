//! `importance-nearby/1`: the term's arithmetic against two independent
//! computations (the fixtures' Python generator and a plain reference
//! written below), the review's worked tables, the one-click lift, the
//! dilution, the two tiers, the group-informed combination, a comment with no
//! vector, determinism and input order, the bounds over a wide generated
//! range, the three forms that have no default (each at two settings on one
//! input), and that a neutral outcome leaves the weights it read unchanged.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use polis_routing_equation::importance_nearby::{
    Marker, ModeratedMarks, NearbyCombine, NearbyForm, NearbyInputs, NearbyLimits, NearbyMarks,
    NearbyOutcome, NearbyParams, NearbyRefusal, NeighbourLists, Neutral, UsualRates,
    nearby_multipliers,
};
use polis_routing_equation::{
    Candidates, CommentId, CorrectedWeights, Counts, CurrentGroupFrame, Extremity, ExtremityFrame,
    FloorParams, GroupId, MetaComments, Unit, symmetric_gic_2, symmetric_gic_floor_2,
};
use std::collections::{BTreeMap, BTreeSet};
use support::src;

/// The rank kernel at k = 10 (exp(-rank / 10), rank 1..10) as float4 bits.
const RANK_K10_BITS: [u32; 10] = [
    0x3f67a36d, 0x3f519857, 0x3f3da643, 0x3f2b9a18, 0x3f1b4598, 0x3f0c7eeb, 0x3efe406e, 0x3ee60e72,
    0x3ed029e6, 0x3ebc5ab2,
];
fn rank(r: usize) -> f32 {
    f32::from_bits(RANK_K10_BITS[r - 1])
}

const LIMITS: NearbyLimits = NearbyLimits {
    max_markers: 1 << 20,
    max_marks: 1 << 22,
    max_nodes: 1 << 20,
    max_k: 64,
};

/// The contract's suggested values, used here only as test inputs.
fn params() -> NearbyParams {
    NearbyParams {
        combine: NearbyCombine::Geomean,
        form: NearbyForm::Rate,
        votes_per_mark: 20,
        own_scale: 0.5,
        prior_strength: 20.0,
        excess_scale: 1.0,
        count_scale: 3.0,
        bump: 0.15,
        lift: 0.6,
        strength: 1.0,
        min_groups: 2,
        max_groups: 8,
        moderated: ModeratedMarks::Spread,
    }
}

/// Neighbour lists in plain terms: (ids, rows of (target index, edge weight)).
type Lists = (Vec<u32>, Vec<Vec<(u32, f32)>>);

/// One constructed conversation, in plain terms.
#[derive(Clone, Debug)]
struct Case {
    params: NearbyParams,
    /// (group, members)
    groups: Vec<(u32, u32)>,
    /// (group, comment, [agreed, disagreed, passed] counts)
    cells: Vec<(u32, u32, [u32; 3])>,
    /// (group, votes cast, marks used, comments marked)
    markers: Vec<(Option<u32>, u32, u32, Vec<u32>)>,
    /// (ids, rows of (target index, edge weight))
    lists: Option<Lists>,
    moderated: Vec<u32>,
}

struct Built {
    weights: CorrectedWeights,
    groups: CurrentGroupFrame,
    marks: NearbyMarks,
    lists: Option<NeighbourLists>,
    moderated: Vec<CommentId>,
}

fn build(case: &Case) -> Built {
    let groups = CurrentGroupFrame::new(
        src("math"),
        case.groups.iter().map(|(g, n)| (GroupId::new(*g), *n)),
        case.cells.iter().map(|(g, c, [a, d, p])| {
            (
                GroupId::new(*g),
                CommentId::new(*c),
                Counts::new(*a, *d, *p),
            )
        }),
        None,
    )
    .unwrap();
    let comments: BTreeSet<u32> = case.cells.iter().map(|c| c.1).collect();
    let e = ExtremityFrame::new(
        src("math"),
        comments
            .iter()
            .map(|c| (CommentId::new(*c), Extremity::new(0.5).unwrap())),
    )
    .unwrap();
    let weights = symmetric_gic_2(
        FloorParams::default().base(),
        &groups,
        &e,
        &MetaComments::none(),
    )
    .unwrap();
    let marks = marks_of(&case.markers).unwrap();
    let lists = case
        .lists
        .as_ref()
        .map(|(ids, rows)| lists_of(ids, rows).unwrap());
    Built {
        weights,
        groups,
        marks,
        lists,
        moderated: case.moderated.iter().map(|c| CommentId::new(*c)).collect(),
    }
}

fn marks_of(markers: &[(Option<u32>, u32, u32, Vec<u32>)]) -> Result<NearbyMarks, NearbyRefusal> {
    let mut rows = Vec::new();
    let mut flat = Vec::new();
    for (g, v, u, list) in markers {
        rows.push(Marker {
            group: g.map(GroupId::new),
            votes_cast: *v,
            marks_used: *u,
            first: flat.len() as u32,
            len: list.len() as u32,
        });
        flat.extend(list.iter().map(|c| CommentId::new(*c)));
    }
    NearbyMarks::new(rows, flat, LIMITS)
}

fn lists_of(ids: &[u32], rows: &[Vec<(u32, f32)>]) -> Result<NeighbourLists, NearbyRefusal> {
    let mut offsets = vec![0u32];
    let mut targets = Vec::new();
    let mut weights = Vec::new();
    for row in rows {
        for (t, k) in row {
            targets.push(*t);
            weights.push(*k);
        }
        offsets.push(targets.len() as u32);
    }
    NeighbourLists::new(
        ids.iter().map(|c| CommentId::new(*c)).collect(),
        offsets,
        targets,
        weights,
        LIMITS,
    )
}

fn run(case: &Case) -> Result<NearbyOutcome, NearbyRefusal> {
    let b = build(case);
    nearby_multipliers(
        &b.weights,
        &case.params,
        &NearbyInputs {
            groups: &b.groups,
            marks: &b.marks,
            neighbours: b.lists.as_ref(),
            moderated_out: &b.moderated,
            usual_rates: UsualRates::FromMarks,
        },
    )
}

fn lifted(case: &Case) -> BTreeMap<u32, f64> {
    match run(case).unwrap() {
        NearbyOutcome::Lifted(v) => v.into_iter().map(|(c, m)| (c.get(), m)).collect(),
        NearbyOutcome::Neutral(n) => panic!("neutral: {n:?}"),
    }
}

/// The plain reference: the specification's formulas, written again with
/// ordered maps and direct loops, markers in the order given. It shares no
/// code with the library. Err names the neutral reason.
fn reference(case: &Case, scored: &[u32]) -> Result<BTreeMap<u32, f64>, Neutral> {
    let p = &case.params;
    let groups: Vec<u32> = case
        .groups
        .iter()
        .map(|g| g.0)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let g_n = groups.len();
    if p.strength == 0.0 || p.bump + p.lift == 0.0 {
        return Err(Neutral::StrengthZero);
    }
    if (g_n as u32) < p.min_groups {
        return Err(Neutral::TooFewGroups);
    }
    if g_n as u32 > p.max_groups {
        return Err(Neutral::TooManyGroups);
    }
    let mut a_map: BTreeMap<(u32, u32), f64> = BTreeMap::new();
    for (g, v, u, list) in &case.markers {
        let Some(g) = g else { continue };
        let need = u64::from(p.votes_per_mark) * u64::from(*u);
        let a = if u64::from(*v) >= need {
            1.0
        } else {
            f64::from(*v) / need as f64
        };
        for c in list {
            *a_map.entry((*g, *c)).or_insert(0.0) += a;
        }
    }
    if a_map.is_empty() {
        return Err(Neutral::NoMarks);
    }
    let mut s_map: BTreeMap<(u32, u32), f64> = BTreeMap::new();
    for (g, c, [a, d, q]) in &case.cells {
        s_map.insert((*g, *c), f64::from(*a) + f64::from(*d) + f64::from(*q));
    }
    let mut rate: BTreeMap<u32, Option<f64>> = BTreeMap::new();
    for g in &groups {
        let num: f64 = a_map
            .iter()
            .filter(|((gg, _), _)| gg == g)
            .map(|(_, v)| *v)
            .sum();
        let den: f64 = s_map
            .iter()
            .filter(|((gg, _), _)| gg == g)
            .map(|(_, v)| *v)
            .sum();
        rate.insert(*g, (num > 0.0 && den > 0.0).then(|| num / den));
    }
    let mut rows: BTreeMap<u32, Vec<(u32, f64)>> = BTreeMap::new();
    if let Some((ids, lists)) = &case.lists {
        for (i, row) in lists.iter().enumerate() {
            rows.insert(
                ids[i],
                row.iter()
                    .map(|(t, k)| (ids[*t as usize], f64::from(*k)))
                    .collect(),
            );
        }
    }
    let moderated: BTreeSet<u32> = case.moderated.iter().copied().collect();
    let mut out = BTreeMap::new();
    let mut reached = false;
    for &j in scored {
        let mut hood = vec![(j, 1.0)];
        for (l, k) in rows.get(&j).cloned().unwrap_or_default() {
            if p.moderated == ModeratedMarks::OwnOnly && moderated.contains(&l) {
                continue;
            }
            hood.push((l, k));
        }
        let mut f_all = Vec::new();
        for g in &groups {
            let a_of = |l: u32| a_map.get(&(*g, l)).copied().unwrap_or(0.0);
            let s_of = |l: u32| s_map.get(&(*g, l)).copied().unwrap_or(0.0);
            if hood.iter().any(|(l, _)| a_of(*l) > 0.0) {
                reached = true;
            }
            let e: f64 = hood.iter().fold(0.0, |acc, (l, k)| acc + k * a_of(*l));
            let st: f64 = hood.iter().fold(0.0, |acc, (l, k)| acc + k * s_of(*l));
            let t1 = 1.0 - (-a_of(j) / p.own_scale).exp();
            let t2 = match rate[g] {
                None => 0.0,
                Some(r) => {
                    let excess = match p.form {
                        NearbyForm::Rate => {
                            ((e + p.prior_strength * r) / (st + p.prior_strength)) / r - 1.0
                        }
                        NearbyForm::Count => e - r * st,
                    };
                    let scale = match p.form {
                        NearbyForm::Rate => p.excess_scale,
                        NearbyForm::Count => p.count_scale,
                    };
                    if excess > 0.0 {
                        1.0 - (-excess / scale).exp()
                    } else {
                        0.0
                    }
                }
            };
            f_all.push(p.bump * t1 + p.lift * t2);
        }
        let m = match p.combine {
            NearbyCombine::Geomean => {
                let prod: f64 = f_all.iter().map(|f| 1.0 + p.strength * f).product();
                prod.powf(1.0 / g_n as f64)
            }
            NearbyCombine::NoisyOr => {
                let b = p.bump + p.lift;
                let miss: f64 = f_all.iter().map(|f| 1.0 - f / b).product();
                1.0 + p.strength * b * (1.0 - miss)
            }
        };
        out.insert(j, m);
    }
    if !reached {
        return Err(Neutral::NoMarkedScored);
    }
    Ok(out)
}

fn assert_matches_reference(case: &Case, tol: f64) {
    // The scored set is the base rule's, an input to both computations.
    let scored: Vec<u32> = build(case).weights.scored().map(|(c, _)| c.get()).collect();
    match (run(case).unwrap(), reference(case, &scored)) {
        (NearbyOutcome::Neutral(n), Err(r)) => assert_eq!(n, r),
        (NearbyOutcome::Lifted(v), Ok(r)) => {
            assert_eq!(v.len(), r.len());
            for (c, m) in v {
                let want = r[&c.get()];
                assert!(
                    (m - want).abs() <= tol,
                    "comment {}: {m} against {want}",
                    c.get()
                );
            }
        }
        (got, want) => panic!("library {got:?}, reference {want:?}"),
    }
}

// ---- the fixtures, from the independent Python generator ----

fn json_params(v: &serde_json::Value) -> NearbyParams {
    NearbyParams::from_plain(&serde_json::json!({"term": "importance-nearby/1", "params": v}))
        .unwrap()
}

fn case_from_json(v: &serde_json::Value) -> Case {
    let u = |x: &serde_json::Value| x.as_u64().unwrap() as u32;
    Case {
        params: json_params(&v["params"]),
        groups: v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (u(&g["id"]), u(&g["members"])))
            .collect(),
        cells: v["cells"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (u(&c[0]), u(&c[1]), [u(&c[2]), u(&c[3]), u(&c[4])]))
            .collect(),
        markers: v["markers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["group"].as_u64().map(|g| g as u32),
                    u(&m["votes_cast"]),
                    u(&m["marks_used"]),
                    m["marks"].as_array().unwrap().iter().map(u).collect(),
                )
            })
            .collect(),
        lists: v["neighbours"].as_object().map(|n| {
            (
                n["ids"].as_array().unwrap().iter().map(u).collect(),
                n["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| {
                        row.as_array()
                            .unwrap()
                            .iter()
                            .map(|e| (u(&e[0]), e[1].as_f64().unwrap() as f32))
                            .collect()
                    })
                    .collect(),
            )
        }),
        moderated: v["moderated_out"]
            .as_array()
            .unwrap()
            .iter()
            .map(u)
            .collect(),
    }
}

const FIXTURES: [(&str, &str); 8] = [
    (
        "f1-two-groups",
        include_str!("fixtures/importance-nearby-1/f1-two-groups.json"),
    ),
    (
        "f1-count",
        include_str!("fixtures/importance-nearby-1/f1-count.json"),
    ),
    (
        "f1-noisy-or",
        include_str!("fixtures/importance-nearby-1/f1-noisy-or.json"),
    ),
    (
        "f2-one-group-marks",
        include_str!("fixtures/importance-nearby-1/f2-one-group-marks.json"),
    ),
    (
        "f3-one-group",
        include_str!("fixtures/importance-nearby-1/f3-one-group.json"),
    ),
    (
        "f4-no-marks",
        include_str!("fixtures/importance-nearby-1/f4-no-marks.json"),
    ),
    (
        "f5-no-vector",
        include_str!("fixtures/importance-nearby-1/f5-no-vector.json"),
    ),
    (
        "f6-tie",
        include_str!("fixtures/importance-nearby-1/f6-tie.json"),
    ),
];
const RING: &str = include_str!("fixtures/importance-nearby-1/f7-ring-40000.json");

fn fixture(name: &str) -> serde_json::Value {
    let text = if name == "f7-ring-40000" {
        RING
    } else {
        FIXTURES.iter().find(|(n, _)| *n == name).unwrap().1
    };
    serde_json::from_str(text).unwrap()
}

#[test]
fn the_fixtures_match_the_independent_generator_within_1e_12() {
    for (name, _) in FIXTURES {
        let v = fixture(name);
        let case = case_from_json(&v);
        let got = run(&case).unwrap();
        let expected = &v["expected"];
        match (&got, expected.get("neutral").and_then(|n| n.as_str())) {
            (NearbyOutcome::Neutral(n), Some(want)) => assert_eq!(format!("{n:?}"), want, "{name}"),
            (NearbyOutcome::Lifted(ms), None) => {
                let want = expected["lifted"].as_array().unwrap();
                assert_eq!(ms.len(), want.len(), "{name}");
                for ((c, m), w) in ms.iter().zip(want) {
                    assert_eq!(u64::from(c.get()), w[0].as_u64().unwrap(), "{name}");
                    let w = w[1].as_f64().unwrap();
                    assert!(
                        (m - w).abs() <= 1e-12,
                        "{name} comment {}: {m} against {w}",
                        c.get()
                    );
                }
            }
            _ => panic!("{name}: library {got:?}, generator {expected}"),
        }
        assert_matches_reference(&case, 1e-12);
    }
}

#[test]
fn f1_by_hand() {
    // F1 under the corrected form, by hand: a1's mark weighs 4/20 = 0.2 and
    // b1's 4/40 = 0.1; R_A = R_B = 0.2 / 8 = 0.025; on c1 for A: E = 0.2,
    // St = 2 + 2 e^-1, x = (0.25 / (4 + 2 e^-1)) / 0.025 = 2.1116,
    // t1 = 1 - e^-0.4, t2 = 1 - e^-(x-1); and so on for B; m = sqrt(lA lB).
    let k = f64::from(rank(10));
    let st = 2.0 + 2.0 * k;
    let factor = |own: f64, near: f64| {
        let x = ((near + 2.0 * 0.025) / (st + 2.0)) / 0.025;
        let t2 = if x > 1.0 {
            1.0 - (-(x - 1.0)).exp()
        } else {
            0.0
        };
        1.0 + 0.15 * (1.0 - (-own / 0.5).exp()) + 0.6 * t2
    };
    let c1 = (factor(0.2, 0.2) * factor(0.1, 0.1 + k * 0.1)).sqrt();
    let c2 = (factor(0.0, k * 0.2) * factor(0.1, 0.1 + k * 0.1)).sqrt();
    let m = lifted(&case_from_json(&fixture("f1-two-groups")));
    assert!((m[&1] - c1).abs() < 1e-12 && (m[&1] - 1.368870).abs() < 1e-6);
    assert!((m[&2] - c2).abs() < 1e-12 && (m[&2] - 1.150491).abs() < 1e-6);
    // c3: its one neighbour c2 holds b1's mark, but below B's usual rate; c4
    // has no mark nearby: both exactly 1.
    assert_eq!(m[&3], 1.0);
    assert_eq!(m[&4], 1.0);
}

/// F7's inputs, built from the formula the generator states.
fn ring_case() -> Case {
    let (n, extra) = (39_900u32, 100u32);
    let total = n + extra;
    let mut p = params();
    p.moderated = ModeratedMarks::OwnOnly;
    let mut cells = Vec::new();
    for c in 0..total {
        for g in 0..3u32 {
            let seen = 1 + (c * 7 + g * 13) % 50;
            cells.push((g, c, [seen / 2, seen - seen / 2, 0]));
        }
    }
    let rows = (0..n)
        .map(|j| (1..=10).map(|r| ((j + r as u32) % n, rank(r))).collect())
        .collect();
    let markers = (0..3000u64)
        .map(|m| {
            let group = if m % 11 == 0 {
                None
            } else {
                Some((m % 3) as u32)
            };
            let u = 1 + (m * 17) % 60;
            let v = u + 20 + (m * 31) % 400;
            let len = (1 + m % 5).min(u);
            let marks: BTreeSet<u32> = (0..len)
                .map(|i| ((m * 7919 + i * 104_729) % u64::from(total)) as u32)
                .collect();
            (group, v as u32, u as u32, marks.into_iter().collect())
        })
        .collect();
    Case {
        params: p,
        groups: (0..3).map(|g| (g, 1000)).collect(),
        cells,
        markers,
        lists: Some(((0..n).collect(), rows)),
        moderated: (0..total).filter(|c| c % 1009 == 0).collect(),
    }
}

#[test]
fn f7_a_large_case_matches_the_generator_and_the_reference() {
    let v = fixture("f7-ring-40000");
    assert_eq!(json_params(&v["params"]), ring_case().params);
    let case = ring_case();
    let m = lifted(&case);
    assert_eq!(m.len(), 40_000);
    for e in v["expected_sample"].as_array().unwrap() {
        let (c, want) = (e[0].as_u64().unwrap() as u32, e[1].as_f64().unwrap());
        assert!(
            (m[&c] - want).abs() <= 1e-12,
            "comment {c}: {} against {want}",
            m[&c]
        );
    }
    assert_matches_reference(&case, 1e-12);
}

// ---- the review's worked tables ----

fn gcd(a: u128, b: u128) -> u128 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// Markers (votes cast, marks used) whose bounded marks sum to num / den
/// exactly, each marking one comment.
fn realise(num: u128, den: u128) -> Vec<(u32, u32)> {
    let frac = |p: u128, q: u128| {
        let g = gcd(p, q);
        let (p, q) = (p / g, q / g);
        assert!(20 * p >= q && 20 * p < 20 * q);
        ((20 * p) as u32, q as u32)
    };
    let mut out = Vec::new();
    let mut n = num;
    while n >= 2 * den {
        out.push((20, 1));
        n -= den;
    }
    if n >= den {
        let r = n - den;
        if r == 0 {
            out.push((20, 1));
        } else if 20 * r >= den {
            out.push((20, 1));
            out.push(frac(r, den));
        } else {
            out.push(frac(n, 2 * den));
            out.push(frac(n, 2 * den));
        }
    } else if n > 0 {
        out.push(frac(n, den));
    }
    out
}

/// The review's set-up: groups A (0) and B (1) casting 30% and 70% of the
/// votes; the comment (tid 1) and its ten nearest (tids 2 to 11, rank
/// kernel) each with n votes; every one of them carries its group's usual
/// diluted marks (R_A = 0.0245, R_B = 0.0222), and a background comment
/// (tid 100, no vector, 1,000 votes a group) holds the rest so that the
/// rates are exactly those whatever is added. `added`: (group, votes cast,
/// marks used, comments). Returns the comment's multiplier.
fn worked(n: u32, added: &[(u32, u32, u32, Vec<u32>)], form: NearbyForm) -> f64 {
    // The review's tables count the comment's own usual mass in E but not in
    // tier 1 (its comment "carries no mark before the ones added"). That mass
    // is carried here by a stand-in neighbour (tid 12) at edge weight 1 with
    // no votes of its own, so E and St are the review's and A_gj is only
    // what is added.
    let rates = [(245u128, 10_000u128), (222, 10_000)];
    let share = [3u32, 7];
    let mut cells = Vec::new();
    let mut markers: Vec<(Option<u32>, u32, u32, Vec<u32>)> = Vec::new();
    for g in 0..2u32 {
        let seen = n * share[g as usize] / 10;
        let (rn, rd) = rates[g as usize];
        for c in 1..=11u32 {
            cells.push((g, c, [seen, 0, 0]));
            let on = if c == 1 { 12 } else { c };
            for (v, u) in realise(rn * u128::from(seen), rd) {
                markers.push((Some(g), v, u, vec![on]));
            }
        }
        cells.push((g, 100, [1000, 0, 0]));
        // Background mass = R_g * 1000 - the mass added in g, exactly.
        let (mut bn, mut bd) = (rn * 1000, rd);
        for (ag, v, u, list) in added {
            if *ag != g {
                continue;
            }
            let (an, ad) = if *v >= 20 * *u {
                (1u128, 1u128)
            } else {
                (u128::from(*v), 20 * u128::from(*u))
            };
            let count = list.len() as u128;
            bn = bn * ad - an * count * bd;
            bd *= ad;
            let k = gcd(bn, bd);
            (bn, bd) = (bn / k, bd / k);
        }
        for (v, u) in realise(bn, bd) {
            markers.push((Some(g), v, u, vec![100]));
        }
    }
    for (g, v, u, list) in added {
        markers.push((Some(*g), *v, *u, list.clone()));
    }
    let mut first = vec![(11u32, 1.0f32)]; // the stand-in, tid 12
    first.extend((1..=10).map(|r| (r as u32, rank(r))));
    let mut rows = vec![first];
    rows.extend((0..11).map(|_| Vec::new()));
    let mut p = params();
    p.form = form;
    let case = Case {
        params: p,
        groups: vec![(0, 100_000), (1, 100_000)],
        cells,
        markers,
        lists: Some(((1..=12).collect(), rows)),
        moderated: vec![],
    };
    assert_matches_reference(&case, 1e-12);
    lifted(&case)[&1]
}

fn rare(g: u32, on: u32) -> (u32, u32, u32, Vec<u32>) {
    (g, 40, 1, vec![on]) // one mark in 40 votes: weight 1
}

#[test]
fn the_reviews_worked_tables_hold_to_their_three_decimals() {
    use NearbyForm::{Count, Rate};
    let close = |got: f64, want: f64, what: &str| {
        assert!(
            (got - want).abs() <= 5.1e-4,
            "{what}: {got:.6} against {want}"
        );
    };
    let all: Vec<u32> = (1..=11).collect();
    for (n, t, c) in [(10, 1.190, 1.140), (100, 1.086, 1.140), (500, 1.068, 1.140)] {
        close(worked(n, &[rare(1, 1)], Rate), t, "one rare mark, rate");
        close(worked(n, &[rare(1, 1)], Count), c, "one rare mark, count");
    }
    for (on, t, c) in [(2, 1.126, 1.075), (6, 1.094, 1.053), (11, 1.062, 1.034)] {
        close(
            worked(10, &[rare(1, on)], Rate),
            t,
            "a mark at a neighbour, rate",
        );
        close(
            worked(10, &[rare(1, on)], Count),
            c,
            "a mark at a neighbour, count",
        );
    }
    let five_b: Vec<_> = (0..5).map(|_| rare(1, 1)).collect();
    let mixed: Vec<_> = (0..5).map(|i| rare(if i < 3 { 1 } else { 0 }, 1)).collect();
    let each = vec![rare(0, 1), rare(1, 1)];
    let two_b = vec![rare(1, 1), rare(1, 1)];
    let heavy = vec![(1, 400, 50, all.clone())];
    let heavier = vec![(1, 400, 115, all.clone())];
    for (i, n) in [10, 100, 500].into_iter().enumerate() {
        close(
            worked(n, &five_b, Rate),
            [1.314, 1.168, 1.096][i],
            "five rare, all B",
        );
        close(
            worked(n, &mixed, Rate),
            [1.665, 1.308, 1.186][i],
            "five rare, 3 B + 2 A",
        );
        close(
            worked(n, &each, Rate),
            [1.462, 1.204, 1.146][i],
            "one from each group",
        );
        close(
            worked(n, &two_b, Rate),
            [1.259, 1.115, 1.081][i],
            "two rare, both B",
        );
        close(
            worked(n, &heavy, Rate),
            [1.259, 1.102, 1.055][i],
            "50 marks in 400 votes",
        );
        close(
            worked(n, &heavier, Rate),
            [1.172, 1.051, 1.028][i],
            "115 marks in 400 votes",
        );
        close(worked(n, &five_b, Count), 1.279, "five rare, all B, count");
        close(worked(n, &mixed, Count), 1.483, "3 B + 2 A, count");
        close(worked(n, &each, Count), 1.300, "one from each group, count");
        close(worked(n, &two_b, Count), 1.200, "two rare B, count");
        close(worked(n, &heavy, Count), 1.203, "heavy, count");
        close(worked(n, &heavier, Count), 1.116, "heavier, count");
    }
}

// ---- one click ----

/// Two groups; the comment (tid 1) and its ten nearest each with n votes
/// (30% A, 70% B), nothing marked near it; a background comment with no
/// vector holds both groups' usual marks. Then one participant who rarely
/// marks (one mark in 40 votes) marks the comment, or nothing.
fn quiet(n: u32, click: bool) -> Case {
    let mut cells = Vec::new();
    let mut markers = Vec::new();
    for g in 0..2u32 {
        let seen = n * [3, 7][g as usize] / 10;
        for c in 1..=11u32 {
            cells.push((g, c, [seen, 0, 0]));
        }
        cells.push((g, 100, [1000, 0, 0]));
        for _ in 0..22 {
            markers.push((Some(g), 40, 1, vec![100]));
        }
    }
    if click {
        markers.push((Some(1), 40, 1, vec![1]));
    }
    let mut rows = vec![(1..=10).map(|r| (r as u32, rank(r))).collect::<Vec<_>>()];
    rows.extend((0..10).map(|_| Vec::new()));
    Case {
        params: params(),
        groups: vec![(0, 100_000), (1, 100_000)],
        cells,
        markers,
        lists: Some(((1..=11).collect(), rows)),
        moderated: vec![],
    }
}

#[test]
fn one_click_by_a_rare_marker_lifts_its_comment_at_any_vote_count() {
    // Tier 1 alone, with two groups and the other group silent:
    // sqrt(1 + 0.15 (1 - e^-2)) = 1.062873..., the least one click gives.
    let floor = (1.0 + 0.15 * (1.0 - (-2.0f64).exp())).sqrt();
    assert!((floor - 1.062_873).abs() < 1e-6);
    let mut last = f64::INFINITY;
    for n in [10, 100, 500, 5000] {
        let before = lifted(&quiet(n, false))[&1];
        assert_eq!(before, 1.0, "nothing marked near it: exactly 1");
        let case = quiet(n, true);
        let after = lifted(&case)[&1];
        assert!(after >= floor, "{n} votes: {after}");
        assert!(after <= last, "the click's tier 2 fades as votes come in");
        last = after;
        assert_matches_reference(&case, 1e-12);
        println!("one click at {n} votes a comment: {after:.6}");
    }
    // At 5,000 votes the neighbourhood's rate is back at the usual, and the
    // click is tier 1 alone, to 1e-3.
    assert!((last - floor).abs() < 1e-3);
}

// ---- dilution ----

#[test]
fn a_participant_who_marks_all_the_time_is_diluted() {
    let at = |v: u32, u: u32| {
        let mut case = quiet(100, false);
        case.markers.push((Some(1), v, u, vec![1]));
        lifted(&case)[&1]
    };
    // 20 or more votes per mark: one mark's full weight, however many votes.
    assert_eq!(at(40, 1).to_bits(), at(4000, 1).to_bits());
    assert_eq!(at(20, 1).to_bits(), at(40, 2).to_bits());
    // Below that, the weight is V / (20 U): the same weight gives the same
    // bits, and doubling the marks used at the same votes halves the weight.
    assert_eq!(at(40, 4).to_bits(), at(20, 2).to_bits()); // both 0.5
    let (full, half, quarter) = (at(40, 2), at(40, 4), at(40, 8));
    assert!(full > half && half > quarter && quarter > 1.0);
    // A heavy marker's one mark: the comment's own tier 1 at weight 0.1.
    let heavy = at(40, 20);
    let mut case = quiet(100, false);
    case.markers.push((Some(1), 40, 20, vec![1]));
    assert_matches_reference(&case, 1e-12);
    let tier1 = (1.0 + 0.15 * (1.0 - (-0.1f64 / 0.5).exp())).sqrt();
    assert!(heavy >= tier1 && heavy < at(40, 1));
}

// ---- the two tiers ----

#[test]
fn two_tiers_any_importance_is_a_small_lift_more_than_usual_a_larger_one() {
    // Tier 1 alone: a mark on a comment whose neighbourhood is otherwise at
    // the usual rate (bump only, tier 2 off by lift = 0, exact formula).
    let mut case = quiet(5000, true);
    case.params.lift = 0.0;
    let t1_only = lifted(&case)[&1];
    let want = (1.0 + 0.15 * (1.0 - (-2.0f64).exp())).sqrt();
    assert!((t1_only - want).abs() <= 1e-15);
    // Tier 2 alone: the same mark, with two more on its nearest neighbours,
    // and bump = 0: it lifts only through the neighbourhood's rate above the
    // group's usual; at few votes that is large.
    let mut marked = quiet(10, true);
    marked.markers.push((Some(1), 40, 1, vec![2]));
    marked.markers.push((Some(1), 40, 1, vec![3]));
    let mut case = marked.clone();
    case.params.bump = 0.0;
    let t2_only = lifted(&case)[&1];
    assert!(t2_only > 1.0);
    assert_matches_reference(&case, 1e-12);
    // Both tiers: more than either alone, and the larger lift comes from
    // being marked more than the average comment.
    let both = lifted(&marked)[&1];
    assert!(both > t2_only && both > t1_only);
    assert!(t2_only - 1.0 > t1_only - 1.0);
}

// ---- group-informed ----

fn four_groups(marking: &[u32]) -> Case {
    let mut cells = Vec::new();
    let mut markers = Vec::new();
    for g in 0..4u32 {
        for c in 1..=11u32 {
            cells.push((g, c, [5, 0, 0]));
        }
        cells.push((g, 100, [1000, 0, 0]));
        for _ in 0..20 {
            markers.push((Some(g), 40, 1, vec![100]));
        }
    }
    for g in marking {
        markers.push((Some(*g), 40, 1, vec![1]));
    }
    let mut rows = vec![(1..=10).map(|r| (r as u32, rank(r))).collect::<Vec<_>>()];
    rows.extend((0..10).map(|_| Vec::new()));
    Case {
        params: params(),
        groups: (0..4).map(|g| (g, 100_000)).collect(),
        cells,
        markers,
        lists: Some(((1..=11).collect(), rows)),
        moderated: vec![],
    }
}

#[test]
fn every_group_lifts_more_than_several_several_more_than_one() {
    let m = |g: &[u32]| lifted(&four_groups(g))[&1];
    let (none, one, two, three, all) =
        (m(&[]), m(&[2]), m(&[0, 2]), m(&[0, 1, 2]), m(&[0, 1, 2, 3]));
    assert_eq!(none, 1.0);
    assert!(
        all > three && three > two && two > one && one > none,
        "{all} {three} {two} {one}"
    );
    // The same one mark: with every group marking, each group's factor is the
    // one group's, so the geometric mean of four equal factors is that
    // factor; one of four is its fourth root.
    let single = m(&[3]);
    assert!((single.powi(4) - all).abs() < 1e-12);
    // Noisy-or counts one group fully: one of four lifts as much as the
    // geometric mean's every group.
    let mut case = four_groups(&[1]);
    case.params.combine = NearbyCombine::NoisyOr;
    let noisy_one = lifted(&case)[&1];
    assert!((noisy_one - all).abs() < 1e-12);
    assert_matches_reference(&case, 1e-12);
}

#[test]
fn a_group_that_marked_nothing_never_lowers_the_factor() {
    // Group 3 votes heavily on the comment and its neighbours but marks
    // nothing there: the comment's multiplier is unchanged to the bit, and
    // never below 1.
    let base = four_groups(&[0]);
    let mut loud = base.clone();
    for cell in loud.cells.iter_mut().filter(|c| c.0 == 3 && c.1 <= 11) {
        cell.2 = [400, 300, 200];
    }
    let (a, b) = (lifted(&base)[&1], lifted(&loud)[&1]);
    assert_eq!(a.to_bits(), b.to_bits());
    assert!(a > 1.0);
}

// ---- a comment with no vector ----

#[test]
fn a_comment_with_no_vector_is_its_own_neighbourhood() {
    // Comment 100 (no list) marked: it is lifted by its own mark; no listed
    // comment is lifted by it, and with or without the lists its own value
    // is the same.
    let mut case = quiet(10, false);
    case.markers.push((Some(1), 40, 1, vec![100]));
    let with = lifted(&case);
    assert!(with[&100] > 1.0);
    assert!((1..=11).all(|c| with[&c] == 1.0));
    let mut bare = case.clone();
    bare.lists = None;
    assert_eq!(lifted(&bare)[&100].to_bits(), with[&100].to_bits());
    // With no lists at all every comment is its own neighbourhood: comment 1
    // marked lifts comment 1 and nothing near it.
    let mut alone = quiet(10, true);
    alone.lists = None;
    let m = lifted(&alone);
    assert!(m[&1] > 1.0 && (2..=11).all(|c| m[&c] == 1.0));
    assert_matches_reference(&alone, 1e-12);
}

// ---- moderated-out comments ----

#[test]
fn own_only_keeps_a_moderated_out_comments_marks_from_its_neighbours() {
    let mut case = quiet(10, false);
    for _ in 0..3 {
        case.markers.push((Some(1), 40, 1, vec![2])); // the comment's nearest
    }
    let spread = lifted(&case)[&1];
    case.moderated = vec![2];
    assert_eq!(
        lifted(&case)[&1].to_bits(),
        spread.to_bits(),
        "spread: moderation alone changes nothing"
    );
    case.params.moderated = ModeratedMarks::OwnOnly;
    let own = lifted(&case);
    assert!(spread > 1.0);
    assert_eq!(own[&1], 1.0);
    assert!(own[&2] > 1.0, "its own marks still lift itself");
    assert_matches_reference(&case, 1e-12);
}

// ---- the three forms with no default, each at two settings on one input ----

fn given(case: &Case, rates: &[(GroupId, f64)]) -> BTreeMap<u32, f64> {
    let b = build(case);
    let out = nearby_multipliers(
        &b.weights,
        &case.params,
        &NearbyInputs {
            groups: &b.groups,
            marks: &b.marks,
            neighbours: b.lists.as_ref(),
            moderated_out: &b.moderated,
            usual_rates: UsualRates::Given(rates),
        },
    );
    match out.unwrap() {
        NearbyOutcome::Lifted(v) => v.into_iter().map(|(c, m)| (c.get(), m)).collect(),
        NearbyOutcome::Neutral(n) => panic!("neutral: {n:?}"),
    }
}

/// Whether later clicks on an already-marked comment keep counting for it
/// is set by `own_scale` (tier 1's e1: t1 = 1 - exp(-A / own_scale)). One
/// input: clicks by rare markers of group B on comment 1 at 5,000 votes,
/// tier 2 off (`lift` 0) so tier 1 is alone, two groups. At 0.5 one click
/// fills 86% of the tier and the tenth adds almost nothing; at 5 one click
/// fills 18%, and ten clicks reach what one click gives at 0.5.
#[test]
fn own_scale_sets_whether_later_clicks_keep_counting_two_settings() {
    let at = |own_scale: f64, clicks: usize| {
        let mut case = quiet(5000, false);
        case.params.lift = 0.0;
        case.params.own_scale = own_scale;
        for _ in 0..clicks {
            case.markers.push((Some(1), 40, 1, vec![1]));
        }
        assert_matches_reference(&case, 1e-12);
        lifted(&case)[&1]
    };
    let formula =
        |own_scale: f64, clicks: f64| (1.0 + 0.15 * (1.0 - (-clicks / own_scale).exp())).sqrt();
    let stated = [
        (0.5, 1, 1.062_873),
        (0.5, 2, 1.071_099),
        (0.5, 10, 1.072_381),
        (5.0, 1, 1.013_504),
        (5.0, 2, 1.024_428),
        (5.0, 10, 1.062_873),
    ];
    for (own_scale, clicks, want) in stated {
        let m = at(own_scale, clicks);
        assert!((m - formula(own_scale, clicks as f64)).abs() < 1e-12);
        assert!(
            (m - want).abs() < 1e-6,
            "own_scale {own_scale}, {clicks} clicks: {m}"
        );
        println!("own_scale {own_scale}: {clicks} clicks give {m:.6}");
    }
    // The second click adds more at 5 than at 0.5.
    assert!(at(5.0, 2) - at(5.0, 1) > at(0.5, 2) - at(0.5, 1));
}

/// How the groups' factors combine: the geometric mean (a lone group's
/// lift is worth less the more groups there are) or noisy-or (one group
/// counts in full). One input: one click by a rare marker of one group,
/// tier 2 off, with two groups and with four.
#[test]
fn geomean_and_noisy_or_two_settings_on_one_input() {
    let t1 = 1.0 - (-2.0f64).exp();
    let both = |mut case: Case| {
        case.params.lift = 0.0;
        let geo = lifted(&case)[&1];
        case.params.combine = NearbyCombine::NoisyOr;
        assert_matches_reference(&case, 1e-12);
        (geo, lifted(&case)[&1])
    };
    let (geo2, noisy2) = both(quiet(5000, true));
    let (geo4, noisy4) = both(four_groups(&[1]));
    assert!((geo2 - (1.0 + 0.15 * t1).sqrt()).abs() < 1e-12);
    assert!((geo4 - (1.0 + 0.15 * t1).powf(0.25)).abs() < 1e-12);
    assert!((noisy2 - (1.0 + 0.15 * t1)).abs() < 1e-12);
    assert!((noisy4 - (1.0 + 0.15 * t1)).abs() < 1e-12);
    for (name, m, want) in [
        ("geomean, two groups", geo2, 1.062_873),
        ("geomean, four groups", geo4, 1.030_957),
        ("noisy-or, two groups", noisy2, 1.129_700),
        ("noisy-or, four groups", noisy4, 1.129_700),
    ] {
        assert!((m - want).abs() < 1e-6, "{name}: {m}");
        println!("{name}: {m:.6}");
    }
}

/// The group's usual rate, recomputed from the marks at every call (it
/// moves with every click) or held as the caller gives it (for example
/// fixed once per run). One input: `quiet(5, true)`, one rare click of
/// group B on comment 1. Recomputed, B's rate counts the click, 23/1033;
/// held from before the click, 22/1033, so the comment's neighbourhood
/// stands further above its group's usual and tier 2 is larger.
#[test]
fn the_usual_rate_recomputed_or_held_two_settings_on_one_input() {
    let case = quiet(5, true);
    let g = GroupId::new;
    let recomputed = lifted(&case);
    // Given the rates the term computes, the result is the same to the bit.
    let same = [(g(0), 22.0 / 1011.0), (g(1), 23.0 / 1033.0)];
    let again = given(&case, &same);
    assert!(
        recomputed
            .iter()
            .all(|(c, m)| again[c].to_bits() == m.to_bits())
    );
    let held = given(&case, &[(g(0), 22.0 / 1011.0), (g(1), 22.0 / 1033.0)]);
    let (r, h) = (recomputed[&1], held[&1]);
    assert!((r - 1.180_866).abs() < 1e-6, "recomputed: {r}");
    assert!((h - 1.187_736).abs() < 1e-6, "held: {h}");
    assert!(h > r);
    println!("usual rate recomputed: {r:.6}; held from before the click: {h:.6}");
    // A rate of 0 is undefined: that group's tier 2 is 0, tier 1 stays.
    let undefined = given(&case, &[(g(0), 0.0), (g(1), 0.0)]);
    let t1 = (1.0 + 0.15 * (1.0 - (-2.0f64).exp())).sqrt();
    assert!((undefined[&1] - t1).abs() < 1e-12);
    // Given rates must be one per group of the frame, in order, finite, >= 0.
    let b = build(&case);
    for bad in [
        vec![(g(0), 0.02)],
        vec![(g(1), 0.02), (g(0), 0.02)],
        vec![(g(0), 0.02), (g(1), -0.01)],
        vec![(g(0), f64::NAN), (g(1), 0.02)],
        vec![(g(0), 0.02), (g(1), f64::INFINITY)],
    ] {
        let out = nearby_multipliers(
            &b.weights,
            &case.params,
            &NearbyInputs {
                groups: &b.groups,
                marks: &b.marks,
                neighbours: b.lists.as_ref(),
                moderated_out: &b.moderated,
                usual_rates: UsualRates::Given(&bad),
            },
        );
        assert_eq!(out, Err(NearbyRefusal::UsualRates), "{bad:?}");
    }
}

// ---- neutral: no clamp, exactly 1, and the base rule's bytes ----

#[test]
fn fewer_than_two_groups_or_no_marks_or_no_strength_is_exactly_neutral() {
    let mut one = quiet(10, true);
    one.groups.truncate(1);
    one.cells.retain(|c| c.0 == 0);
    one.markers.retain(|m| m.0 == Some(0));
    assert_eq!(
        run(&one).unwrap(),
        NearbyOutcome::Neutral(Neutral::TooFewGroups)
    );
    let mut none = quiet(10, true);
    none.groups.clear();
    none.cells.clear();
    none.markers.clear();
    none.cells.push((0, 1, [1, 0, 0]));
    none.groups.push((0, 3));
    assert_eq!(
        run(&none).unwrap(),
        NearbyOutcome::Neutral(Neutral::TooFewGroups)
    );
    let mut no_marks = quiet(10, false);
    no_marks.markers.clear();
    assert_eq!(
        run(&no_marks).unwrap(),
        NearbyOutcome::Neutral(Neutral::NoMarks)
    );
    // Markers outside every opinion group count for nothing.
    no_marks.markers.push((None, 40, 1, vec![1]));
    assert_eq!(
        run(&no_marks).unwrap(),
        NearbyOutcome::Neutral(Neutral::NoMarks)
    );
    let mut off = quiet(10, true);
    off.params.strength = 0.0;
    assert_eq!(
        run(&off).unwrap(),
        NearbyOutcome::Neutral(Neutral::StrengthZero)
    );
    let mut many = four_groups(&[1]);
    many.params.max_groups = 3;
    assert_eq!(
        run(&many).unwrap(),
        NearbyOutcome::Neutral(Neutral::TooManyGroups)
    );
    // Marks only on a comment the base rule did not score, far from every
    // scored one.
    let mut far = quiet(10, false);
    far.markers = vec![(Some(0), 40, 1, vec![9999]), (Some(1), 40, 1, vec![9999])];
    assert_eq!(
        run(&far).unwrap(),
        NearbyOutcome::Neutral(Neutral::NoMarkedScored)
    );
    // One opinion group can never lift: min_groups below 2 is refused.
    let mut p = params();
    p.min_groups = 1;
    assert!(p.validate().is_err());
}

/// What this test can show is narrow: the term only reads the weights, so
/// after a neutral outcome they and the receipt drawn from them are what
/// they were. It cannot fail while the term takes the weights by shared
/// reference. That a composed draw's receipt is the base rule's to the byte
/// on a neutral outcome (and on a `Lifted` one with every multiplier 1) is
/// for the piece that composes the term to test; nothing composes it yet.
#[test]
fn a_neutral_outcome_leaves_the_weights_it_read_unchanged() {
    let case = {
        let mut c = quiet(10, false);
        c.markers.clear();
        c
    };
    let b = build(&case);
    let before = b.weights.clone();
    let receipt = |w: CorrectedWeights| {
        let plan =
            symmetric_gic_floor_2(&FloorParams::default(), w, &MetaComments::none()).unwrap();
        let cands = Candidates::new((1..=11).map(CommentId::new).collect()).unwrap();
        plan.draw(&cands, Unit::new(0.3).unwrap(), &src("w"), &src("p"))
            .unwrap()
            .to_plain()
    };
    let base_text = receipt(before.clone());
    for lists in [b.lists.as_ref(), None] {
        let out = nearby_multipliers(
            &b.weights,
            &params(),
            &NearbyInputs {
                groups: &b.groups,
                marks: &b.marks,
                neighbours: lists,
                moderated_out: &[],
                usual_rates: UsualRates::FromMarks,
            },
        )
        .unwrap();
        assert_eq!(out, NearbyOutcome::Neutral(Neutral::NoMarks));
    }
    // The term never touches the weights it reads: the caller composes
    // nothing on a neutral outcome, so the receipt is the base rule's.
    assert_eq!(b.weights, before);
    assert_eq!(receipt(b.weights), base_text);
}

// ---- determinism and input order ----

#[test]
fn repeated_runs_and_any_marker_order_give_the_same_bits() {
    let case = ring_case();
    let first = lifted(&case);
    assert_eq!(lifted(&case), first);
    let mut shuffled = case.clone();
    shuffled.markers.reverse();
    let n = shuffled.markers.len();
    shuffled.markers.rotate_left(n / 3);
    let again = lifted(&shuffled);
    for (c, m) in &first {
        assert_eq!(m.to_bits(), again[c].to_bits(), "comment {c}");
    }
    // And the canonical marks are equal as values.
    assert_eq!(
        marks_of(&case.markers).unwrap(),
        marks_of(&shuffled.markers).unwrap()
    );
}

// ---- bounds over a wide generated range ----

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// Log-uniform in [lo, hi].
    fn scale(&mut self, lo: f64, hi: f64) -> f64 {
        (lo.ln() + self.unit() * (hi.ln() - lo.ln())).exp()
    }
}

fn generated(rng: &mut Rng) -> Case {
    let g_n = 2 + rng.below(4) as u32;
    let n = 1 + rng.below(30) as u32;
    let mut cells = Vec::new();
    for g in 0..g_n {
        for c in 0..n {
            if rng.below(5) > 0 {
                let s = rng.below(40) as u32;
                cells.push((g, c, [s / 3, s / 3, s - 2 * (s / 3)]));
            }
        }
    }
    if cells.is_empty() {
        cells.push((0, 0, [1, 0, 0]));
    }
    let markers = (0..rng.below(40))
        .map(|_| {
            let group = if rng.below(8) == 0 {
                None
            } else {
                Some(rng.below(u64::from(g_n)) as u32)
            };
            let u = 1 + rng.below(30) as u32;
            let v = u + rng.below(2000) as u32;
            let len = 1 + rng.below(u64::from(u.min(6)));
            let list: BTreeSet<u32> = (0..len)
                .map(|_| rng.below(u64::from(n) + 2) as u32)
                .collect();
            (group, v, u, list.into_iter().collect())
        })
        .collect();
    let lists = (rng.below(4) > 0).then(|| {
        let ids: Vec<u32> = (0..n).filter(|_| rng.below(6) > 0).collect();
        let rows = (0..ids.len())
            .map(|i| {
                let k = if ids.len() > 1 {
                    rng.below(7.min(ids.len() as u64)) as usize
                } else {
                    0
                };
                let mut picks: BTreeSet<u32> = BTreeSet::new();
                while picks.len() < k {
                    let t = rng.below(ids.len() as u64) as u32;
                    if t as usize != i {
                        picks.insert(t);
                    }
                }
                let mut ws: Vec<f32> = (0..k).map(|_| (rng.unit() as f32).max(1e-6)).collect();
                ws.sort_by(|a, b| b.partial_cmp(a).unwrap());
                let mut targets: Vec<u32> = picks.into_iter().collect();
                // Rank order need not follow ids.
                targets.rotate_left(rng.below(k.max(1) as u64) as usize);
                targets.into_iter().zip(ws).collect()
            })
            .collect();
        (ids, rows)
    });
    let p = NearbyParams {
        combine: if rng.below(2) == 0 {
            NearbyCombine::Geomean
        } else {
            NearbyCombine::NoisyOr
        },
        form: if rng.below(2) == 0 {
            NearbyForm::Rate
        } else {
            NearbyForm::Count
        },
        votes_per_mark: 1 + rng.below(100) as u32,
        own_scale: rng.scale(1e-3, 1e3),
        prior_strength: rng.scale(1e-3, 1e3),
        excess_scale: rng.scale(1e-3, 1e3),
        count_scale: rng.scale(1e-3, 1e3),
        bump: if rng.below(10) == 0 {
            0.0
        } else {
            rng.scale(1e-3, 1e3)
        },
        lift: if rng.below(10) == 0 {
            0.0
        } else {
            rng.scale(1e-3, 1e3)
        },
        strength: if rng.below(20) == 0 {
            0.0
        } else {
            rng.scale(1e-3, 1e3)
        },
        min_groups: 2,
        max_groups: 8,
        moderated: if rng.below(2) == 0 {
            ModeratedMarks::Spread
        } else {
            ModeratedMarks::OwnOnly
        },
    };
    let moderated = (0..n + 2).filter(|_| rng.below(6) == 0).collect();
    Case {
        params: p,
        groups: (0..g_n).map(|g| (g, 1000)).collect(),
        cells,
        markers,
        lists,
        moderated,
    }
}

#[test]
fn never_below_one_and_never_above_the_ceiling_over_a_wide_generated_range() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut lifted_cases = 0;
    for _ in 0..3000 {
        let case = generated(&mut rng);
        let p = case.params;
        let ceiling = 1.0 + p.strength * (p.bump + p.lift);
        match run(&case).unwrap() {
            NearbyOutcome::Neutral(_) => {}
            NearbyOutcome::Lifted(ms) => {
                lifted_cases += 1;
                for (_, m) in &ms {
                    assert!(*m >= 1.0, "below 1: {m}");
                    assert!(
                        *m <= ceiling * (1.0 + 1e-14),
                        "above the ceiling {ceiling}: {m}"
                    );
                }
            }
        }
        assert_matches_reference(&case, 1e-11 * (1.0 + p.strength * (p.bump + p.lift)));
        let mut shuffled = case.clone();
        shuffled.markers.reverse();
        assert_eq!(run(&shuffled).unwrap(), run(&case).unwrap());
    }
    assert!(lifted_cases > 1000, "{lifted_cases}");
}

/// FNV-1a 64 over bytes: identity, not cryptography.
fn fnv1a(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash ^= u64::from(*b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

/// A dyadic value in [2^-9, 2^10), inside the generator's range [1e-3, 1e3]:
/// (1 + i/8) x 2^e from integers alone, so
/// the same bits on every machine (the generator's log-uniform `scale` uses
/// `ln` and `exp`, whose bits come from the platform's math library).
fn dyadic(rng: &mut Rng) -> f64 {
    let mut v = 1.0 + rng.below(8) as f64 / 8.0;
    let e = rng.below(19) as i32 - 9;
    for _ in 0..e.unsigned_abs() {
        v = if e > 0 { v * 2.0 } else { v / 2.0 };
    }
    v
}

/// The generated cases with every float parameter replaced by a dyadic one
/// (a zero stays zero), so the inputs are the same bits on every machine.
fn generated_exact(rng: &mut Rng) -> Case {
    let mut case = generated(rng);
    let p = &mut case.params;
    for v in [
        &mut p.own_scale,
        &mut p.prior_strength,
        &mut p.excess_scale,
        &mut p.count_scale,
        &mut p.bump,
        &mut p.lift,
        &mut p.strength,
    ] {
        if *v != 0.0 {
            *v = dyadic(rng);
        }
    }
    case
}

/// The inputs' digest (each case as its `Debug` text, which writes every
/// float by its shortest round-trip form, so equal text is equal bits) and
/// the outputs' digest (every multiplier's bits, with its comment id). The
/// term computes its saturations and its group-informed combination with the
/// crate's own `exp` and `ln` (`basic_math`), from the basic operations
/// alone, so both digests are pinned: the same on macOS arm64, Linux arm64
/// and Linux x86_64.
#[test]
fn generated_cases_give_the_same_bits_on_every_platform() {
    let mut rng = Rng(0x5eed_0f1a_7e00_0001);
    let mut inputs = 0xcbf2_9ce4_8422_2325u64;
    let mut outputs = 0xcbf2_9ce4_8422_2325u64;
    let mut multipliers = 0usize;
    for _ in 0..3000 {
        let case = generated_exact(&mut rng);
        fnv1a(&mut inputs, format!("{case:?}").as_bytes());
        match run(&case).unwrap() {
            NearbyOutcome::Neutral(n) => fnv1a(&mut outputs, format!("{n:?}").as_bytes()),
            NearbyOutcome::Lifted(ms) => {
                for (c, m) in &ms {
                    fnv1a(&mut outputs, &c.get().to_le_bytes());
                    fnv1a(&mut outputs, &m.to_bits().to_le_bytes());
                    multipliers += 1;
                }
            }
        }
    }
    println!(
        "generated: {multipliers} multipliers; inputs {inputs:#018x}; outputs {outputs:#018x}"
    );
    assert_eq!(multipliers, 41_484);
    assert_eq!(inputs, 0x0ab3_060c_c648_d03c);
    assert_eq!(outputs, 0x3e38_21ce_066b_6d47);
}

// ---- refusals, the plain form, Debug ----

#[test]
fn malformed_inputs_are_refused_with_typed_values() {
    let m = |g, v, u, l: Vec<u32>| vec![(g, v, u, l)];
    assert_eq!(
        marks_of(&m(Some(0), 3, 0, vec![])),
        Err(NearbyRefusal::MarkerCounts)
    );
    assert_eq!(
        marks_of(&m(Some(0), 3, 4, vec![1])),
        Err(NearbyRefusal::MarkerCounts)
    );
    assert_eq!(
        marks_of(&m(Some(0), 9, 1, vec![1, 2])),
        Err(NearbyRefusal::MarkerCounts)
    );
    assert_eq!(
        marks_of(&m(Some(0), 9, 3, vec![2, 1])),
        Err(NearbyRefusal::MarksNotAscending)
    );
    assert_eq!(
        marks_of(&m(Some(0), 9, 3, vec![2, 2])),
        Err(NearbyRefusal::MarksNotAscending)
    );
    let gap = Marker {
        group: None,
        votes_cast: 5,
        marks_used: 1,
        first: 1,
        len: 1,
    };
    assert_eq!(
        NearbyMarks::new(
            vec![gap],
            vec![CommentId::new(1), CommentId::new(2)],
            LIMITS
        ),
        Err(NearbyRefusal::MarkerRange)
    );
    let small = NearbyLimits {
        max_markers: 0,
        ..LIMITS
    };
    let one = Marker {
        group: None,
        votes_cast: 5,
        marks_used: 1,
        first: 0,
        len: 1,
    };
    assert_eq!(
        NearbyMarks::new(vec![one], vec![CommentId::new(1)], small),
        Err(NearbyRefusal::TooManyMarkers)
    );
    let k = rank(1);
    let c = CommentId::new;
    assert_eq!(
        lists_of(&[1, 2], &[vec![(0, k)], vec![]]),
        Err(NearbyRefusal::SelfNeighbour { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[1, 2], &[vec![(1, k), (1, k)], vec![]]),
        Err(NearbyRefusal::RepeatedNeighbour { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[1, 2], &[vec![(2, k)], vec![]]),
        Err(NearbyRefusal::TargetOutOfRange { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[1, 2, 3], &[vec![(1, 0.5), (2, 0.6)], vec![], vec![]]),
        Err(NearbyRefusal::EdgeWeight { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[1, 2], &[vec![(1, 0.0)], vec![]]),
        Err(NearbyRefusal::EdgeWeight { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[1, 2], &[vec![(1, f32::NAN)], vec![]]),
        Err(NearbyRefusal::EdgeWeight { comment: c(1) })
    );
    assert_eq!(
        lists_of(&[2, 1], &[vec![], vec![]]),
        Err(NearbyRefusal::IdsNotAscending)
    );
    assert_eq!(
        NeighbourLists::new(vec![c(1)], vec![0], vec![], vec![], LIMITS),
        Err(NearbyRefusal::OffsetsShape)
    );
    assert_eq!(
        NeighbourLists::new(vec![c(1), c(2)], vec![0, 1, 1], vec![1], vec![], LIMITS),
        Err(NearbyRefusal::LengthMismatch)
    );
    let short = NearbyLimits { max_k: 1, ..LIMITS };
    assert_eq!(
        NeighbourLists::new(
            vec![c(1), c(2), c(3)],
            vec![0, 2, 2, 2],
            vec![1, 2],
            vec![k, k],
            short
        ),
        Err(NearbyRefusal::RowTooLong { comment: c(1) })
    );
    // At the term: a marker's group not in the frame; moderated ids out of
    // order; a frame that is not the one the base rule read.
    let mut unknown = quiet(10, false);
    unknown.markers.push((Some(7), 40, 1, vec![1]));
    assert_eq!(
        run(&unknown),
        Err(NearbyRefusal::UnknownGroup(GroupId::new(7)))
    );
    let mut order = quiet(10, true);
    order.moderated = vec![3, 2];
    assert_eq!(run(&order), Err(NearbyRefusal::ModeratedNotAscending));
    let b = build(&quiet(10, true));
    let other = CurrentGroupFrame::new(
        src("other"),
        [(GroupId::new(0), 1), (GroupId::new(1), 1)],
        [],
        None,
    )
    .unwrap();
    let out = nearby_multipliers(
        &b.weights,
        &params(),
        &NearbyInputs {
            groups: &other,
            marks: &b.marks,
            neighbours: None,
            moderated_out: &[],
            usual_rates: UsualRates::FromMarks,
        },
    );
    assert_eq!(out, Err(NearbyRefusal::GroupsSourceMismatch));
    let mut bad = quiet(10, true);
    bad.params.own_scale = 0.0;
    assert!(matches!(run(&bad), Err(NearbyRefusal::Param(_))));
}

#[test]
fn the_plain_form_writes_every_parameter_and_reads_back() {
    let p = params();
    let text = p.to_plain();
    assert_eq!(
        text,
        concat!(
            "{\"term\":\"importance-nearby/1\",\"params\":{\"combine\":\"geomean\",",
            "\"dilution\":\"issue217-added-bounded\",\"votes_per_mark\":20,\"own_scale\":0.5,",
            "\"form\":\"rate\",\"prior_strength\":20.0,\"excess_scale\":1.0,\"count_scale\":3.0,",
            "\"bump\":0.15,\"lift\":0.6,\"strength\":1.0,\"min_groups\":2,\"max_groups\":8,",
            "\"moderated\":\"spread\"}}"
        )
    );
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(NearbyParams::from_plain(&v).unwrap(), p);
    let mut q = p;
    q.combine = NearbyCombine::NoisyOr;
    q.form = NearbyForm::Count;
    q.moderated = ModeratedMarks::OwnOnly;
    let w: serde_json::Value = serde_json::from_str(&q.to_plain()).unwrap();
    assert_eq!(NearbyParams::from_plain(&w).unwrap(), q);
    let mut extra = v.clone();
    extra["params"]["cap"] = serde_json::json!(3);
    assert!(NearbyParams::from_plain(&extra).is_err());
    let mut other = v.clone();
    other["params"]["dilution"] = serde_json::json!("issue217-added");
    assert!(NearbyParams::from_plain(&other).is_err());
    let mut missing = v;
    missing["params"]
        .as_object_mut()
        .unwrap()
        .remove("count_scale");
    assert!(NearbyParams::from_plain(&missing).is_err());
}

#[test]
fn debug_output_shows_counts_never_a_row() {
    let marks = marks_of(&[(Some(4), 123, 7, vec![31, 47])]).unwrap();
    let text = format!("{marks:?}");
    assert_eq!(text, "NearbyMarks { markers: 1, marks: 2 }");
    let one = Marker {
        group: Some(GroupId::new(4)),
        votes_cast: 123,
        marks_used: 7,
        first: 0,
        len: 2,
    };
    assert_eq!(format!("{one:?}"), "Marker { .. }");
}

#[test]
fn the_rank_kernel_bits_are_exp_of_minus_rank_over_ten() {
    for r in 1..=10 {
        let k = f64::from(rank(r));
        assert!((k - (-(r as f64) / 10.0).exp()).abs() < 1e-7, "rank {r}");
    }
}
