//! Paired plans over constructed scores, with an independent wire layout
//! and a hand-counted lottery at each side of the cutoff.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

mod support;

use polis_routing_draw::{
    DivisiveGicParams, DivisiveGicSettings, MAX_PREFETCH_BYTES, MAX_READ_PEAK_BYTES, ParamSet,
    WEIGHT_CEILING,
};
use polis_routing_plan::{
    Column, CommentId, Fallback, MAX_PAIR_BYTES, MAX_PLAN_CANDIDATES, MAX_STORED_BYTES, PairDraw,
    PairPlan, SourceId, StoredPair, StoredPlan, StoredRefusal,
};
use sha2::{Digest, Sha256};
use support::{LARGEST_BELOW_ONE, XorShift};

// Two entry tickets keep the hand-counted intervals exact.
fn configured() -> DivisiveGicParams {
    DivisiveGicParams::new(DivisiveGicSettings {
        w: 2.0,
        ..DivisiveGicParams::default().settings()
    })
    .unwrap()
}

fn rule() -> String {
    ParamSet::DivisiveGic1(configured()).to_plain()
}

fn source() -> SourceId {
    SourceId::new("example-capture").unwrap()
}

const ROWS: [(CommentId, f64, f64); 3] = [
    (CommentId::new(3), 5.0, 1.0),
    (CommentId::new(7), 49.0, 2.5),
    (CommentId::new(9), 1.0, 5.0),
];

fn plan() -> PairPlan {
    PairPlan::build(&configured(), &source(), &ROWS).unwrap()
}

fn bytes(plain: &str) -> Vec<u8> {
    let mut b = b"\x15routing-plan-stored/2".to_vec();
    b.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    b.extend_from_slice(plain.as_bytes());
    b.extend_from_slice(&Sha256::digest(plain.as_bytes()));
    b.extend_from_slice(b"\x03\x00\x00\x00\x0fexample-capture");
    b.extend_from_slice(&3u32.to_be_bytes());
    for (id, x, y) in ROWS {
        b.extend_from_slice(&id.get().to_be_bytes());
        b.extend_from_slice(&x.to_be_bytes());
        b.extend_from_slice(&y.to_be_bytes());
    }
    b
}

#[test]
fn paired_bytes_have_only_the_header_count_and_ordered_pairs() {
    let built = plan();
    let expected = bytes(&rule());
    assert_eq!(built.stored_len(), expected.len());
    assert_eq!(built.to_stored(), expected);
    let read = PairPlan::read(&expected, &source(), &configured()).unwrap();
    assert_eq!(read, built);
    assert_eq!(read.to_stored(), expected);
    assert_eq!(
        read.pair()
            .scores()
            .iter()
            .map(|&(id, pair)| (id, pair.early(), pair.later()))
            .collect::<Vec<_>>(),
        ROWS
    );
    assert_eq!(read.pair().source(), &source());
    assert_eq!(read.pair().plain(), rule());
    assert_eq!(
        read.pair().rule_digest().as_slice(),
        Sha256::digest(rule()).as_slice()
    );
    assert_eq!(
        StoredPlan::read(&expected).unwrap_err(),
        StoredRefusal::UnknownFormat
    );
}

fn same_draw(a: &PairDraw, b: &PairDraw) {
    assert_eq!(a, b);
    assert_eq!(a.probability().to_bits(), b.probability().to_bits());
    assert_eq!(a.pick().random_n().to_bits(), b.pick().random_n().to_bits());
    assert_eq!(a.pick().total().to_bits(), b.pick().total().to_bits());
}

#[test]
fn grouped_counts_give_the_hand_calculated_chances_before_and_at_the_cutoff() {
    use polis_routing_plan::{
        BuildRefusal, Counts, CurrentGroupFrame, DivisiveGicInputs, GroupId, MetaComments,
        RuleConfig,
    };

    let plain = DivisiveGicParams::default().to_plain();
    let ParamSet::DivisiveGic1(params) = ParamSet::from_plain(&plain).unwrap() else {
        panic!("expected paired parameters");
    };
    assert_eq!(
        RuleConfig::parse(&plain, Some("base-counts:lag-0")),
        Err(BuildRefusal::Unsupported)
    );
    let [a, b] = [GroupId::new(2), GroupId::new(5)];
    let [split, shared] = [CommentId::new(3), CommentId::new(9)];
    let groups = CurrentGroupFrame::new(
        source(),
        [(a, 2), (b, 2)],
        [
            (a, split, Counts::new(2, 0, 0)),
            (b, split, Counts::new(0, 2, 0)),
            (a, shared, Counts::new(2, 0, 0)),
            (b, shared, Counts::new(2, 0, 0)),
        ],
        Some(4),
    )
    .unwrap();
    // The other eight visible comments have no group counts. Only the
    // two supplied candidates take part in either draw.
    let visible: Vec<_> = (1..=10).map(CommentId::new).collect();
    let inputs = DivisiveGicInputs {
        visible: &visible,
        metadata: &MetaComments::none(),
        groups: &groups,
        pooled: None,
        components: None,
        marks: &[],
        neighbours: None,
    };
    let built = PairPlan::from_counts(&params, &inputs).unwrap();
    let bytes = built.to_stored();
    let read = PairPlan::read(&bytes, &source(), &params).unwrap();
    assert_eq!(read, built);
    assert_eq!(read.pair().plain(), plain);
    assert_eq!(read.to_stored(), bytes);
    assert_eq!(read.pair().scores().len(), visible.len());

    // Each side share is 3/4, so P = 13/16. The two comments have
    // X = 1/2 and 0, then Y = sqrt(3)/4 and 3/4. Neither has marks.
    let early = [13.0 / 16.0, 13.0 / 32.0];
    let later = [13.0 * (2.0 + 3.0_f64.sqrt()) / 64.0, 65.0 / 64.0];
    for (i, id) in [split, shared].into_iter().enumerate() {
        let tickets = read.pair().tickets(id).unwrap();
        assert_eq!(tickets.early(), early[i]);
        assert!((tickets.later() - later[i]).abs() < 1e-12);
    }
    for (stage, column, first) in [
        (7, Column::Early, 2.0 / 3.0),
        (
            8,
            Column::Later,
            (2.0 + 3.0_f64.sqrt()) / (7.0 + 3.0_f64.sqrt()),
        ),
    ] {
        for unit in [0.0, 0.5, 0.9] {
            let draw = read.draw(&[3, 9], unit, Some(stage)).unwrap();
            same_draw(&draw, &built.draw(&[3, 9], unit, Some(stage)).unwrap());
            let (tid, chance) = if unit < first {
                (3, first)
            } else {
                (9, 1.0 - first)
            };
            assert_eq!((draw.column(), draw.tid()), (column, tid));
            assert!((draw.probability() - chance).abs() < 1e-12);
        }
    }
}

#[test]
fn paired_reader_refuses_replay_only_extremity_even_with_a_matching_digest() {
    use polis_routing_draw::params::EarlyTerm;
    let params = DivisiveGicParams::new(DivisiveGicSettings {
        early: EarlyTerm::Extremity { n: 2, r: 1.0 },
        ..configured().settings()
    })
    .unwrap();
    let plain = params.to_plain();
    let read = |text: &str| PairPlan::read(&bytes(text), &source(), &params);
    assert_eq!(read(&plain).unwrap().to_stored(), bytes(&plain));
    for (n, r) in [(1, 1.0), (3, 1.0), (4, 1.0), (2, 0.125), (2, 8.0)] {
        let bad = plain.replace(r#""n":2,"r":1.0"#, &format!(r#""n":{n},"r":{r:?}"#));
        assert!(DivisiveGicParams::from_plain(&bad).is_err());
        assert_eq!(read(&bad), Err(StoredRefusal::InvalidRule));
    }
}

#[test]
fn paired_header_binds_the_early_form_component_count_and_scale() {
    use polis_routing_draw::params::EarlyTerm;
    use polis_routing_equation::replay_divisive_gic_1;
    use polis_routing_plan::{Counts, CurrentGroupFrame, DivisiveGicInputs, GroupId, MetaComments};
    let [a, b] = [CommentId::new(3), CommentId::new(9)];
    let g = GroupId::new(4);
    let groups =
        CurrentGroupFrame::new(source(), [(g, 4)], [(g, a, Counts::new(1, 1, 0))], Some(4))
            .unwrap();
    let map = DivisiveGicInputs::component_frame(
        source(),
        4,
        vec![b, a],
        vec![vec![0.0, 1.0], vec![1.0, 0.0]],
    )
    .unwrap();
    let inputs = DivisiveGicInputs {
        visible: &[a, b],
        metadata: &MetaComments::none(),
        groups: &groups,
        pooled: None,
        marks: &[],
        neighbours: None,
        components: map.as_ref(),
    };
    let one = DivisiveGicSettings {
        early: EarlyTerm::Extremity { n: 1, r: 1.0 },
        ..configured().settings()
    };
    one.validate_replay().unwrap();
    assert_eq!(DivisiveGicParams::new(one).unwrap_err().name, "n");
    let replay = replay_divisive_gic_1(&one, &inputs).unwrap();
    assert_eq!(replay[0].0, a);
    assert_eq!(replay[0].1.early(), (13.0 / 16.0) * (0.5 + 0.5));
    let invalid = bytes(&rule().replace(r#""spread""#, r#"{"extremity":{"n":1,"r":1.0}}"#));

    let rules = [
        EarlyTerm::Spread,
        EarlyTerm::Extremity { n: 2, r: 1.0 },
        EarlyTerm::Extremity { n: 2, r: 2.0 },
        EarlyTerm::Extremity { n: 2, r: 4.0 },
    ]
    .map(|early| {
        DivisiveGicParams::new(DivisiveGicSettings {
            early,
            ..configured().settings()
        })
        .unwrap()
    });
    for (p, x) in rules.iter().zip([1.0, 0.5, 1.0 / 3.0, 1.0 / 5.0]) {
        assert_eq!(
            StoredPair::read(&invalid, &source(), p),
            Err(StoredRefusal::InvalidRule)
        );
        let validated = DivisiveGicParams::from_plain(&p.to_plain()).unwrap();
        let built = PairPlan::from_counts(&validated, &inputs).unwrap();
        let bytes = built.to_stored();
        let read = PairPlan::read(&bytes, &source(), p).unwrap();
        assert_eq!(read, built);
        assert_eq!(read.to_stored(), bytes);
        assert_eq!(read.pair().plain(), p.to_plain());
        assert_eq!(
            read.pair().scores(),
            replay_divisive_gic_1(&p.settings(), &inputs).unwrap()
        );
        let scored = read.pair().tickets(a).unwrap();
        assert_eq!(scored.early(), (13.0 / 16.0) * (0.5 + x));
        assert_eq!(scored.later().to_bits(), replay[0].1.later().to_bits());
        for other in rules.iter().filter(|other| *other != p) {
            assert_eq!(
                StoredPair::read(&bytes, &source(), other),
                Err(StoredRefusal::InvalidRule)
            );
        }
        for stage in [7, 8] {
            let entry = read.draw(&[77], 0.0, Some(stage)).unwrap();
            assert_eq!(entry.pick().total(), p.w());
        }
    }
}

#[test]
fn stage_switches_once_and_only_candidates_get_intervals() {
    let built = plan();
    let read = StoredPair::read(&built.to_stored(), &source(), &configured()).unwrap();
    let mut rng = XorShift(53);
    // In this order the first two boundaries are 1/8 and 3/8 early,
    // 5/8 and 7/8 later. The unknown id receives two tickets either way.
    let ids = [9, 77, 3];
    let mut units = vec![-0.0, 0.0, LARGEST_BELOW_ONE];
    for u in [0.125_f64, 0.375, 0.625, 0.875] {
        units.extend([u.next_down(), u, u.next_up()]);
    }
    units.extend((0..10_000).map(|_| rng.unit()));
    for (stage, column, first) in [
        (0, Column::Early, 1.0_f64),
        (7, Column::Early, 1.0),
        (8, Column::Later, 5.0),
        (i64::MAX, Column::Later, 5.0),
    ] {
        for &unit in &units {
            let a = built.draw(&ids, unit, Some(stage)).unwrap();
            let b = read.draw(&ids, unit, Some(stage)).unwrap();
            same_draw(&a, &b);
            let (index, weight) = if unit < first / 8.0 {
                (0, first)
            } else if unit < (first + 2.0) / 8.0 {
                (1, 2.0)
            } else {
                (2, 6.0 - first)
            };
            assert_eq!(a.tid(), ids[index]);
            assert_eq!(a.column(), column);
            assert_eq!(a.pick().index(), index);
            assert_eq!(a.probability().to_bits(), (weight / 8.0).to_bits());
            assert_eq!(a.pick().total(), 8.0);
            assert_eq!(a.candidate_count(), ids.len());
            assert_eq!(a.source(), read.source());
            assert_eq!(a.rule_digest(), read.rule_digest());
        }
    }
    let empty = PairPlan::build(&configured(), &source(), &[]).unwrap();
    let empty = StoredPair::read(&empty.to_stored(), &source(), &configured()).unwrap();
    let last = empty.draw(&[95], LARGEST_BELOW_ONE, Some(0)).unwrap();
    assert_eq!(
        (last.tid(), last.probability(), last.pick().total()),
        (95, 1.0, 2.0)
    );
}

#[test]
fn rule_sets_cutoff_and_entry_and_candidate_order_sets_sum_bits() {
    let params = DivisiveGicParams::new(DivisiveGicSettings {
        h: 4,
        w: 0.5,
        ..configured().settings()
    })
    .unwrap();
    let scores = [
        (CommentId::new(3), 0.1, 1.0),
        (CommentId::new(7), 0.2, 2.0),
        (CommentId::new(9), 0.3, 3.0),
    ];
    let built = PairPlan::build(&params, &source(), &scores).unwrap();
    let output = built.to_stored();
    assert_eq!(
        StoredPair::read(&output, &source(), &configured()),
        Err(StoredRefusal::InvalidRule)
    );
    let read = StoredPair::read(&output, &source(), &params).unwrap();
    let draw = |ids: &[i32], stage| {
        let a = built.draw(ids, 0.0, Some(stage)).unwrap();
        same_draw(&a, &read.draw(ids, 0.0, Some(stage)).unwrap());
        a
    };
    let forward = draw(&[3, 7, 9], 3);
    let reverse = draw(&[9, 7, 3], 3);
    assert_eq!(
        forward.pick().total().to_bits(),
        0.6_f64.next_up().to_bits()
    );
    assert_eq!(reverse.pick().total().to_bits(), 0.6_f64.to_bits());
    assert_ne!(
        forward.candidate_order_digest(),
        reverse.candidate_order_digest()
    );
    assert_eq!((forward.tid(), reverse.tid()), (3, 9));
    let later = draw(&[77, 3], 4);
    assert_eq!(later.column(), Column::Later);
    assert_eq!(later.pick().total(), 1.5);
    assert_eq!(later.probability().to_bits(), (0.5_f64 / 1.5).to_bits());
}

#[test]
fn paired_draw_refusals_match_after_read() {
    let built = plan();
    let read = StoredPair::read(&built.to_stored(), &source(), &configured()).unwrap();
    let refuse = |ids: &[i32], unit, stage, why| {
        assert_eq!(built.draw(ids, unit, stage), Err(why));
        assert_eq!(read.draw(ids, unit, stage), Err(why));
    };
    for unit in [0.0, 0.5, LARGEST_BELOW_ONE] {
        for stage in [None, Some(-2)] {
            refuse(&[9], unit, stage, Fallback::MissingStage);
        }
        for n in [Some(7), Some(8)] {
            refuse(&[], unit, n, Fallback::Empty);
            refuse(&[9, -2], unit, n, Fallback::InvalidCandidateId);
            refuse(&[9, 9], unit, n, Fallback::DuplicateCandidate);
            refuse(&vec![9; 40_001], unit, n, Fallback::TooManyCandidates);
        }
    }
    for unit in [-0.1, 1.0, f64::NAN, f64::INFINITY] {
        refuse(&[9], unit, Some(8), Fallback::UnitOutOfRange);
    }
    let tiny = PairPlan::build(
        &configured(),
        &source(),
        &[(CommentId::new(3), 1e-20, f64::MIN_POSITIVE)],
    )
    .unwrap();
    assert_eq!(
        tiny.draw(&[3, 4], 0.0, Some(7)),
        Err(Fallback::NumericDegeneracy)
    );
    assert_eq!(
        tiny.draw(&[3], 0.0, Some(8)),
        Err(Fallback::TotalBelowNormal)
    );
}

#[test]
fn a_bad_header_count_or_partial_pair_cannot_load() {
    use StoredRefusal::*;
    let original = bytes(&rule());
    let refused = |b: &[u8]| StoredPair::read(b, &source(), &configured()).unwrap_err();
    for len in 0..original.len() {
        assert!(matches!(
            refused(&original[..len]),
            UnknownFormat | Truncated
        ));
    }
    let digest = 26 + rule().len();
    let count = original.len() - 64;
    for (pos, value, why) in [
        (21, b'1', UnknownFormat),
        (26, 0xff, NotUtf8),
        (digest, original[digest] ^ 1, RuleDigestMismatch),
        (digest + 32, 0, KindNotRule),
        (digest + 32, 4, UnknownKind),
        (count - 1, b'x', InvalidSource),
        (count + 3, 2, TrailingBytes),
        (count + 3, 4, Truncated),
        (count + 27, 3, DuplicateId),
        (count + 27, 2, OutOfOrder),
    ] {
        let mut b = original.clone();
        b[pos] = value;
        assert_eq!(refused(&b), why, "position {pos}");
    }
    let mut b = original;
    b.push(0);
    assert_eq!(refused(&b), TrailingBytes);
    assert_eq!(refused(&bytes(&rule().replace("8,", "9,"))), InvalidRule);
    let missing_early = rule().replace(r#","early":"spread""#, "");
    assert_eq!(refused(&bytes(&missing_early)), InvalidRule);
    // Neither equivalent JSON nor a different legal rule with the same
    // cutoff and entry weight can stand in for the configured text.
    let equivalent = rule().replace("\"a\":1.0", "\"a\":1");
    assert!(ParamSet::from_plain(&equivalent).is_err());
    assert_eq!(refused(&bytes(&equivalent)), InvalidRule);
    let different = rule().replace("\"a\":1.0", "\"a\":2.0");
    assert!(ParamSet::from_plain(&different).is_ok());
    assert_eq!(refused(&bytes(&different)), InvalidRule);
    assert_eq!(refused(&bytes(&format!("{} ", rule()))), InvalidRule);
    assert_eq!(refused(&bytes(&" ".repeat(4097))), TooLarge);
    assert_eq!(refused(&vec![0; MAX_PAIR_BYTES + 1]), TooLarge);
    let other = bytes(&polis_routing_draw::ParamSet::Uniform1.to_plain());
    assert_eq!(
        StoredPair::read(&other, &source(), &configured()).unwrap_err(),
        InvalidRule
    );
    for (h, w) in [(0, 2.0), (8, 0.0), (8, f64::NAN), (8, f64::INFINITY)] {
        assert!(
            DivisiveGicParams::new(DivisiveGicSettings {
                h,
                w,
                ..configured().settings()
            })
            .is_err()
        );
        let bad = rule()
            .replace("\"h\":8", &format!("\"h\":{h}"))
            .replace("\"w\":2.0", &format!("\"w\":{w:?}"));
        assert!(ParamSet::from_plain(&bad).is_err());
        assert_eq!(refused(&bytes(&bad)), InvalidRule);
    }
}

#[test]
fn both_columns_must_be_positive_finite_and_in_range() {
    let mut b = bytes(&rule());
    let start = b.len() - 16;
    for bad in [
        -0.0_f64,
        0.0,
        -2.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        WEIGHT_CEILING.next_up(),
    ] {
        for later in [false, true] {
            let mut rows = ROWS;
            let offset = if later {
                rows[2].2 = bad;
                start + 8
            } else {
                rows[2].1 = bad;
                start
            };
            assert_eq!(
                PairPlan::build(&configured(), &source(), &rows).unwrap_err(),
                StoredRefusal::InvalidWeight
            );
            b.copy_from_slice(&bytes(&rule()));
            b[offset..offset + 8].copy_from_slice(&bad.to_be_bytes());
            assert_eq!(
                StoredPair::read(&b, &source(), &configured()).unwrap_err(),
                StoredRefusal::InvalidWeight
            );
        }
    }
    for (tid, reason) in [
        (3, StoredRefusal::DuplicateId),
        (2, StoredRefusal::OutOfOrder),
    ] {
        let mut rows = ROWS;
        rows[1].0 = CommentId::new(tid);
        assert_eq!(
            PairPlan::build(&configured(), &source(), &rows).unwrap_err(),
            reason
        );
    }
}

#[test]
fn maximum_pair_round_trips_with_its_own_limit_and_charge() {
    assert_eq!(MAX_STORED_BYTES, 644_846);
    assert_eq!(MAX_PAIR_BYTES, 804_291);
    assert_eq!(MAX_PREFETCH_BYTES, MAX_PAIR_BYTES);
    let source = SourceId::new("x".repeat(128)).unwrap();
    let n = MAX_PLAN_CANDIDATES;
    let mut rows: Vec<_> = (0..n as u32)
        .map(|i| {
            (
                CommentId::new(3 * i),
                0.25 + f64::from(i) / 37.0,
                1.0 + f64::from(i) / 19.0,
            )
        })
        .collect();
    let built = PairPlan::build(&configured(), &source, &rows).unwrap();
    let mut b = built.to_stored();
    let header = 63 + rule().len() + 128;
    assert_eq!(b.len() - header, 800_004);
    assert_eq!(StoredPlan::read(&b).unwrap_err(), StoredRefusal::TooLarge);
    let read = PairPlan::read(&b, &source, &configured()).unwrap();
    assert_eq!(read.to_stored(), b);
    assert_eq!(
        read.pair()
            .scores()
            .iter()
            .map(|&(id, pair)| (id, pair.early(), pair.later()))
            .collect::<Vec<_>>(),
        rows
    );
    assert_eq!(read.pair().charged_bytes(), built.pair().charged_bytes());
    assert!(read.pair().charged_bytes() <= MAX_READ_PEAK_BYTES);
    assert!(read.pair().charged_bytes() >= size_of_val(rows.as_slice()) as u64);
    let ids: Vec<_> = (0..n as i32).rev().map(|i| 3 * i).collect();
    for stage in [Some(7), Some(8)] {
        for unit in [0.0, 0.375, LARGEST_BELOW_ONE] {
            same_draw(
                &built.draw(&ids, unit, stage).unwrap(),
                &read.draw(&ids, unit, stage).unwrap(),
            );
        }
    }
    rows.push((CommentId::new(u32::MAX), 3.0, 4.0));
    assert_eq!(
        PairPlan::build(&configured(), &source, &rows).unwrap_err(),
        StoredRefusal::TooLarge
    );
    b[header..header + 4].copy_from_slice(&40_001u32.to_be_bytes());
    b.extend_from_slice(&[0; 20]);
    assert!(b.len() <= MAX_PAIR_BYTES);
    assert_eq!(
        PairPlan::read(&b, &source, &configured()).unwrap_err(),
        StoredRefusal::TooLarge
    );
    assert_eq!(PairPlan::draw_reservation(n + 1), Some(0));
}

#[test]
fn cache_requires_an_active_chain_a_full_reservation_and_a_stage() {
    use polis_routing_draw::cache::{
        CachedPlan, ENTRY_OVERHEAD, HeldPlan, Installed, Lookup, PlanCache, PlanHandle, Refused,
        StatedUpdate, WeightsKey,
    };
    use polis_routing_draw::chain::{ChainState, routing_chain_key};
    use std::sync::Arc;

    #[derive(Clone)]
    struct Handle(Arc<HeldPlan>);
    impl PlanHandle for Handle {
        fn held(&self) -> &HeldPlan {
            &self.0
        }
        fn sole_owner(&self) -> bool {
            Arc::strong_count(&self.0) == 1
        }
    }

    let output = plan().to_stored();
    let pair = StoredPair::read(&output, &source(), &configured()).unwrap();
    let key = WeightsKey {
        zid: 7,
        chain_key: routing_chain_key(7, "example", pair.rule_digest()),
    };
    let update = |chain_state| StatedUpdate {
        job_id: [3; 16],
        root_job_id: [2; 16],
        order_key: 4,
        math_tick: Some(4),
        output_sha256: Sha256::digest(&output).into(),
        skipped_updates: None,
        chain_state,
    };
    let load = |key, update, bytes: &[u8]| {
        HeldPlan::read_pair(key, update, "example", bytes, &source(), &configured())
    };
    let active = update(ChainState::Active);
    for state in [ChainState::Stopped, ChainState::Superseded] {
        assert!(load(key, update(state), &output).is_none());
    }
    for math_tick in [None, Some(-2)] {
        let mut invalid = active.clone();
        invalid.math_tick = math_tick;
        assert!(load(key, invalid, &output).is_none());
    }
    assert!(load(WeightsKey { zid: 8, ..key }, active.clone(), &output).is_none());
    // Change a low bit. Both scores still pass the number checks, but
    // the output no longer matches the publication.
    let mut changed = output.clone();
    *changed.last_mut().unwrap() ^= 1;
    assert!(StoredPair::read(&changed, &source(), &configured()).is_ok());
    assert!(load(key, active.clone(), &changed).is_none());
    let mut cache = PlanCache::new(1 << 20, [key]).unwrap();
    let fixed = cache.budget().used();
    let held = load(key, active, &output).unwrap();
    let charge = held.charge();
    assert_eq!(
        charge,
        pair.charged_bytes()
            + ENTRY_OVERHEAD
            + (size_of::<CachedPlan>() - size_of::<StoredPair>()) as u64
    );
    let short = cache.try_reserve(charge - 1).unwrap();
    let Installed::Refused {
        handle,
        reservation,
        reason,
    } = cache.install(Handle(Arc::new(held)), short)
    else {
        panic!("installed without a full reservation")
    };
    assert_eq!(reason, Refused::ReservationShort);
    cache.release(reservation);
    assert_eq!(cache.budget().used(), fixed);
    let full = cache.try_reserve(charge).unwrap();
    assert!(matches!(
        cache.install(handle, full),
        Installed::Held { replaced: false }
    ));
    assert_eq!(cache.budget().used(), fixed + charge);
    let Lookup::Hit(handle) = cache.lookup(&key) else {
        panic!("missing pair")
    };
    let cached = handle.held().plan();
    assert_eq!(cached.draw(&[9, 3], 0.5), Err(Fallback::MissingStage));
    let CachedPlan::Pair(p) = cached else {
        panic!("wrong format")
    };
    assert_eq!(p.draw(&[9, 3], 0.5, Some(7)).unwrap().tid(), 3);
    assert_eq!(p.draw(&[9, 3], 0.5, Some(8)).unwrap().tid(), 9);
    assert!(cache.evict(&key));
    assert!(cache.reclaim_one().is_none());
    drop(handle);
    let freed = cache.reclaim_one().unwrap().destroy();
    cache.credit(freed);
    assert_eq!(cache.budget().used(), fixed);
}

// Count total bytes requested, an upper bound on the peak. Only this
// thread's allocations count and the counter itself allocates nothing.
struct Counting;
std::thread_local! {
    static BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

// SAFETY: both operations pass the original pointer and layout through to System.
unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        BYTES.with(|n| n.set(n.get().saturating_add(layout.size() as u64)));
        // SAFETY: the caller supplies a valid layout.
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        // SAFETY: the allocation came from System with this layout.
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn requested<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let before = BYTES.get();
    let result = f();
    (result, BYTES.get() - before)
}

#[test]
fn pair_allocations_fit_the_draw_and_read_reservations() {
    let source = source();
    for n in [0, 1, 10_000, 40_000] {
        let ids: Vec<i32> = (0..n).map(|i| i * 5).collect();
        let rows = ids
            .iter()
            .map(|&i| (CommentId::new(i as u32), 2.0, 0.75))
            .collect::<Vec<_>>();
        let built = PairPlan::build(&configured(), &source, &rows).unwrap();
        let (output, write) = requested(|| built.to_stored());
        assert_eq!(write, built.stored_len() as u64);
        let (plan, read) = requested(|| StoredPair::read(&output, &source, &configured()).unwrap());
        assert!(read <= MAX_READ_PEAK_BYTES);
        assert!(read <= plan.charged_bytes());
        let reservation = PairPlan::draw_reservation(ids.len()).unwrap();
        for stage in [7, 8] {
            let (draw, allocated) = requested(|| plan.draw(&ids, 0.5, Some(stage)));
            assert_eq!(draw.is_ok(), !ids.is_empty());
            assert!(allocated <= reservation);
        }
        assert_eq!(requested(|| plan.draw(&ids, 0.5, None)).1, 0);
    }
    let ids = vec![3; 40_001];
    let built = plan();
    assert_eq!(requested(|| built.draw(&ids, 0.5, Some(7))).1, 0);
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
