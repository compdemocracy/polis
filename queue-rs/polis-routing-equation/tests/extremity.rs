//! The two early terms share passes, importance and the complete later column.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use polis_routing_equation::*;
use serde::Deserialize;

const IDS: [CommentId; 5] = [
    CommentId::new(3),
    CommentId::new(8),
    CommentId::new(20),
    CommentId::new(23),
    CommentId::new(51),
];

fn source() -> SourceId {
    SourceId::new("fit").unwrap()
}

fn params(early: EarlyTerm) -> DivisiveGicParams {
    DivisiveGicParams::new(DivisiveGicSettings {
        early,
        ..DivisiveGicParams::default().settings()
    })
    .unwrap()
}

fn extremity_settings(n: u32, r: f64) -> DivisiveGicSettings {
    let settings = DivisiveGicSettings {
        early: EarlyTerm::Extremity { n, r },
        ..DivisiveGicParams::default().settings()
    };
    settings.validate_replay().unwrap();
    if n != 2 {
        assert_eq!(DivisiveGicParams::new(settings).unwrap_err().name, "n");
    }
    if !(0.25..=4.0).contains(&r) {
        // Isolate the scale when the component count is also out of bounds.
        let two = DivisiveGicSettings {
            early: EarlyTerm::Extremity { n: 2, r },
            ..settings
        };
        assert_eq!(DivisiveGicParams::new(two).unwrap_err().name, "r");
    }
    settings
}

fn groups(reverse: bool, rename: bool, split: bool) -> CurrentGroupFrame {
    let ids = if rename { [92, 11] } else { [0, 1] }.map(GroupId::new);
    let cells = IDS.into_iter().flat_map(|id| {
        ids.into_iter().enumerate().map(move |(i, g)| {
            let counts = if reverse ^ (split && i > 0) {
                Counts::new(1, 9, 2)
            } else {
                Counts::new(9, 1, 2)
            };
            (g, id, counts)
        })
    });
    CurrentGroupFrame::new(source(), ids.map(|g| (g, 12)), cells, Some(24)).unwrap()
}

fn inputs<'a>(
    groups: &'a CurrentGroupFrame,
    metadata: &'a MetaComments,
    components: Option<&'a ComponentFrame>,
) -> DivisiveGicInputs<'a> {
    DivisiveGicInputs {
        visible: &IDS,
        groups,
        metadata,
        components,
        pooled: None,
        marks: &[],
        neighbours: None,
    }
}

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= expected.abs() * 1e-12,
        "{actual} != {expected}"
    );
}

#[derive(Deserialize)]
struct Vectors {
    rows: Vec<Vec<f64>>,
    later: f64,
    cases: Vec<(u32, f64, [f64; 5])>,
}

#[test]
fn projected_gaps_match_for_every_prefix_scale_reversal_and_group_name() {
    let data: Vectors =
        serde_json::from_str(include_str!("fixtures/crosscheck/extremity.json")).unwrap();
    assert_eq!(data.cases.len(), 15);
    let metadata = MetaComments::none();
    let order = [2, 4, 0, 3, 1];
    let ids = order.map(|i| IDS[i]);
    for (n, r, early) in data.cases {
        let settings = extremity_settings(n, r);
        let platform = (n == 2).then(|| DivisiveGicParams::new(settings).unwrap());
        let mut reference = None;
        for reverse in [false, true] {
            for rename in [false, true] {
                let frame = groups(reverse, rename, true);
                // Keep the axes fixed or flip their signs at the same fit.
                for flip in [false, true] {
                    let mut rows = data.rows.clone();
                    if flip {
                        for x in rows.iter_mut().flatten() {
                            *x = -*x;
                        }
                    }
                    let map = ComponentFrame::new(source(), 24, ids.to_vec(), rows).unwrap();
                    let i = inputs(&frame, &metadata, map.as_ref());
                    let actual = replay_divisive_gic_1(&settings, &i).unwrap();
                    if let Some(p) = &platform {
                        assert_eq!(actual, divisive_gic_1(p, &i).unwrap());
                    }
                    assert_eq!(&actual, reference.get_or_insert(actual.clone()));
                    let spread = divisive_gic_1(&params(EarlyTerm::Spread), &i).unwrap();
                    assert_eq!(actual.len(), IDS.len());
                    for (j, &(id, pair)) in actual.iter().enumerate() {
                        assert_eq!(id, IDS[j]);
                        close(pair.early(), early[order[j]]);
                        close(pair.later(), data.later);
                        assert_eq!(pair.later().to_bits(), spread[j].1.later().to_bits());
                    }
                }
            }
        }
    }
}

#[test]
fn lengths_use_all_positive_fitted_columns_and_ignore_group_splits() {
    let [a, b, c, zero, missing] = IDS;
    let map = ComponentFrame::new(
        source(),
        24,
        vec![b, zero, c, a],
        vec![vec![0.8, 0.0, 0.0, -0.6], vec![0.0, 0.0, 1.0, 0.0]],
    )
    .unwrap();
    let metadata = MetaComments::none();
    let opposed = groups(false, false, true);
    let same = groups(false, false, false);
    let pass = 0.25 + 0.75 * 11.0 / 14.0;
    let rms = (2.0_f64 / 3.0).sqrt();
    for r in [0.25, 1.0, 2.0, 4.0] {
        let p = params(EarlyTerm::Extremity { n: 2, r });
        let i = inputs(&opposed, &metadata, map.as_ref());
        let result = divisive_gic_1(&p, &i).unwrap();
        let other = divisive_gic_1(&p, &DivisiveGicInputs { groups: &same, ..i }).unwrap();
        for ((id, pair), d) in result.iter().zip([0.6, 0.8, 1.0, 0.0, 0.0]) {
            close(pair.early(), pass * (0.5 + d / (d + r * rms)));
            assert_eq!(
                pair.early(),
                other.iter().find(|x| x.0 == *id).unwrap().1.early()
            );
        }
        assert_ne!(result[0].1.later(), other[0].1.later());
        // Hide two positive columns. The scale still includes them.
        let few = divisive_gic_1(
            &p,
            &DivisiveGicInputs {
                visible: &[a, zero, missing],
                ..i
            },
        )
        .unwrap();
        assert_eq!(few, [result[0], result[3], result[4]]);
        assert_eq!(few[1].1.early(), pass * 0.5);
        assert_eq!(few[2].1.early(), pass * 0.5);
    }
}

#[test]
fn unavailable_directions_never_select_spread_or_a_shorter_prefix() {
    let metadata = MetaComments::none();
    let frame = groups(false, false, true);
    let p = params(EarlyTerm::Extremity { n: 2, r: 1.0 });
    let i = inputs(&frame, &metadata, None);
    let absent = divisive_gic_1(&p, &i).unwrap();
    let spread = divisive_gic_1(&params(EarlyTerm::Spread), &i).unwrap();
    let pass = 0.25 + 0.75 * 11.0 / 14.0;
    for ((_, pair), (_, s)) in absent.iter().zip(spread) {
        assert_eq!(pair.early(), pass * 0.5);
        assert!(pair.early() < s.early());
        assert_eq!(pair.later(), s.later());
    }
    let columns = vec![IDS[0], IDS[1]];
    let rows = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
    assert!(
        ComponentFrame::new(source(), 0, vec![], vec![vec![0.0], vec![0.0]])
            .unwrap()
            .is_none()
    );
    for (participants, ids, values) in [
        (24, columns.clone(), vec![]),
        (24, columns.clone(), vec![rows[0].clone()]),
        (24, columns.clone(), vec![vec![0.0; 2]; 2]),
        (24, columns.clone(), vec![rows[0].clone(), vec![0.0; 2]]),
        (24, vec![IDS[0]], vec![vec![1.0]; 2]),
        (2, columns.clone(), rows.clone()),
    ] {
        let map = ComponentFrame::new(source(), participants, ids, values).unwrap();
        assert_eq!(
            divisive_gic_1(
                &p,
                &DivisiveGicInputs {
                    components: map.as_ref(),
                    ..i
                }
            )
            .unwrap(),
            absent
        );
    }
    let enough = ComponentFrame::new(source(), 3, columns, rows).unwrap();
    let scored = divisive_gic_1(
        &p,
        &DivisiveGicInputs {
            components: enough.as_ref(),
            ..i
        },
    )
    .unwrap();
    assert_eq!(scored[0].1.early(), pass);
    let pooled = EveryoneFrame::new(source(), 24, [(IDS[0], Counts::new(10, 10, 4))]).unwrap();
    let empty = CurrentGroupFrame::new(source(), [], [], None).unwrap();
    let pooled_i = DivisiveGicInputs {
        groups: &empty,
        pooled: Some(&pooled),
        ..i
    };
    let first = divisive_gic_1(&p, &pooled_i).unwrap()[0].1;
    close(first.early(), (0.25 + 0.75 * 21.0 / 26.0) * 0.5);
    assert_eq!(first.later(), first.early() * 2.0);
}

#[test]
fn invalid_rows_and_mixed_sources_are_refused() {
    use DivisiveGicRefusal::*;
    let a = IDS[0];
    assert_eq!(
        ComponentFrame::new(source(), 3, vec![a, a], vec![vec![1.0, 2.0]]),
        Err(Input(Refusal::DuplicateComment(a)))
    );
    for row in [vec![], vec![0.0, 0.1]] {
        assert_eq!(
            ComponentFrame::new(source(), 3, vec![a], vec![vec![1.0], row]),
            Err(ComponentWidth)
        );
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            ComponentFrame::new(source(), 3, vec![a], vec![vec![bad]]),
            Err(InvalidLoading)
        );
    }
    let other = ComponentFrame::new(
        SourceId::new("other").unwrap(),
        24,
        vec![a],
        vec![vec![0.3]],
    )
    .unwrap();
    let frame = groups(false, false, true);
    let metadata = MetaComments::none();
    let i = inputs(&frame, &metadata, other.as_ref());
    assert_eq!(
        replay_divisive_gic_1(&extremity_settings(1, 1.0), &i),
        Err(ComponentSource)
    );
    let p = params(EarlyTerm::Extremity { n: 2, r: 1.0 });
    assert_eq!(divisive_gic_1(&p, &i), Err(ComponentSource));
}

#[test]
fn positive_lengths_count_even_when_their_squares_underflow() {
    let settings = extremity_settings(1, 1.0);
    let map = ComponentFrame::new(
        source(),
        24,
        IDS.to_vec(),
        vec![vec![1.0, 1e-200, 0.0, 0.0, 0.0]],
    )
    .unwrap();
    let frame = groups(false, false, true);
    let metadata = MetaComments::none();
    let i = inputs(&frame, &metadata, map.as_ref());
    let result = replay_divisive_gic_1(&settings, &i).unwrap();
    let pass = 0.25 + 0.75 * 11.0 / 14.0;
    close(
        result[0].1.early(),
        pass * (0.5 + 1.0 / (1.0 + 0.5_f64.sqrt())),
    );
    let tiny = extremity_settings(1, 1e-200);
    close(
        replay_divisive_gic_1(&tiny, &i).unwrap()[1].1.early(),
        result[0].1.early(),
    );
}

#[test]
fn finite_inputs_keep_the_bound_and_entry_and_metadata_rules() {
    let frame = groups(false, false, true);
    let new = CommentId::new(60);
    let visible = [IDS[0], IDS[1], new];
    let metadata = MetaComments::new([IDS[1]]).unwrap();
    let marks = [(GroupId::new(0), IDS[0], 10.0)];
    for magnitude in [f64::from_bits(1), 0.25, 2.0, f64::MAX] {
        let map =
            ComponentFrame::new(source(), 24, visible.to_vec(), vec![vec![magnitude; 3]]).unwrap();
        let i = DivisiveGicInputs {
            visible: &visible,
            marks: &marks,
            ..inputs(&frame, &metadata, map.as_ref())
        };
        let spread = divisive_gic_1(&params(EarlyTerm::Spread), &i).unwrap();
        for r in [f64::from_bits(1), 0.25, 1.0, 4.0, f64::MAX] {
            let v = extremity_settings(1, r);
            let result = replay_divisive_gic_1(&v, &i).unwrap();
            let bound = v.w.max(v.o + 1.0) * (1.0 + v.s * (v.b + v.l));
            assert!(result[0].1.early() <= bound && bound < v.m);
            assert_eq!(result[1].1.early(), v.m);
            assert_eq!(result[2].1, TicketPair::new(v.w, v.w).unwrap());
            for ((_, pair), (_, other)) in result.iter().zip(&spread) {
                assert!(pair.early().is_finite() && pair.early() > 0.0);
                assert!(pair.later().is_finite() && pair.later() > 0.0);
                assert_eq!(pair.later().to_bits(), other.later().to_bits());
            }
        }
    }
}

#[test]
fn without_embeddings_only_the_own_mark_contributes_to_either_column() {
    let frame = groups(false, false, true);
    let metadata = MetaComments::none();
    let base = inputs(&frame, &metadata, None);
    let marks = [(GroupId::new(0), IDS[0], 1.0)];
    let lists = |ids: Vec<CommentId>| {
        let offsets = vec![0; ids.len() + 1];
        NeighbourLists::new(
            ids,
            offsets,
            vec![],
            vec![],
            NearbyLimits {
                max_nodes: 5,
                max_k: 10,
                max_markers: 0,
                max_marks: 0,
            },
        )
        .unwrap()
    };
    let empty = lists(vec![]);
    let self_only = lists(vec![IDS[0]]);
    let mut later = None;
    for term in [EarlyTerm::Spread, EarlyTerm::Extremity { n: 2, r: 1.0 }] {
        let p = params(term);
        let before = divisive_gic_1(&p, &base).unwrap();
        let marked = DivisiveGicInputs {
            marks: &marks,
            ..base
        };
        let after = divisive_gic_1(&p, &marked).unwrap();
        let lift = (1.0 + 0.15 * (1.0 - (-2.0_f64).exp())).sqrt();
        close(after[0].1.early(), before[0].1.early() * lift);
        close(after[0].1.later(), before[0].1.later() * lift);
        assert_eq!(
            after[0].1.later().to_bits(),
            *later.get_or_insert(after[0].1.later().to_bits())
        );
        assert_eq!(after[1..], before[1..]);
        let with = |n| {
            divisive_gic_1(
                &p,
                &DivisiveGicInputs {
                    neighbours: Some(n),
                    ..marked
                },
            )
            .unwrap()
        };
        assert_eq!(after, with(&empty));
        assert!(with(&self_only)[0].1.early() > after[0].1.early());
        let mut v = p.settings();
        v.form = NearbyForm::Count;
        let count = replay_divisive_gic_1(&v, &marked).unwrap();
        assert_eq!(count, after);
        let empty_input = DivisiveGicInputs {
            neighbours: Some(&empty),
            ..marked
        };
        assert_eq!(replay_divisive_gic_1(&v, &empty_input).unwrap(), after);
    }
}

#[test]
fn platform_extremity_bounds_leave_wider_settings_for_replay() {
    let spread = DivisiveGicParams::default();
    for (n, r, field) in [
        (1, 1.0, "n"),
        (3, 1.0, "n"),
        (4, 1.0, "n"),
        (2, 0.25_f64.next_down(), "r"),
        (2, 4.0_f64.next_up(), "r"),
    ] {
        let settings = DivisiveGicSettings {
            early: EarlyTerm::Extremity { n, r },
            ..spread.settings()
        };
        settings.validate_replay().unwrap();
        let error = DivisiveGicParams::new(settings).unwrap_err();
        assert_eq!(error.name, field);
        let plain = spread.to_plain().replace(
            r#""spread""#,
            &serde_json::to_string(&settings.early).unwrap(),
        );
        assert_eq!(ParamSet::from_plain(&plain), Err(Refusal::Param(error)));
    }
    for r in [0.25, 1.0, 4.0] {
        let plain = spread.to_plain().replace(
            r#""spread""#,
            &format!(r#"{{"extremity":{{"n":2,"r":{r:?}}}}}"#),
        );
        let p = DivisiveGicParams::from_plain(&plain).unwrap();
        assert_eq!(p.settings().early, EarlyTerm::Extremity { n: 2, r });
        assert_eq!(p.to_plain(), plain);
    }
}

#[test]
fn canonical_text_distinguishes_forms_and_requires_both_extremity_parameters() {
    let spread = DivisiveGicParams::default();
    let plain = spread.to_plain();
    assert_eq!(spread.settings().early, EarlyTerm::Spread);
    let replace = |field: &str| plain.replace(r#","early":"spread""#, field);
    assert_eq!(
        ParamSet::from_plain(&replace("")),
        Err(Refusal::Plain("missing field `early`".into()))
    );
    let wide = extremity_settings(u32::MAX, f64::from_bits(1));
    let json = serde_json::to_string(&wide).unwrap();
    let decoded: DivisiveGicSettings = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, wide);
    decoded.validate_replay().unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), json);
    let wide_plain = replace(&format!(
        r#","early":{}"#,
        serde_json::to_string(&decoded.early).unwrap()
    ));
    assert_eq!(
        ParamSet::from_plain(&wide_plain),
        Err(Refusal::Param(DivisiveGicParams::new(decoded).unwrap_err()))
    );
    for term in [EarlyTerm::Spread, EarlyTerm::Extremity { n: 2, r: 1.0 }] {
        let p = params(term);
        let plain = p.to_plain();
        assert_eq!(p.settings().early, term);
        assert_eq!(
            ParamSet::from_plain(&plain).unwrap(),
            ParamSet::DivisiveGic1(p)
        );
        assert_eq!(
            DivisiveGicParams::from_plain(&plain).unwrap().to_plain(),
            plain
        );
    }
    assert_eq!(
        params(EarlyTerm::Extremity { n: 2, r: 1.0 }).to_plain(),
        replace(r#","early":{"extremity":{"n":2,"r":1.0}}"#)
    );
    assert_eq!(params(EarlyTerm::Spread).to_plain(), plain);
    for field in [
        r#","early":null"#,
        r#","early":"unknown""#,
        r#","early":"spread","n":2"#,
        r#","early":{"spread":{"r":1.0}}"#,
        r#","early":{"extremity":{"n":2}}"#,
        r#","early":{"extremity":{"r":1.0}}"#,
        r#","early":{"extremity":{"n":0,"r":1.0}}"#,
        r#","early":{"extremity":{"n":2.0,"r":1.0}}"#,
        r#","early":{"extremity":{"n":2,"r":0.0}}"#,
        r#","early":{"extremity":{"n":2,"r":1.0,"r":2.0}}"#,
        r#","early":{"extremity":{"n":2,"r":1.0,"extra":0}}"#,
    ] {
        assert!(ParamSet::from_plain(&replace(field)).is_err(), "{field}");
    }
    for (n, r) in [
        (0, 1.0),
        (1, 0.0),
        (1, -0.5),
        (2, f64::NAN),
        (3, f64::INFINITY),
    ] {
        let mut v = spread.settings();
        v.early = EarlyTerm::Extremity { n, r };
        assert!(v.validate_replay().is_err());
        assert!(DivisiveGicParams::new(v).is_err());
    }
}
