use super::pair::{Decision, challenge};
use super::*;
use sha2::{Digest, Sha256};

use super::test_data::*;
#[test]
fn check_size_identity_clock_and_nonfinite_inputs() {
    let (id, raw) = fixture(Variant::Votes);
    assert!(Snapshot::load(&raw, id, 900 + MAX_AGE_MS).is_some());
    for now in [899, 901 + MAX_AGE_MS] {
        assert!(Snapshot::load(&raw, id, now).is_none());
    }
    for bad in [
        Expected { zid: 2, ..id },
        Expected { tick: 5, ..id },
        Expected {
            last_vote_ms: 899,
            ..id
        },
        Expected {
            code: [5; 32],
            ..id
        },
        Expected {
            capture: [6; 32],
            ..id
        },
        Expected {
            chain: [7; 32],
            ..id
        },
        Expected {
            variant: Variant::Text,
            ..id
        },
        Expected {
            output_sha256: [4; 32],
            ..id
        },
    ] {
        assert!(Snapshot::load(&raw, bad, 901).is_none());
    }
    for (offset, corrupt) in [
        (0, vec![0]),
        (8, vec![9]),
        (9, vec![4]),
        (11, vec![3]),
        (128, 0_u32.to_be_bytes().to_vec()),
        (132, f64::NAN.to_be_bytes().to_vec()),
        (212, 72_u32.to_be_bytes().to_vec()),
        (344, f64::INFINITY.to_be_bytes().to_vec()),
        (360, 1e6_f64.to_be_bytes().to_vec()),
        (488, 0_i32.to_be_bytes().to_vec()),
    ] {
        let mut damaged = raw.clone();
        damaged[offset..offset + corrupt.len()].copy_from_slice(&corrupt);
        let bad = Expected {
            output_sha256: Sha256::digest(&damaged).into(),
            ..id
        };
        assert!(Snapshot::load(&damaged, bad, 901).is_none());
    }
    for len in [0, 339, raw.len() - 1] {
        let bytes = &raw[..len];
        let bad = Expected {
            output_sha256: Sha256::digest(bytes).into(),
            ..id
        };
        assert!(Snapshot::load(bytes, bad, 901).is_none());
    }
}

#[test]
fn refusal_boundaries() -> Result<(), Refusal> {
    let (id, raw) = fixture(Variant::Votes);
    let m = Snapshot::load(&raw, id, 900).ok_or(Refusal::Generation)?;
    let h = history();
    let active = Active {
        snapshot: &m,
        expected: &id,
        now_ms: 901,
    };
    let c = candidates::<65>();
    let query = ShadowInput {
        mode: Mode::Shadow,
        active: Some(active),
        history: &h,
        candidates: &c[..64],
    };
    assert_eq!(query.plan(Arm::Learning)?.probabilities().len(), 64);
    assert_eq!(query.plan(Arm::TextLearning).err(), Some(Refusal::Variant));
    assert!(m.contains(6) && !m.contains(73));
    for q in [
        ShadowInput {
            mode: Mode::default(),
            ..query
        },
        ShadowInput {
            history: &h[..4],
            ..query
        },
        ShadowInput {
            candidates: &[],
            ..query
        },
        ShadowInput {
            candidates: &c,
            ..query
        },
        ShadowInput {
            active: None,
            ..query
        },
        ShadowInput {
            active: Some(Active {
                now_ms: 899,
                ..active
            }),
            ..query
        },
    ] {
        assert!(q.plan(Arm::Learning).is_err());
    }
    let mut repeat = h;
    repeat[0] = repeat[1];
    assert_eq!(
        ShadowInput {
            history: &repeat,
            ..query
        }
        .plan(Arm::Learning)
        .err(),
        Some(Refusal::History)
    );
    for bad in [0., -1., f64::NAN, f64::INFINITY] {
        let one = [Candidate {
            base_weight: bad,
            ..c[0]
        }];
        assert_eq!(
            ShadowInput {
                candidates: &one,
                ..query
            }
            .plan(Arm::Base)
            .err(),
            Some(Refusal::Weight)
        );
    }
    for key in [0, 5, -1, 100] {
        let invalid = [c[0], Candidate { tid: key, ..c[1] }];
        assert!(
            ShadowInput {
                candidates: &invalid,
                ..query
            }
            .plan(Arm::Learning)
            .is_err()
        );
    }
    Ok(())
}

#[test]
fn tied_chances_mixture_and_unit_boundaries() -> Result<(), Refusal> {
    let (id, raw) = fixture(Variant::Votes);
    let m = Snapshot::load(&raw, id, 900).ok_or(Refusal::Generation)?;
    let h = history();
    let mut c = candidates::<2>();
    c[1].base_weight = 3.;
    let input = ShadowInput {
        mode: Mode::Shadow,
        active: Some(Active {
            snapshot: &m,
            expected: &id,
            now_ms: 901,
        }),
        history: &h,
        candidates: &c,
    };
    for (arm, first) in [
        (Arm::Uniform, 0.5),
        (Arm::Base, 0.25),
        (Arm::Learning, 0.5),
        (Arm::HalfLearning, 0.375),
        (Arm::Guarded, 0.25),
        (Arm::ProtectedMax, 0.5),
    ] {
        let p = input.plan(arm)?;
        assert_eq!(p.probabilities(), [first, 1. - first]);
        assert_eq!(p.draw(0.)?.index, 0);
        assert_eq!(p.draw(first)?.index, 1);
        assert_eq!(p.draw(1. - f64::EPSILON)?.index, 1);
        for invalid in [-1., f64::NAN, 1., f64::INFINITY] {
            assert!(p.draw(invalid).is_err());
        }
    }
    Ok(())
}

#[test]
fn maximum_uses_only_free_positive_mass_and_splits_ties() -> Result<(), Refusal> {
    let mut items = candidates::<7>();
    items[0].protected = protected(None, Some(false));
    items[1].protected = protected(Some(22), None);
    let base = [0.25, 0.125, 0., 0.0625, 0.125, 0.25, 0.1875];
    // The highest scores belong to unknowns or to an item with no mass.
    // Of the remaining items the first two tie within the inclusive cutoff.
    let scores = [1., 0.9, 0.8, 0.5 - TIE, 0.5, 0.5 - 2. * TIE, 0.1];
    let mut p = base;
    protected_max(&mut p, &scores, &items)?;
    assert_eq!(p, [0.25, 0.125, 0., 0.3125, 0.3125, 0., 0.]);
    for (item, mass) in items.iter_mut().zip(base) {
        item.protected = mass > 0.;
    }
    let mut p = base;
    protected_max(&mut p, &scores, &items)?;
    assert_eq!(p, base);
    Ok(())
}

#[test]
fn maximum_keeps_unknowns_and_declines_untrusted_inputs() -> Result<(), Refusal> {
    let (id, raw) = fixture(Variant::Votes);
    let snapshot = Snapshot::load(&raw, id, 901).ok_or(Refusal::Generation)?;
    let h = history();
    let mut c = candidates::<6>();
    for (item, weight) in c.iter_mut().zip([1., 3., 0., 4., 4., 4.]) {
        item.base_weight = weight;
    }
    c[3].protected = protected(None, Some(false));
    c[4].protected = protected(Some(50), None);
    c[5].protected = protected(Some(19), Some(false));
    let query = ShadowInput {
        mode: Mode::Shadow,
        active: Some(Active {
            snapshot: &snapshot,
            expected: &id,
            now_ms: 901,
        }),
        history: &h,
        candidates: &c,
    };
    let plan = query.plan(Arm::ProtectedMax)?;
    assert_eq!(plan.probabilities(), [0.125, 0.125, 0., 0.25, 0.25, 0.25]);
    assert_eq!(plan.draw(0.25)?.index, 3);
    let mut unseen = c;
    unseen[5].tid = 1000;
    assert_eq!(
        ShadowInput {
            candidates: &unseen,
            ..query
        }
        .plan(Arm::ProtectedMax)
        .err(),
        Some(Refusal::UnscopedStatement)
    );
    assert_eq!(
        ShadowInput {
            active: None,
            ..query
        }
        .plan(Arm::ProtectedMax)
        .err(),
        Some(Refusal::MissingSnapshot)
    );
    assert_eq!(
        ShadowInput {
            mode: Mode::Off,
            ..query
        }
        .plan(Arm::ProtectedMax)
        .err(),
        Some(Refusal::Off)
    );
    Ok(())
}

#[test]
fn pair_and_joint_law_agree_for_every_subset() -> Result<(), Refusal> {
    let mut comparisons = 0;
    let mut reversals = 0;
    let mut ties = 0;
    for variant in [Variant::Votes, Variant::Text] {
        let arm = if variant == Variant::Votes {
            Arm::Guarded
        } else {
            Arm::GuardedText
        };
        let (id, raw) = fixture(variant);
        let m = Snapshot::load(&raw, id, 900).ok_or(Refusal::Generation)?;
        let active = Some(Active {
            snapshot: &m,
            expected: &id,
            now_ms: 901,
        });
        let h = history();
        for mask in 0..64usize {
            let mut c = candidates::<6>();
            for (i, x) in c.iter_mut().enumerate() {
                x.protected = (mask >> i) & 1 == 1;
            }
            let query = ShadowInput {
                mode: Mode::Shadow,
                active,
                history: &h,
                candidates: &c,
            };
            let base = query.plan(Arm::Base)?;
            let desired = query.plan(arm)?;
            let q: f64 = c
                .iter()
                .zip(base.probabilities())
                .filter(|(x, _)| !x.protected)
                .map(|(_, p)| p)
                .sum();
            let mut observed = [0.; 6];
            for (i, &a) in c.iter().enumerate() {
                let p = base.probabilities()[i];
                for coin in [0.499, 0.5] {
                    if let Err(y) = challenge(Mode::Shadow, variant, a, coin) {
                        assert_eq!(y.tid, a.tid);
                        observed[i] += 0.5 * p;
                    } else {
                        for (j, &b) in c.iter().enumerate() {
                            if b.protected {
                                continue;
                            }
                            let query = challenge(Mode::Shadow, variant, a, coin)
                                .map_err(|_| Refusal::Off)?;
                            let winner = query.finish(active, &h, Some(b));
                            let chosen = if winner.tid == a.tid { i } else { j };
                            assert_eq!(winner.tid, c[chosen].tid);
                            comparisons += 1;
                            ties += usize::from(winner.decision == Decision::Tie);
                            reversals += usize::from(winner.decision == Decision::SecondBetter);
                            observed[chosen] += 0.5 * p * base.probabilities()[j] / q;
                        }
                    }
                }
            }
            for (i, &g) in desired.probabilities().iter().enumerate() {
                let p = base.probabilities()[i];
                assert!((g - observed[i]).abs() < 1e-13);
                if c[i].protected {
                    assert_eq!(g, p);
                }
                assert!(g >= 0.5 * p && g <= 1.5 * p + 1e-15);
            }
        }
    }
    assert!(comparisons > 1000 && ties > 0 && reversals > 0);
    Ok(())
}

#[test]
fn both_skip_and_failure_preserve_the_incumbent() -> Result<(), Refusal> {
    for (n, meta, should) in [
        (Some(19), Some(false), true),
        (Some(20), Some(false), false),
        (None, Some(false), true),
        (Some(25), None, true),
        (Some(100), Some(true), true),
    ] {
        assert_eq!(protected(n, meta), should);
    }
    let (id, raw) = fixture(Variant::Votes);
    let m = Snapshot::load(&raw, id, 900).ok_or(Refusal::Generation)?;
    let h = history();
    let [a, b] = candidates::<2>();
    let variant = Variant::Votes;
    let active = Active {
        snapshot: &m,
        expected: &id,
        now_ms: 901,
    };
    for (mode, first, coin) in [
        (Mode::Off, a, 0.7),
        (Mode::Shadow, a, 0.4),
        (
            Mode::Shadow,
            Candidate {
                protected: true,
                ..a
            },
            0.7,
        ),
        (Mode::Shadow, a, 1.),
        (Mode::Shadow, a, f64::NAN),
    ] {
        assert_eq!(
            challenge(mode, variant, first, coin).err().map(|x| x.tid),
            Some(a.tid)
        );
    }
    for (second, scope) in [
        (Some(a), Some(active)),
        (Some(b), None),
        (None, Some(active)),
        (Some(Candidate { tid: 100, ..b }), Some(active)),
        (Some(Candidate { tid: 2, ..b }), Some(active)),
        (
            Some(Candidate {
                protected: true,
                ..b
            }),
            Some(active),
        ),
        (
            Some(b),
            Some(Active {
                now_ms: 5,
                ..active
            }),
        ),
    ] {
        let stage = challenge(Mode::Shadow, variant, a, 0.6).map_err(|_| Refusal::Off)?;
        let outcome = stage.finish(scope, &h, second);
        assert_eq!(outcome.tid, a.tid);
        assert_ne!(outcome.decision, Decision::FirstBetter);
        assert_ne!(outcome.decision, Decision::Tie);
    }
    Ok(())
}

#[test]
fn optional_second_draw_is_with_replacement_and_checks_the_pool() -> Result<(), Refusal> {
    let [a, b, c, d] = candidates::<4>();
    let c = Candidate {
        protected: true,
        ..c
    };
    let d = Candidate {
        base_weight: 0.,
        ..d
    };
    let pool = [a, c, b, d];
    let stage = challenge(Mode::Shadow, Variant::Votes, a, 0.75).map_err(|_| Refusal::Off)?;
    assert_eq!(stage.second(&pool, 0.).map(|x| x.tid), Some(a.tid));
    assert_eq!(stage.second(&pool, 1. / 9.).map(|x| x.tid), Some(b.tid));
    assert_eq!(
        stage.second(&pool, 1. - f64::EPSILON).map(|x| x.tid),
        Some(b.tid)
    );
    assert!(stage.second(&pool, 1.).is_none());
    assert!(stage.second(&pool, f64::NAN).is_none());
    assert!(stage.second(&[b, c, d], 0.).is_none());
    assert!(stage.second(&[a, a], 0.).is_none());
    assert!(
        stage
            .second(
                &[Candidate {
                    base_weight: 4.,
                    ..a
                }],
                0.
            )
            .is_none()
    );
    assert!(
        stage
            .second(
                &[
                    a,
                    Candidate {
                        base_weight: -1.,
                        ..b
                    }
                ],
                0.
            )
            .is_none()
    );
    let large: Vec<Candidate> = (0..40001)
        .map(|i| Candidate {
            tid: i + 5,
            base_weight: 1.,
            protected: false,
        })
        .collect();
    assert_eq!(
        stage.second(&large[..40000], 0.5).map(|x| x.tid),
        Some(20005)
    );
    assert!(stage.second(&large, 0.5).is_none());
    Ok(())
}

#[test]
fn unsupported_candidates_retain_their_chance_but_a_history_hole_declines() -> Result<(), Refusal> {
    let (id, raw) = fixture(Variant::Votes);
    let m = Snapshot::load(&raw, id, 900).ok_or(Refusal::Generation)?;
    let h = history();
    for arm in [Arm::Guarded, Arm::ProtectedMax] {
        let mut c = candidates::<6>();
        c[3].protected = true;
        c[5].tid = 900;
        let q = ShadowInput {
            mode: Mode::Shadow,
            active: Some(Active {
                snapshot: &m,
                expected: &id,
                now_ms: 901,
            }),
            history: &h,
            candidates: &c,
        };
        assert_eq!(q.plan(arm).err(), Some(Refusal::UnscopedStatement));
        let reserved = q.reserve(arm)?;
        let original = q.plan(Arm::Base)?;
        for i in [3, 5] {
            assert_eq!(reserved.probabilities()[i], original.probabilities()[i]);
        }
        assert!((reserved.probabilities().iter().sum::<f64>() - 1.).abs() < 1e-14);
        assert!(reserved.utilities().is_none());
        let mut missing = h;
        missing[0].tid = 901;
        assert_eq!(
            (ShadowInput {
                history: &missing,
                ..q
            })
            .reserve(arm)
            .err(),
            Some(Refusal::UnscopedStatement)
        );
        let mut new = c;
        for (i, x) in new.iter_mut().enumerate() {
            x.tid = 900 + i as i32;
        }
        assert_eq!(
            (ShadowInput {
                candidates: &new,
                ..q
            })
            .reserve(arm)?
            .probabilities(),
            original.probabilities()
        );
    }
    Ok(())
}
