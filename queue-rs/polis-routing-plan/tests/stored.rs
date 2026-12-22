//! The plan's stored form: canonical bytes, read back without evaluating a
//! rule, drawing as the plan built from the same read.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod support;

use polis_routing_equation::{
    BaseCounts, CommentId, MetaPolicy, ParamSet, SourceId, WEIGHT_CEILING,
};
use polis_routing_plan::{
    Fallback, MAX_EXCLUDE_META_COMMENTS, MAX_PLAN_CANDIDATES, MAX_STORED_BYTES,
    MAX_STORED_RULE_TEXT, Plan, PlanKind, RuleConfig, STORED_FORMAT, StoredPlan, StoredRefusal,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::*;

fn build(v: &Value, config: &RuleConfig) -> Plan {
    Plan::build(&frames(v, config), config).unwrap()
}

/// Constructed conversations: mixed weights, an absorbing map, no map.
fn convos() -> Vec<Convo> {
    vec![
        conversation(3, 50, 3, 4, 2, Priorities::Mixed),
        conversation(4, 30, 2, 0, 0, Priorities::Absorbing),
        conversation(5, 40, 4, 5, 3, Priorities::Absent),
    ]
}

fn simple_configs() -> [RuleConfig; 2] {
    [stored(), uniform()]
}

fn floor_configs() -> [RuleConfig; 2] {
    [
        floor(MetaPolicy::Exclude, 0.1),
        RuleConfig::SymmetricGicFloor2(floor_params(MetaPolicy::Fixed, 0.25)),
    ]
}

/// Write, read, write: the same bytes; for stored weights and uniform the
/// plan read back equals the plan built.
#[test]
fn stored_plan_round_trips_bit_for_bit() {
    for c in convos() {
        for config in simple_configs() {
            let built = build(&c.value, &config);
            let bytes = built.to_stored();
            let read = StoredPlan::read(&bytes).unwrap();
            assert_eq!(read.to_stored(), bytes);
            assert_eq!(read.plan(), Some(&built));
            assert_eq!(read.kind(), built.kind());
            assert_eq!(read.source(), built.source());
            assert_eq!(read.rule(), &config);
            let digest: [u8; 32] = Sha256::digest(config.to_plain().as_bytes()).into();
            assert_eq!(read.rule_digest(), &digest);
            // The same plan built twice stores the same bytes.
            assert_eq!(build(&c.value, &config).to_stored(), bytes);
            assert!(bytes.starts_with(&[STORED_FORMAT.len() as u8]));
            assert_eq!(&bytes[1..1 + STORED_FORMAT.len()], STORED_FORMAT.as_bytes());
        }
    }
}

/// 10,000 units each, stored weights with a map and without, uniform, and
/// the floor under both meta policies: the plan read back draws what the
/// built plan draws, receipts equal by value and by their canonical text; and
/// so does the same plan read by the draw crate alone, which is how the web
/// side holds it. Now and then a candidate is one the plan was built without.
#[test]
fn read_plan_draws_what_the_built_plan_draws() {
    let mut seen_map = false;
    let mut seen_no_map = false;
    let mut seen_floor = false;
    for c in convos() {
        for config in simple_configs().into_iter().chain(floor_configs()) {
            let built = build(&c.value, &config);
            seen_map |= built.stored().is_some();
            seen_no_map |= built.kind() == PlanKind::StoredWeights && built.stored().is_none();
            let read = StoredPlan::read(&built.to_stored()).unwrap();
            let alone = polis_routing_draw::StoredPlan::read(&built.to_stored()).unwrap();
            assert_eq!(alone.candidate_bound(), built.candidate_bound());
            let mut rng = XorShift(17);
            let mut candidates = c.tids.clone();
            for k in 0..10_000 {
                let u = if k == 0 {
                    LARGEST_BELOW_ONE
                } else {
                    rng.unit()
                };
                if k % 1_000 == 999 {
                    // Another order, and a shorter list, now and then.
                    candidates.rotate_left(3);
                    candidates.truncate(candidates.len().max(2) - 1);
                }
                let x = built.draw(&candidates, u);
                let y = read.draw(&candidates, u);
                assert_eq!(x, y);
                assert_eq!(x, alone.draw(&candidates, u));
                seen_floor |= built.kind() == PlanKind::Floor && x.is_ok();
                if k % 1_000 == 0 {
                    let mut newer = candidates.clone();
                    newer.push(1_000_000);
                    let x = built.draw(&newer, u);
                    if built.kind() == PlanKind::Floor {
                        assert_eq!(x, Err(Fallback::NeedsBaseline));
                    }
                    assert_eq!(x, read.draw(&newer, u));
                    assert_eq!(x, alone.draw(&newer, u));
                }
                assert_eq!(
                    x.map(|d| d.drawn().to_plain()),
                    y.map(|d| d.drawn().to_plain())
                );
            }
        }
    }
    assert!(seen_map && seen_no_map && seen_floor);
}

/// The floor: write, read, write gives the same bytes, and the parts read
/// back are the built plan's.
#[test]
fn floor_stored_form_round_trips_bit_for_bit() {
    for c in convos() {
        for config in floor_configs() {
            let built = build(&c.value, &config);
            let bytes = built.to_stored();
            let read = StoredPlan::read(&bytes).unwrap();
            assert_eq!(read.to_stored(), bytes);
            assert_eq!(read.kind(), PlanKind::Floor);
            assert_eq!(read.rule(), &config);
            assert_eq!(read.source(), built.source());
            assert!(read.plan().is_none());
            assert_eq!(read.draw(&c.tids, 0.5), built.draw(&c.tids, 0.5));
            let f = read.floor().unwrap();
            let plan = built.floor().unwrap();
            let w = plan.weights();
            assert_eq!(f.params(), plan.params());
            assert_eq!(f.base_counts(), w.base_counts());
            assert!(matches!(f.base_counts(), BaseCounts::Latest(_)));
            assert_eq!(f.current_extremity(), w.current_extremity());
            assert_eq!(f.current_groups(), w.current_groups());
            assert_eq!(f.term_source(), w.term_source());
            let scored: Vec<(CommentId, u64)> = w
                .scored()
                .map(|(id, s)| (id, s.weight().get().to_bits()))
                .collect();
            let read_scored: Vec<(CommentId, u64)> = f
                .scored()
                .iter()
                .map(|(id, x)| (*id, x.to_bits()))
                .collect();
            assert_eq!(read_scored, scored);
            assert_eq!(f.unscored(), w.unscored().collect::<Vec<_>>());
            assert_eq!(f.excluded(), w.excluded().collect::<Vec<_>>());
            assert_eq!(f.meta(), plan.meta_ids().collect::<Vec<_>>());
            // What the plan excludes, the parts exclude.
            let exclude = f.params().base().base().meta_policy() == MetaPolicy::Exclude;
            for &t in &c.tids {
                let id = CommentId::new(t as u32);
                let parts = (exclude && f.meta().contains(&id)) || f.excluded().contains(&id);
                assert_eq!(parts, plan.excludes(id));
                assert_eq!(f.excludes(id), plan.excludes(id));
            }
        }
    }
    // A constructed conversation with meta comments under exclude has some.
    let c = &convos()[0];
    let built = build(&c.value, &floor(MetaPolicy::Exclude, 0.1));
    let read = StoredPlan::read(&built.to_stored()).unwrap();
    assert!(!read.floor().unwrap().meta().is_empty());
}

// The layout, written out by hand from the README, so a test holds the
// format to its description.

fn header(plain: &str, digest_of: &str, kind: u8, source: &str) -> Vec<u8> {
    let mut b = vec![STORED_FORMAT.len() as u8];
    b.extend_from_slice(STORED_FORMAT.as_bytes());
    b.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    b.extend_from_slice(plain.as_bytes());
    let digest: [u8; 32] = Sha256::digest(digest_of.as_bytes()).into();
    b.extend_from_slice(&digest);
    b.push(kind);
    b.extend_from_slice(&(source.len() as u32).to_be_bytes());
    b.extend_from_slice(source.as_bytes());
    b
}

/// One stored-map entry: id, tag, and for a number its 64 bits.
fn entry(id: u32, tag: u8, number: Option<f64>) -> Vec<u8> {
    let mut b = id.to_be_bytes().to_vec();
    b.push(tag);
    if let Some(x) = number {
        b.extend_from_slice(&x.to_bits().to_be_bytes());
    }
    b
}

fn stored_bytes(source: &str, map_source: &str, entries: &[Vec<u8>]) -> Vec<u8> {
    let plain = ParamSet::StoredWeights1.to_plain();
    let mut b = header(&plain, &plain, 0, source);
    b.push(1);
    b.extend_from_slice(&(map_source.len() as u32).to_be_bytes());
    b.extend_from_slice(map_source.as_bytes());
    b.push(0);
    b.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for e in entries {
        b.extend_from_slice(e);
    }
    b
}

fn tiny_stored() -> Plan {
    let mut v = tiny(&[]);
    v.as_object_mut().unwrap().insert(
        "comment-priorities".into(),
        json!({"10": 1.5, "20": null, "30": false}),
    );
    build(&v, &stored())
}

fn ids_bytes(ids: &[u32]) -> Vec<u8> {
    let mut b = (ids.len() as u32).to_be_bytes().to_vec();
    for id in ids {
        b.extend_from_slice(&id.to_be_bytes());
    }
    b
}

/// The floor's lists and the bytes around them, as a test edits them.
struct FloorParts {
    policy: u8,
    terms: Vec<String>,
    scored: Vec<(u32, f64)>,
    unscored: Vec<u32>,
    excluded: Vec<u32>,
    meta: Vec<u32>,
}

/// The parts the plan's own stored form holds.
fn floor_parts(plan: &Plan) -> FloorParts {
    let read = StoredPlan::read(&plan.to_stored()).unwrap();
    let f = read.floor().unwrap();
    let get = |l: &[CommentId]| l.iter().map(|i| i.get()).collect::<Vec<_>>();
    FloorParts {
        policy: 1,
        terms: vec![],
        scored: f.scored().iter().map(|(id, x)| (id.get(), *x)).collect(),
        unscored: get(f.unscored()),
        excluded: get(f.excluded()),
        meta: get(f.meta()),
    }
}

/// The floor written by hand from its parts, with the meta list given.
fn floor_bytes(plan: &Plan, meta: &[u32]) -> Vec<u8> {
    let mut p = floor_parts(plan);
    p.meta = meta.to_vec();
    floor_bytes_of(plan, &p)
}

/// The floor written by hand: the plan's header and sources, the parts given.
fn floor_bytes_of(plan: &Plan, p: &FloorParts) -> Vec<u8> {
    let read = StoredPlan::read(&plan.to_stored()).unwrap();
    let f = read.floor().unwrap();
    let plain = read.rule().to_plain();
    let mut b = header(&plain, &plain, 2, read.source().as_str());
    b.extend_from_slice(&f.floor_share().to_bits().to_be_bytes());
    let BaseCounts::Latest(s) = f.base_counts() else {
        panic!("lag-0")
    };
    b.push(p.policy);
    b.extend_from_slice(&(s.as_str().len() as u32).to_be_bytes());
    b.extend_from_slice(s.as_str().as_bytes());
    let text = |b: &mut Vec<u8>, s: &str| {
        b.extend_from_slice(&(s.len() as u32).to_be_bytes());
        b.extend_from_slice(s.as_bytes());
    };
    text(&mut b, f.current_extremity().as_str());
    for opt in [f.current_groups(), f.term_source()] {
        match opt {
            None => b.push(0),
            Some(s) => {
                b.push(1);
                text(&mut b, s.as_str());
            }
        }
    }
    b.extend_from_slice(&(p.terms.len() as u32).to_be_bytes());
    for t in &p.terms {
        text(&mut b, t);
    }
    b.extend_from_slice(&(p.scored.len() as u32).to_be_bytes());
    for (id, x) in &p.scored {
        b.extend_from_slice(&id.to_be_bytes());
        b.extend_from_slice(&x.to_bits().to_be_bytes());
    }
    b.extend_from_slice(&ids_bytes(&p.unscored));
    b.extend_from_slice(&ids_bytes(&p.excluded));
    b.extend_from_slice(&ids_bytes(&p.meta));
    b
}

/// Bytes that are not the one canonical form of a plan are refused, never
/// repaired.
#[test]
fn read_refuses_non_canonical_bytes() {
    let plan = tiny_stored();
    let source = plan.source().as_str().to_string();
    let map_source = plan.stored().unwrap().source().as_str().to_string();
    let good = [
        entry(10, 0, Some(1.5)),
        entry(20, 1, None),
        entry(30, 2, None),
    ];
    // The hand-written layout is the writer's.
    let canonical = stored_bytes(&source, &map_source, &good);
    assert_eq!(plan.to_stored(), canonical);
    assert!(StoredPlan::read(&canonical).is_ok());
    let refused = |b: &[u8]| StoredPlan::read(b).unwrap_err();

    // An unknown format name, and none at all.
    let mut other = canonical.clone();
    other[STORED_FORMAT.len()] = b'2';
    assert_eq!(refused(&other), StoredRefusal::UnknownFormat);
    assert_eq!(refused(&[]), StoredRefusal::UnknownFormat);
    assert_eq!(refused(b"\x05abc"), StoredRefusal::UnknownFormat);
    // Ids out of order, and a duplicate id.
    let swapped = [good[1].clone(), good[0].clone(), good[2].clone()];
    assert_eq!(
        refused(&stored_bytes(&source, &map_source, &swapped)),
        StoredRefusal::OutOfOrder
    );
    let twice = [good[0].clone(), entry(10, 1, None), good[2].clone()];
    assert_eq!(
        refused(&stored_bytes(&source, &map_source, &twice)),
        StoredRefusal::DuplicateId
    );
    // An unknown weight tag, presence byte and provenance.
    let tag = [good[0].clone(), entry(20, 3, None)];
    assert_eq!(
        refused(&stored_bytes(&source, &map_source, &tag)),
        StoredRefusal::UnknownTag
    );
    let stored_plain = ParamSet::StoredWeights1.to_plain();
    let presence = header(&stored_plain, &stored_plain, 0, &source).len();
    assert_eq!(canonical[presence], 1);
    let mut b = canonical.clone();
    b[presence] = 2;
    assert_eq!(refused(&b), StoredRefusal::UnknownTag);
    let mut b = canonical.clone();
    b[presence + 1 + 4 + map_source.len()] = 0xff;
    assert_eq!(refused(&b), StoredRefusal::UnsupportedProvenance);
    // A weight that is not finite.
    let nan = [entry(10, 0, Some(f64::NAN))];
    assert_eq!(
        refused(&stored_bytes(&source, &map_source, &nan)),
        StoredRefusal::InvalidWeight
    );
    // Truncated anywhere, and trailing bytes.
    for cut in 1..canonical.len() {
        let r = refused(&canonical[..cut]);
        assert!(
            r == StoredRefusal::Truncated || r == StoredRefusal::UnknownFormat,
            "cut at {cut}: {r:?}"
        );
    }
    let mut long = canonical.clone();
    long.push(0);
    assert_eq!(refused(&long), StoredRefusal::TrailingBytes);
    // A count larger than the bytes left is refused before anything is
    // allocated for it.
    let mut huge = stored_bytes(&source, &map_source, &[]);
    let at = huge.len() - 4;
    huge[at..].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(refused(&huge), StoredRefusal::Truncated);
    // An unknown variant byte.
    let plain = ParamSet::StoredWeights1.to_plain();
    let kind_at = 1 + STORED_FORMAT.len() + 4 + plain.len() + 32;
    let mut b = canonical.clone();
    b[kind_at] = 9;
    assert_eq!(refused(&b), StoredRefusal::UnknownKind);
    // A source id the library does not admit (too long).
    let long_source = "s".repeat(4096);
    assert_eq!(
        refused(&stored_bytes(&long_source, &map_source, &good)),
        StoredRefusal::InvalidSource
    );

    // The floor: a set member listed twice, and out of order.
    let floor_plan = build(&tiny(&[10, 30]), &floor(MetaPolicy::Exclude, 0.1));
    let meta: Vec<u32> = StoredPlan::read(&floor_plan.to_stored())
        .unwrap()
        .floor()
        .unwrap()
        .meta()
        .iter()
        .map(|i| i.get())
        .collect();
    assert_eq!(meta, [10, 30]);
    assert_eq!(floor_bytes(&floor_plan, &meta), floor_plan.to_stored());
    assert_eq!(
        refused(&floor_bytes(&floor_plan, &[10, 10, 30])),
        StoredRefusal::DuplicateId
    );
    assert_eq!(
        refused(&floor_bytes(&floor_plan, &[30, 10])),
        StoredRefusal::OutOfOrder
    );
}

/// The digest must be the SHA-256 of the rule text stored with it, and the
/// variant must be the rule's.
#[test]
fn read_refuses_a_rule_digest_that_is_not_its_rule() {
    let plan = tiny_stored();
    let source = plan.source().as_str();
    let stored_plain = ParamSet::StoredWeights1.to_plain();
    let uniform_plain = ParamSet::Uniform1.to_plain();
    // The uniform plan with the stored-weights rule's digest.
    let b = header(&uniform_plain, &stored_plain, 1, source);
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::RuleDigestMismatch
    );
    // A digest cut from one valid plan pasted onto another.
    let mut b = plan.to_stored();
    let at = 1 + STORED_FORMAT.len() + 4 + stored_plain.len();
    let other: [u8; 32] = Sha256::digest(uniform_plain.as_bytes()).into();
    b[at..at + 32].copy_from_slice(&other);
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::RuleDigestMismatch
    );
    // The right digest, the wrong variant.
    let b = header(&uniform_plain, &uniform_plain, 0, source);
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::KindNotRule
    );
    assert!(StoredPlan::read(&header(&uniform_plain, &uniform_plain, 1, source)).is_ok());
    // A rule text in another spelling, with its own digest: refused as a rule.
    let spaced = uniform_plain.replace(",", ", ");
    let b = header(&spaced, &spaced, 1, source);
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::InvalidRule
    );
    // A rule this crate does not build.
    let other_rule =
        ParamSet::default_for(polis_routing_equation::RuleId::SymmetricGic2).to_plain();
    let b = header(&other_rule, &other_rule, 2, source);
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::InvalidRule
    );
    // A floor whose share is not its rule's.
    let floor_plan = build(&tiny(&[10]), &floor(MetaPolicy::Exclude, 0.1));
    let mut b = floor_plan.to_stored();
    let plain = floor(MetaPolicy::Exclude, 0.1).to_plain();
    let share_at =
        1 + STORED_FORMAT.len() + 4 + plain.len() + 32 + 1 + 4 + floor_plan.source().as_str().len();
    b[share_at + 7] ^= 1;
    assert_eq!(
        StoredPlan::read(&b).unwrap_err(),
        StoredRefusal::FloorShareMismatch
    );
}

/// The plan read back charges what the built plan charges.
#[test]
fn read_plan_charged_bytes_equal_the_built_plans() {
    for c in convos() {
        for config in simple_configs() {
            let built = build(&c.value, &config);
            let read = StoredPlan::read(&built.to_stored()).unwrap();
            assert_eq!(read.plan().unwrap().charged_bytes(), built.charged_bytes());
            for n in [0, 1, 10, 1000] {
                assert_eq!(
                    read.plan().unwrap().draw_reservation(n),
                    built.draw_reservation(n)
                );
            }
        }
    }
}

/// Thirteen bytes per stored number, five per null or false, four per set
/// member, twelve per scored floor comment, plus the header.
#[test]
fn stored_size_is_linear_in_comments() {
    let sized = |n: u32| {
        let mut v = tiny(&[]);
        let map: serde_json::Map<String, Value> = (0..n)
            .map(|i| (i.to_string(), json!(1.0 + f64::from(i))))
            .collect();
        v.as_object_mut()
            .unwrap()
            .insert("comment-priorities".into(), Value::Object(map));
        build(&v, &stored()).to_stored().len()
    };
    let base = sized(0);
    for n in [1u32, 7, 100, 1000] {
        assert_eq!(sized(n) - base, 13 * n as usize);
    }
    let plan = tiny_stored();
    let source = plan.source().as_str().to_string();
    let map_source = plan.stored().unwrap().source().as_str().to_string();
    let nulls: Vec<Vec<u8>> = (0..50).map(|i| entry(i, 1, None)).collect();
    assert_eq!(
        stored_bytes(&source, &map_source, &nulls).len()
            - stored_bytes(&source, &map_source, &[]).len(),
        5 * 50
    );
    // The floor: each meta member is four bytes.
    let floor_plan = build(&tiny(&[10, 30]), &floor(MetaPolicy::Exclude, 0.1));
    assert_eq!(
        floor_bytes(&floor_plan, &[10, 30]).len() - floor_bytes(&floor_plan, &[10]).len(),
        4
    );
    // The header of the simple variants: the format name, the rule text and
    // its digest, the variant byte and the source id.
    let uniform_plan = build(&tiny(&[]), &uniform());
    let plain = ParamSet::Uniform1.to_plain();
    assert_eq!(
        uniform_plan.to_stored().len(),
        1 + STORED_FORMAT.len()
            + 4
            + plain.len()
            + 32
            + 1
            + 4
            + uniform_plan.source().as_str().len()
    );
}

/// The stored form holds comment ids and source ids, never a participant id:
/// two conversations that differ only in which participants are in each
/// group store the same parts, and every id read back is a comment id.
#[test]
fn stored_form_holds_no_participant_id() {
    let c = conversation(3, 50, 3, 4, 2, Priorities::Mixed);
    let mut renumbered = c.value.clone();
    let members = renumbered["base-clusters"]["members"]
        .as_array_mut()
        .unwrap();
    for list in members.iter_mut() {
        for m in list.as_array_mut().unwrap() {
            *m = json!(m.as_u64().unwrap() + 500);
        }
    }
    let comments: Vec<CommentId> = c
        .tids
        .iter()
        .chain(&c.meta)
        .map(|t| CommentId::new(*t as u32))
        .collect();
    for config in [stored(), uniform(), floor(MetaPolicy::Exclude, 0.1)] {
        let a = StoredPlan::read(&build(&c.value, &config).to_stored()).unwrap();
        let b = StoredPlan::read(&build(&renumbered, &config).to_stored()).unwrap();
        // The source ids differ (they digest the bytes read); nothing else.
        assert_ne!(a.source(), b.source());
        if let (Some(x), Some(y)) = (a.floor(), b.floor()) {
            assert_eq!(x.scored(), y.scored());
            assert_eq!(x.unscored(), y.unscored());
            assert_eq!(x.excluded(), y.excluded());
            assert_eq!(x.meta(), y.meta());
            for id in x
                .scored()
                .iter()
                .map(|(i, _)| i)
                .chain(x.unscored())
                .chain(x.excluded())
                .chain(x.meta())
            {
                assert!(comments.contains(id));
            }
        }
        if let (Some(x), Some(y)) = (a.plan(), b.plan()) {
            assert_eq!(x.kind(), y.kind());
            if let (Some(m), Some(n)) = (x.stored(), y.stored()) {
                let me: Vec<_> = m.entries().collect();
                assert_eq!(me, n.entries().collect::<Vec<_>>());
                assert!(me.iter().all(|(id, _)| comments.contains(id)));
            }
        }
    }
}

/// The reader evaluates no rule: its source names no projection, no frame
/// read, no plan build and none of the equation crate's evaluation, so the
/// file can move whole to a crate that holds only the draw.
#[test]
fn stored_reader_names_no_evaluation_item() {
    let source = include_str!("../src/stored.rs");
    for name in [
        "Projection",
        "frames",
        "Frames",
        "Plan::build",
        "needs(",
        "historical",
        "Historical",
        "symmetric_",
        "corrected::",
        "CorrectedWeights::",
        "consensus(",
        "importance",
        "latest::",
        "latest_counts",
        "from_latest",
        "LatestCountFrame",
        "issue217",
        "with_term",
    ] {
        assert!(!source.contains(name), "src/stored.rs names {name}");
    }
}

/// The rule digest has one definition, `RuleConfig::digest`: the SHA-256 of
/// the canonical text alone. The writer stores it and the reader yields it.
#[test]
fn rule_digest_is_the_sha256_of_the_rule_text_alone() {
    let c = &convos()[0];
    for config in simple_configs().into_iter().chain(floor_configs()) {
        let plain = config.to_plain();
        assert!(plain.len() * 4 < MAX_STORED_RULE_TEXT, "{plain}");
        let expected: [u8; 32] = Sha256::digest(plain.as_bytes()).into();
        assert_eq!(config.digest(), expected);
        let bytes = build(&c.value, &config).to_stored();
        let at = 1 + STORED_FORMAT.len() + 4 + plain.len();
        assert_eq!(bytes[at..at + 32], expected);
        assert_eq!(StoredPlan::read(&bytes).unwrap().rule_digest(), &expected);
    }
}

fn ascending(from: u32, n: usize) -> Vec<u32> {
    (from..).take(n).collect()
}

/// Nothing larger than a build makes is read: bytes past
/// `MAX_STORED_BYTES`, a map past `MAX_PLAN_CANDIDATES`, a floor whose
/// comments together pass its bound (`MAX_EXCLUDE_META_COMMENTS` under
/// exclude), or meta ids past `MAX_PLAN_CANDIDATES`; each bound itself is
/// read.
#[test]
fn read_refuses_more_than_a_build_makes() {
    let refused = |b: &[u8]| StoredPlan::read(b).unwrap_err();
    assert_eq!(StoredRefusal::TooLarge.name(), "too_large");

    // The whole length, before anything else.
    let plan = tiny_stored();
    let mut long = plan.to_stored();
    long.resize(MAX_STORED_BYTES + 1, 0);
    assert_eq!(refused(&long), StoredRefusal::TooLarge);

    // A rule text past its bound.
    let source = plan.source().as_str().to_string();
    let plain = "x".repeat(MAX_STORED_RULE_TEXT + 1);
    let mut b = header(&plain, &plain, 0, &source);
    b.push(0);
    assert_eq!(refused(&b), StoredRefusal::TooLarge);

    // The stored map: the bound read, one more refused, and the bound's
    // longest form within `MAX_STORED_BYTES`.
    let map_source = plan.stored().unwrap().source().as_str().to_string();
    let numbers: Vec<Vec<u8>> = ascending(1, MAX_PLAN_CANDIDATES)
        .into_iter()
        .map(|id| entry(id, 0, Some(1.0)))
        .collect();
    let full = stored_bytes(&source, &map_source, &numbers);
    assert!(full.len() <= MAX_STORED_BYTES);
    assert!(StoredPlan::read(&full).is_ok());
    let nulls: Vec<Vec<u8>> = ascending(1, MAX_PLAN_CANDIDATES + 1)
        .into_iter()
        .map(|id| entry(id, 1, None))
        .collect();
    assert_eq!(
        refused(&stored_bytes(&source, &map_source, &nulls)),
        StoredRefusal::TooLarge
    );

    let c = &convos()[0];
    let [exclude, fixed] = floor_configs();
    for (config, bound) in [
        (fixed, MAX_PLAN_CANDIDATES),
        (exclude, MAX_EXCLUDE_META_COMMENTS),
    ] {
        let plan = build(&c.value, &config);
        let empty = || FloorParts {
            scored: vec![],
            unscored: vec![],
            excluded: vec![],
            meta: vec![],
            ..floor_parts(&plan)
        };
        // The bound in each list alone and split across the three is read;
        // one more is refused.
        for (scored, unscored, excluded) in [
            (bound, 0, 0),
            (0, bound, 0),
            (0, 0, bound),
            (bound / 2, bound / 4, bound - bound / 2 - bound / 4),
        ] {
            let mut p = empty();
            p.scored = ascending(1, scored)
                .into_iter()
                .map(|id| (id, 0.5))
                .collect();
            p.unscored = ascending(1_000_000, unscored);
            p.excluded = ascending(2_000_000, excluded);
            assert!(StoredPlan::read(&floor_bytes_of(&plan, &p)).is_ok());
            if excluded > 0 {
                p.excluded.push(3_000_000);
            } else if unscored > 0 {
                p.unscored.push(3_000_000);
            } else {
                p.scored.push((3_000_000, 0.5));
            }
            assert_eq!(refused(&floor_bytes_of(&plan, &p)), StoredRefusal::TooLarge);
        }
        // Meta ids: `MAX_PLAN_CANDIDATES` under either policy (a build
        // bounds them by the source alone), one more refused.
        let mut p = empty();
        p.meta = ascending(1, MAX_PLAN_CANDIDATES);
        assert!(StoredPlan::read(&floor_bytes_of(&plan, &p)).is_ok());
        p.meta.push(5_000_000);
        assert_eq!(refused(&floor_bytes_of(&plan, &p)), StoredRefusal::TooLarge);
    }

    // The floor's longest form: every comment scored and every meta id,
    // within `MAX_STORED_BYTES`.
    let plan = build(&c.value, &floor_configs()[1]);
    let mut p = floor_parts(&plan);
    p.scored = ascending(1, MAX_PLAN_CANDIDATES)
        .into_iter()
        .map(|id| (id, 0.5))
        .collect();
    p.unscored = vec![];
    p.excluded = vec![];
    p.meta = ascending(1, MAX_PLAN_CANDIDATES);
    let longest = floor_bytes_of(&plan, &p);
    assert!(longest.len() <= MAX_STORED_BYTES);
    assert!(StoredPlan::read(&longest).is_ok());

    // The bound the size assumes for a source id is the library's.
    assert!(SourceId::new("s".repeat(128)).is_ok());
    assert!(SourceId::new("s".repeat(129)).is_err());
    // The README states the largest stored form.
    assert_eq!(MAX_STORED_BYTES, 644_846);
}

/// The refusals the other tests do not reach: a text that is not UTF-8,
/// base counts under the other policy, a term, overlapping sets, and a floor
/// weight outside the library's range.
#[test]
fn read_refuses_the_remaining_reasons() {
    let refused = |b: &[u8]| StoredPlan::read(b).unwrap_err();

    // A source id that is not UTF-8.
    let plan = tiny_stored();
    let source = plan.source().as_str().to_string();
    let plain = ParamSet::StoredWeights1.to_plain();
    let mut b = plan.to_stored();
    let at = header(&plain, &plain, 0, &source).len() - source.len();
    b[at] = 0xff;
    assert_eq!(refused(&b), StoredRefusal::NotUtf8);

    let c = &convos()[0];
    let plan = build(&c.value, &floor_configs()[1]);
    let base = || floor_parts(&plan);
    assert!(StoredPlan::read(&floor_bytes_of(&plan, &base())).is_ok());

    // Base counts under `lag-1`.
    let mut p = base();
    p.policy = 0;
    assert_eq!(
        refused(&floor_bytes_of(&plan, &p)),
        StoredRefusal::BaseCountsMismatch
    );

    // One term.
    let mut p = base();
    p.terms = vec!["importance".into()];
    assert_eq!(refused(&floor_bytes_of(&plan, &p)), StoredRefusal::Terms);

    // An id both scored and excluded, both scored and unscored, both
    // unscored and excluded.
    for (scored, unscored, excluded) in [
        (vec![7], vec![], vec![7]),
        (vec![7], vec![7], vec![]),
        (vec![], vec![7], vec![7]),
    ] {
        let p = FloorParts {
            scored: scored.into_iter().map(|id| (id, 0.5)).collect(),
            unscored,
            excluded,
            ..base()
        };
        assert_eq!(
            refused(&floor_bytes_of(&plan, &p)),
            StoredRefusal::OverlappingSets
        );
    }

    // A scored weight above the ceiling, negative, and not finite; the
    // ceiling itself and zero are read.
    for (weight, ok) in [
        (WEIGHT_CEILING * 10.0, false),
        (-1.0, false),
        (f64::NAN, false),
        (WEIGHT_CEILING, true),
        (0.0, true),
    ] {
        let p = FloorParts {
            scored: vec![(7, weight)],
            unscored: vec![],
            excluded: vec![],
            ..base()
        };
        let read = StoredPlan::read(&floor_bytes_of(&plan, &p));
        if ok {
            assert!(read.is_ok(), "{weight}");
        } else {
            assert_eq!(read.unwrap_err(), StoredRefusal::InvalidWeight, "{weight}");
        }
    }
}

// Re-encode the original stored bits directly. This check does not depend
// on the local platform's floating-point math when building a new score.
#[test]
fn every_committed_original_plan_reencodes_byte_for_byte() {
    let fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../polis-routing-draw/tests/fixtures/stored-draws-1.json"
    ))
    .unwrap();
    let plans = fixture["plans"].as_array().unwrap();
    assert_eq!(plans.len(), 6);
    for plan in plans {
        let (pairs, rest) = plan["stored"].as_str().unwrap().as_bytes().as_chunks::<2>();
        assert!(rest.is_empty());
        let bytes: Vec<u8> = pairs
            .iter()
            .map(|s| u8::from_str_radix(std::str::from_utf8(s).unwrap(), 16).unwrap())
            .collect();
        assert_eq!(StoredPlan::read(&bytes).unwrap().to_stored(), bytes);
    }
}
