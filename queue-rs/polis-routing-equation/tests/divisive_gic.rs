//! Independent ticket vectors and properties of divisive-gic/1.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use polis_routing_equation::{
    CommentId, Counts, CurrentGroupFrame, DivisiveGicInputs, DivisiveGicParams, EveryoneFrame,
    GroupId, MetaComments, NearbyCombine, NearbyForm, NearbyLimits, NeighbourLists, SourceId,
    TicketPair, UsualRate, dilution, divisive_gic_1, replay_divisive_gic_1,
};

const ID: CommentId = CommentId::new(0);

fn source() -> SourceId {
    SourceId::new("capture").unwrap()
}
fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-12 * expected.abs(),
        "{actual} != {expected}"
    );
}

fn frame(cells: &[(u32, u32, u32)]) -> CurrentGroupFrame {
    let groups = (0..cells.len() as u32).map(|i| (GroupId::new(i), u32::MAX));
    let rows = cells
        .iter()
        .enumerate()
        .map(|(i, &(a, d, p))| (GroupId::new(i as u32), ID, Counts::new(a, d, p)));
    CurrentGroupFrame::new(source(), groups, rows, None).unwrap()
}

fn inputs<'a>(groups: &'a CurrentGroupFrame, metadata: &'a MetaComments) -> DivisiveGicInputs<'a> {
    DivisiveGicInputs {
        groups,
        metadata,
        visible: &[ID],
        pooled: None,
        components: None,
        marks: &[],
        neighbours: None,
    }
}

fn one(cells: &[(u32, u32, u32)]) -> TicketPair {
    divisive_gic_1(
        &DivisiveGicParams::default(),
        &inputs(&frame(cells), &MetaComments::none()),
    )
    .unwrap()[0]
        .1
}

fn neighbours() -> NeighbourLists {
    NeighbourLists::new(
        vec![ID, CommentId::new(4)],
        vec![0, 1, 2],
        vec![1, 0],
        vec![f32::from_bits(0x3f67a36d); 2],
        NearbyLimits {
            max_nodes: 2,
            max_k: 10,
            max_markers: 0,
            max_marks: 0,
        },
    )
    .unwrap()
}

type Vector = (u32, u32, Vec<(u32, u32, u32, f64)>, [f64; 2], [f64; 2]);

#[test]
fn independent_vectors_survive_sign_reversal_group_renaming_and_sparse_cells() {
    let vectors: Vec<Vector> =
        serde_json::from_str(include_str!("fixtures/crosscheck/vectors-6.json")).unwrap();
    assert_eq!(vectors.len(), 15);
    let params = DivisiveGicParams::default();
    for n in [1, 2, 5] {
        let mut references = [None, None];
        for reverse in [false, true] {
            for rename in [false, true] {
                let gid = |i| GroupId::new(if rename { 100 - 7 * i } else { i });
                let mut counts = vec![];
                let mut marks = vec![];
                let mut visible = vec![];
                let mut expected = vec![];
                for (_, j, cells, with, without) in vectors.iter().filter(|v| v.0 == n) {
                    let id = CommentId::new(*j);
                    visible.push(id);
                    expected.push([*with, *without]);
                    for (g, &(a, d, p, m)) in cells.iter().enumerate() {
                        let g = gid(g as u32);
                        if a + d + p > 0 || !rename {
                            let (a, d) = if reverse { (d, a) } else { (a, d) };
                            counts.push((g, id, Counts::new(a, d, p)));
                        }
                        if m > 0.0 {
                            marks.push((g, id, m));
                        }
                    }
                }
                if rename {
                    marks.reverse();
                    counts.reverse();
                }
                let groups =
                    CurrentGroupFrame::new(source(), (0..n).map(|i| (gid(i), 100)), counts, None)
                        .unwrap();
                let metadata = MetaComments::none();
                for (case, lists) in [Some(&neighbours()), None].into_iter().enumerate() {
                    let input = DivisiveGicInputs {
                        visible: &visible,
                        marks: &marks,
                        neighbours: lists,
                        ..inputs(&groups, &metadata)
                    };
                    let actual = divisive_gic_1(&params, &input).unwrap();
                    assert_eq!(actual.len(), 5);
                    for ((id, pair), answers) in actual.iter().zip(&expected) {
                        assert_eq!(*id, visible[id.get() as usize]);
                        let [early, later] = answers[case];
                        close(pair.early(), early);
                        close(pair.later(), later);
                    }
                    assert_eq!(&actual, references[case].get_or_insert(actual.clone()));
                }
            }
        }
    }
}

#[test]
fn division_and_consensus_weigh_each_group_once() {
    let p = 0.25 + 0.75 * 11.0 / 12.0;
    let opposed = one(&[(9, 1, 0), (1, 9, 0)]);
    close(opposed.early(), p * (0.5 + 2.0 / 3.0));
    close(opposed.later(), p * (0.5 + 5.0_f64.sqrt() / 6.0));
    let same = one(&[(9, 1, 0); 2]);
    close(same.early(), p * 0.5);
    close(same.later(), p * (0.5 + 5.0 / 6.0));
    assert_eq!(same, one(&[(1, 9, 0); 2]));
    let mut five = [(999, 199, 0); 5];
    five[4] = (1, 9, 0);
    let p = 0.25 + 0.75 * (4.0 * 1199.0 / 1200.0 + 11.0 / 12.0) / 5.0;
    close(
        one(&five).later(),
        p * (0.5 + ((5.0_f64 / 6.0).powi(4) / 6.0).powf(0.2)),
    );
    close(
        one(&[(5, 5, 0); 2]).early(),
        0.5 * (0.25 + 0.75 * 11.0 / 12.0),
    );
}

#[test]
fn before_groups_only_the_pooled_votes_in_this_capture_count() {
    let groups = frame(&[]);
    let metadata = MetaComments::none();
    let mut i = inputs(&groups, &metadata);
    let mut v = DivisiveGicParams::default().settings();
    v.w = 2.0;
    let p = DivisiveGicParams::new(v).unwrap();
    assert_eq!(
        divisive_gic_1(&p, &i).unwrap()[0].1,
        TicketPair::new(2.0, 2.0).unwrap()
    );
    let pooled = EveryoneFrame::new(source(), 6, [(ID, Counts::new(3, 1, 2))]).unwrap();
    i.pooled = Some(&pooled);
    let pair = divisive_gic_1(&p, &i).unwrap()[0].1;
    assert_eq!(pair, one(&[(3, 1, 2)]));
    close(pair.early(), (0.25 + 0.75 * 5.0 / 8.0) * 1.25);
    close(pair.later(), 0.25 + 0.75 * 5.0 / 8.0);
    let grouped = frame(&[(2, 0, 0), (0, 0, 0)]);
    i.groups = &grouped;
    assert_eq!(
        divisive_gic_1(&p, &i).unwrap()[0].1,
        one(&[(2, 0, 0), (0, 0, 0)])
    );
}

#[test]
fn passes_lower_both_scored_columns_with_marks_held_at_zero() {
    for a in 0..6 {
        for d in 0..6 {
            for s in 1..10 {
                let before = one(&[(a, d, s), (2, 4, 0)]);
                let after = one(&[(a, d, s + 1), (2, 4, 0)]);
                assert!(after.early() <= before.early() && after.later() <= before.later());
            }
        }
    }
    let before = one(&[(3, 2, 0), (1, 4, 0)]);
    let after = one(&[(3, 2, 1), (1, 4, 0)]);
    assert!(after.early() < before.early() && after.later() < before.later());
    // Entry is independent of the first scored base.
    let mut v = DivisiveGicParams::default().settings();
    v.w = 0.25;
    let p = DivisiveGicParams::new(v).unwrap();
    assert!(
        divisive_gic_1(&p, &inputs(&frame(&[(0, 0, 1)]), &MetaComments::none())).unwrap()[0]
            .1
            .later()
            > v.w
    );
}

#[test]
fn one_mark_repeated_marks_and_unassigned_participants() {
    let params = DivisiveGicParams::default();
    let g = GroupId::new(0);
    let mark = dilution(21, 1, params.d());
    let frequent = dilution(21, 21, params.d());
    assert_eq!(mark, 1.0);
    assert_eq!(frequent, 0.05);
    assert_eq!(dilution(u32::MAX, u32::MAX, 40), 0.025);
    let groups = frame(&[(2, 1, 2), (1, 0, 0)]);
    let metadata = MetaComments::none();
    let mut i = inputs(&groups, &metadata);
    let base = divisive_gic_1(&params, &i).unwrap()[0].1;
    let score = |amount| {
        divisive_gic_1(
            &params,
            &DivisiveGicInputs {
                marks: &[(g, ID, amount)],
                ..i
            },
        )
        .unwrap()[0]
            .1
    };
    let rare = score(mark);
    let heavy = score(frequent);
    let twice = score(mark + mark);
    assert!(
        base.early() < heavy.early()
            && heavy.early() < rare.early()
            && rare.early() < twice.early()
    );
    assert!(
        base.later() < heavy.later()
            && heavy.later() < rare.later()
            && rare.later() < twice.later()
    );
    let unknown = [(GroupId::new(8), ID, mark)];
    i.marks = &unknown;
    assert!(divisive_gic_1(&params, &i).is_err());
    let single = frame(&[(2, 1, 2)]);
    let marks = [(g, ID, mark)];
    i.groups = &single;
    i.marks = &marks;
    assert_eq!(divisive_gic_1(&params, &i).unwrap()[0].1, one(&[(2, 1, 2)]));
}

#[test]
fn fixed_metadata_is_early_only_even_with_marks_and_passes() {
    let p = DivisiveGicParams::default();
    let ids = [ID, CommentId::new(4)];
    let meta = MetaComments::new(ids).unwrap();
    let groups = frame(&[(0, 0, 3), (0, 0, 2)]);
    let lists = neighbours();
    let marks = [(GroupId::new(0), ID, 1.0)];
    let mut v = p.settings();
    v.usual_rate = UsualRate::Fixed(0.01);
    let p = DivisiveGicParams::new(v).unwrap();
    let i = DivisiveGicInputs {
        visible: &ids,
        marks: &marks,
        neighbours: Some(&lists),
        ..inputs(&groups, &meta)
    };
    let ordinary = divisive_gic_1(
        &p,
        &DivisiveGicInputs {
            metadata: &MetaComments::none(),
            ..i
        },
    )
    .unwrap();
    let scored = divisive_gic_1(&p, &i).unwrap();
    for ((_, m), (_, o)) in scored.iter().zip(&ordinary) {
        assert_eq!(m.early(), v.m);
        assert_eq!(m.later(), o.later());
    }
    assert!(scored[1].1.later() > v.w);
    assert_eq!(ordinary[1].1.early(), ordinary[1].1.later());
    v.k = 0;
    assert_eq!(replay_divisive_gic_1(&v, &i).unwrap()[1].1.later(), v.w);
}

#[test]
fn replay_count_noisy_or_and_neutral_controls() {
    let groups = frame(&[(1, 1, 0), (2, 0, 0)]);
    let meta = MetaComments::none();
    let marks = [(GroupId::new(0), ID, 1.0)];
    let i = DivisiveGicInputs {
        marks: &marks,
        ..inputs(&groups, &meta)
    };
    let mut v = DivisiveGicParams::default().settings();
    v.form = NearbyForm::Count;
    v.combine = NearbyCombine::NoisyOr;
    v.usual_rate = UsualRate::Fixed(0.1);
    v.alpha = 2.0;
    v.c = 4.0;
    v.s = 2.0;
    let baseline = one(&[(1, 1, 0), (2, 0, 0)]);
    let actual = replay_divisive_gic_1(&v, &i).unwrap()[0].1;
    let expected = 1.0 + 2.0 * v.b * (1.0 - (-0.5_f64).exp());
    close(actual.early(), baseline.early() * expected);
    close(actual.later(), baseline.later() * expected);
    // An unseen neighbour adds no observations, so z = (1 − 0.1 × 2)/4.
    let with = DivisiveGicInputs {
        visible: &[ID, CommentId::new(4)],
        neighbours: Some(&neighbours()),
        ..i
    };
    let pair = replay_divisive_gic_1(&v, &with).unwrap()[0].1;
    let lift = expected + 2.0 * v.l * (1.0 - (-0.2_f64).exp());
    close(pair.early(), baseline.early() * lift);
    close(pair.later(), baseline.later() * lift);
    v.s = 0.0;
    assert_eq!(replay_divisive_gic_1(&v, &i).unwrap()[0].1, baseline);
    v.s = 2.0;
    v.b = 0.0;
    v.l = 0.0;
    assert_eq!(replay_divisive_gic_1(&v, &i).unwrap()[0].1, baseline);
}

#[test]
fn the_manifest_and_generated_table_match_the_typed_test_point() {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("golden/defaults-manifest-6.json")).unwrap();
    let params = DivisiveGicParams::default();
    let plain = params.to_plain();
    assert_eq!(manifest, serde_json::json!({"divisive-gic/1":plain}));
    assert_eq!(DivisiveGicParams::from_plain(&plain).unwrap(), params);
    assert_eq!(DivisiveGicParams::COUNT_POLICY.name(), "base-counts:lag-0");
    assert!(include_str!("../README.md").contains(&DivisiveGicParams::params_table()));
    for bad in [
        plain.replace("\"h\":8,", ""),
        plain.replace("\"h\":8", "\"h\":8,\"h\":8"),
        plain.replace("\"h\":8", "\"h\":8.0"),
        plain.replace("\"h\":8", "\"h\":8,\"extra\":false"),
        plain.replace("0.25", "1e400"),
        plain.replace("divisive-gic/1", "divisive-gic/2"),
        plain.replace("delphi-shadow", "other"),
        plain.replace(":384", ":512"),
        plain.replace("\"terms\":[]", "\"terms\":[null]"),
    ] {
        assert!(DivisiveGicParams::from_plain(&bad).is_err(), "{bad}");
    }
    let mut v = params.settings();
    v.h = 27;
    v.a = 0.25;
    v.p = 0.0625;
    v.o = 0.1;
    v.w = 4.0;
    v.m = 32.0;
    v.d = 40;
    v.alpha = 4.0;
    v.kappa = 5.0;
    v.e = 0.25;
    v.c = 12.0;
    v.b = 0.3;
    v.l = 1.2;
    v.s = 2.0;
    v.combine = NearbyCombine::NoisyOr;
    v.usual_rate = UsualRate::Fixed(0.125);
    v.k = 3;
    let other = DivisiveGicParams::new(v).unwrap();
    assert_ne!(other.to_plain(), plain);
    assert_eq!(
        DivisiveGicParams::from_plain(&other.to_plain())
            .unwrap()
            .settings(),
        v
    );
    assert_eq!(
        (other.h(), other.w(), other.d(), other.k()),
        (27, 4.0, 40, 3)
    );
    // Equality at the ordinary ceiling is still too low for metadata.
    v.m = 16.0;
    assert_eq!(DivisiveGicParams::new(v).unwrap_err().name, "m");
    assert!(v.validate_replay().is_ok());
}

#[test]
fn invalid_settings_and_replay_controls_cannot_be_activated() {
    use polis_routing_equation::DivisiveGicSettings as Settings;
    let base = DivisiveGicParams::default().settings();
    for settings in [
        Settings { h: 0, ..base },
        Settings {
            a: f64::NAN,
            ..base
        },
        Settings { p: 0.0, ..base },
        Settings {
            o: f64::INFINITY,
            ..base
        },
        Settings { w: 0.0, ..base },
        Settings { m: 50.0, ..base },
        Settings { d: 0, ..base },
        Settings { alpha: 0.0, ..base },
        Settings {
            kappa: 81.0,
            ..base
        },
        Settings { e: 0.125, ..base },
        Settings { c: 0.0, ..base },
        Settings { b: 0.31, ..base },
        Settings { l: 1.3, ..base },
        Settings { s: 3.0, ..base },
        Settings { k: 11, ..base },
        Settings {
            usual_rate: UsualRate::Fixed(0.0),
            ..base
        },
    ] {
        assert!(settings.validate_replay().is_err());
        assert!(DivisiveGicParams::new(settings).is_err());
    }
    for settings in [
        Settings {
            form: NearbyForm::Count,
            ..base
        },
        Settings { d: 1, ..base },
        Settings { p: 1.0, ..base },
        Settings { b: 0.0, ..base },
        Settings { l: 0.0, ..base },
        Settings { s: 0.0, ..base },
        Settings { k: 0, ..base },
    ] {
        settings.validate_replay().unwrap();
        assert!(DivisiveGicParams::new(settings).is_err());
    }
}

#[test]
fn malformed_captures_are_refused_and_hidden_counts_do_not_set_the_usual_rate() {
    let p = DivisiveGicParams::default();
    let g = GroupId::new(0);
    let other = CommentId::new(4);
    let groups = frame(&[(1, 0, 0), (0, 1, 0)]);
    let meta = MetaComments::none();
    let i = inputs(&groups, &meta);
    for bad in [
        DivisiveGicInputs {
            visible: &[ID, ID],
            ..i
        },
        DivisiveGicInputs {
            visible: &[other, ID],
            ..i
        },
        DivisiveGicInputs {
            marks: &[(g, ID, 1.0), (g, ID, 1.0)],
            ..i
        },
        DivisiveGicInputs {
            marks: &[(g, ID, 2.0)],
            ..i
        },
        DivisiveGicInputs {
            marks: &[(g, ID, f64::NAN)],
            ..i
        },
        DivisiveGicInputs {
            marks: &[(g, other, 1.0)],
            ..i
        },
        DivisiveGicInputs {
            neighbours: Some(&neighbours()),
            ..i
        },
        DivisiveGicInputs {
            metadata: &MetaComments::new([other]).unwrap(),
            ..i
        },
        DivisiveGicInputs {
            groups: &frame(&[]),
            pooled: Some(&EveryoneFrame::new(SourceId::new("other").unwrap(), 0, []).unwrap()),
            ..i
        },
        DivisiveGicInputs {
            groups: &frame(&[(u32::MAX, 0, 0), (2, 0, 0)]),
            ..i
        },
    ] {
        assert!(divisive_gic_1(&p, &bad).is_err());
    }
    let extra = CurrentGroupFrame::new(
        source(),
        groups.groups(),
        [
            (g, ID, Counts::new(1, 0, 0)),
            (GroupId::new(1), ID, Counts::new(0, 1, 0)),
            (g, CommentId::new(5), Counts::new(1000, 0, 0)),
        ],
        None,
    )
    .unwrap();
    // Keep the nearby term active so counting the hidden votes would lower
    // the usual rate and lift the marked comment.
    let with_marks = DivisiveGicInputs {
        visible: &[ID, other],
        neighbours: Some(&neighbours()),
        marks: &[(g, ID, 1.0)],
        ..i
    };
    assert_eq!(
        divisive_gic_1(&p, &with_marks).unwrap(),
        divisive_gic_1(
            &p,
            &DivisiveGicInputs {
                groups: &extra,
                ..with_marks
            }
        )
        .unwrap()
    );
}

#[test]
fn nondefault_smoothing_offsets_and_rate_scales_apply_to_both_columns() {
    let groups = frame(&[(3, 0, 1), (0, 1, 0)]);
    let meta = MetaComments::none();
    let marks = [(GroupId::new(0), ID, 0.5)];
    let i = DivisiveGicInputs {
        marks: &marks,
        ..inputs(&groups, &meta)
    };
    let mut v = DivisiveGicParams::default().settings();
    v.a = 0.5;
    v.p = 0.125;
    v.o = 0.2;
    v.alpha = 0.25;
    v.kappa = 5.0;
    v.e = 2.0;
    v.b = 0.1;
    v.l = 0.9;
    v.s = 1.5;
    v.usual_rate = UsualRate::Fixed(0.05);
    let pair = divisive_gic_1(&DivisiveGicParams::new(v).unwrap(), &i).unwrap()[0].1;
    let pass = 0.125 + 0.875 * (3.5 / 5.0 + 1.5 / 2.0) / 2.0;
    let division = 3.5 / 4.0 - 0.5 / 2.0;
    let agreement = (3.5_f64 / 5.0 * 0.5 / 2.0).sqrt();
    let own = 0.1 * (1.0 - (-2.0_f64).exp());
    let lift = (1.0 + 1.5 * own).sqrt();
    close(pair.early(), pass * (0.2 + division) * lift);
    close(pair.later(), pass * (0.2 + agreement) * lift);
    let with = DivisiveGicInputs {
        visible: &[ID, CommentId::new(4)],
        neighbours: Some(&neighbours()),
        ..i
    };
    let pair = divisive_gic_1(&DivisiveGicParams::new(v).unwrap(), &with).unwrap()[0].1;
    let z = ((0.5_f64 + 5.0 * 0.05) / 9.0 / 0.05 - 1.0) / 2.0;
    let lift = (1.0 + 1.5 * (own + 0.9 * (1.0 - (-z).exp()))).sqrt();
    close(pair.early(), pass * (0.2 + division) * lift);
    close(pair.later(), pass * (0.2 + agreement) * lift);
}

#[test]
fn a_neighbour_with_no_excess_marks_receives_no_lift() {
    let groups = frame(&[(2, 1, 0), (0, 3, 0)]);
    let meta = MetaComments::none();
    let ids = [ID, CommentId::new(4)];
    let lists = neighbours();
    let marks = [(GroupId::new(0), ID, 1.0)];
    let i = DivisiveGicInputs {
        visible: &ids,
        marks: &marks,
        neighbours: Some(&lists),
        ..inputs(&groups, &meta)
    };
    let mut v = DivisiveGicParams::default().settings();
    v.usual_rate = UsualRate::Fixed(0.5);
    let pair = divisive_gic_1(&DivisiveGicParams::new(v).unwrap(), &i).unwrap()[1].1;
    assert_eq!(pair, TicketPair::new(v.w, v.w).unwrap());
}
