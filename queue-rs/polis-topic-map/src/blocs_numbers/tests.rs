#![allow(clippy::unwrap_used)]
use super::*;
use numerics::{Matrix, Pca, Random, TwoDimensional, leading_eigenvector, null_world};

fn capture(n: usize, m: usize) -> Capture {
    let mut c = Capture {
        schema: INPUT_SCHEMA.into(),
        source: Source {
            run: "public-fixture".into(),
            selection: "visible/1".into(),
            artifact_sha256: "a".repeat(64),
            embedding_sha256: String::new(),
            input_sha256: "b".repeat(64),
            capture_ms: 0,
            math_tick: 0,
        },
        storage_agree: StorageConvention::CURRENT.agree,
        submitted_statements: m,
        conversation_people: n,
        groups: Some(vec![
            Group {
                id: 0,
                label: "A".into(),
            },
            Group {
                id: 1,
                label: "B".into(),
            },
        ]),
        people: (0..n)
            .map(|i| Person {
                id: i as i64,
                group: if i % 7 == 0 {
                    None
                } else {
                    Some((i % 2) as i64)
                },
            })
            .collect(),
        statements: (0..m)
            .map(|j| {
                let mut embedding = vec![0.0; m + 1];
                embedding[j + 1] = 1.0;
                Statement {
                    id: j as i64,
                    text: format!("Public test statement {j}"),
                    position: [j as f64, 0.0],
                    topics: vec![TopicMembership {
                        level: 0,
                        cluster: (j % 3) as i64,
                    }],
                    embedding,
                }
            })
            .collect(),
        votes: Vec::new(),
    };
    c.source.embedding_sha256 = embedding_digest(&c.statements);
    c
}
fn add(c: &mut Capture, i: usize, j: usize, choice: VoteChoice) {
    c.votes.push(SparseVote {
        person: i as i64,
        statement: j as i64,
        storage_value: StorageConvention {
            agree: c.storage_agree,
        }
        .encode(choice),
    });
}
fn planted() -> Capture {
    let mut c = capture(256, 36);
    let mut rng = Random(604);
    for j in 24..30 {
        c.statements[j].embedding[0] = 2.0;
    }
    c.source.embedding_sha256 = embedding_digest(&c.statements);
    for i in 0..256 {
        for j in 0..36 {
            let bit = match j {
                0..=11 => i & 1,
                12..=23 => (i >> 1) & 1,
                24..=29 => (i >> 2) & 1,
                _ => (rng.next() % 2) as usize,
            };
            add(
                &mut c,
                i,
                j,
                if bit == 0 {
                    VoteChoice::Agree
                } else {
                    VoteChoice::Disagree
                },
            );
        }
    }
    c
}
fn wire(d: &Document) -> String {
    serde_json::to_string(d).unwrap()
}

#[test]
fn empty_capture_and_constant_votes_have_explicit_empty_states() {
    let c = capture(0, 0);
    let d = compute(&c).unwrap();
    assert!(d.sets.is_empty());
    assert!(matches!(d.evidence, Evidence::InsufficientEvidence));
    let mut c = capture(120, 12);
    for i in 0..120 {
        for j in 0..12 {
            add(&mut c, i, j, VoteChoice::Agree);
        }
    }
    let d = compute(&c).unwrap();
    assert!(d.sets.is_empty());
    assert!(matches!(d.evidence, Evidence::MeasuredZero));
    assert!(d.drawing.iter().all(|p| p.position.is_none()));
}
#[test]
fn ties_coalesce_or_refuse_never_choose_by_order() {
    let mut c = capture(1, 1);
    add(&mut c, 0, 0, VoteChoice::Agree);
    add(&mut c, 0, 0, VoteChoice::Agree);
    assert_eq!(compute(&c).unwrap().counts.latest_pairs, 1);
    add(&mut c, 0, 0, VoteChoice::Disagree);
    let a = compute(&c).unwrap_err();
    c.votes.reverse();
    assert_eq!(compute(&c).unwrap_err(), a);
    assert_eq!(a.reason, "ambiguous latest vote tie");
}
#[test]
fn storage_conventions_pass_missing_and_ungrouped_reconcile() {
    let mut c = capture(3, 3);
    add(&mut c, 0, 0, VoteChoice::Agree);
    add(&mut c, 1, 0, VoteChoice::Disagree);
    add(&mut c, 2, 1, VoteChoice::Pass);
    let a = compute(&c).unwrap();
    assert_eq!(
        a.statements[0].counts,
        VoteCounts {
            agree: 1,
            disagree: 1,
            pass: 0,
            missing: 1
        }
    );
    assert_eq!(a.statements[1].counts.pass, 1);
    assert_eq!(a.statements[2].counts.missing, 3);
    assert_eq!(a.counts.ungrouped_people, 1);
    assert_eq!(a.counts.grouped_people, 2);
    let old = StorageConvention {
        agree: c.storage_agree,
    };
    c.storage_agree = -c.storage_agree;
    for row in &mut c.votes {
        row.storage_value = StorageConvention {
            agree: c.storage_agree,
        }
        .encode(old.decode(Some(row.storage_value)).unwrap());
    }
    assert_eq!(wire(&a), wire(&compute(&c).unwrap()));
}
#[test]
fn bounds_and_bad_inputs_fail_before_dense_work() {
    let mut oversized_source = capture(0, 0);
    oversized_source.source.run = "x".repeat(MAX_DOCUMENT_BYTES);
    assert_eq!(
        compute(&oversized_source).unwrap_err().kind,
        FailureKind::SizeRefusal
    );
    let mut c = capture(2, 2);
    c.statements[0].embedding[0] = f64::INFINITY;
    assert_eq!(compute(&c).unwrap_err().kind, FailureKind::InvalidInput);
    let mut c = capture(1, 1);
    c.groups = None;
    assert_eq!(
        compute(&c).unwrap_err().kind,
        FailureKind::MissingPrerequisite
    );
    let mut c = capture(1, 1);
    c.statements[0].embedding.clear();
    assert_eq!(
        compute(&c).unwrap_err().reason,
        "original statement embeddings"
    );
    let mut c = capture(1, 1);
    c.submitted_statements = MAX_STATEMENTS + 1;
    assert_eq!(compute(&c).unwrap_err().kind, FailureKind::SizeRefusal);
    let mut c = capture(2001, 1000);
    for j in 0..1000 {
        c.statements[j].embedding = vec![1.0];
        add(&mut c, 0, j, VoteChoice::Pass);
    }
    c.source.embedding_sha256 = embedding_digest(&c.statements);
    assert_eq!(
        compute(&c).unwrap_err().reason,
        "person by statement cell limit"
    );
}
#[test]
fn canonical_selector_and_embedding_identity() {
    let mut c = capture(0, 6);
    let t = TopicMembership {
        level: 0,
        cluster: 0,
    };
    let a = topic_selector(&c, t.clone());
    assert_eq!(a.ids, vec![0, 3]);
    c.statements.reverse();
    let b = topic_selector(&c, t);
    assert_eq!(a, b);
    assert_eq!(c.source.embedding_sha256, embedding_digest(&c.statements));
    c.statements[0].embedding[0] = 0.2;
    assert_eq!(compute(&c).unwrap_err().reason, "embedding digest mismatch");
}
#[test]
fn cosine_selection_uses_original_vectors_and_stable_ties() {
    let mut c = capture(0, 8);
    for s in &mut c.statements {
        s.embedding[0] = 2.0;
    }
    c.statements[7].embedding = c.statements[0].embedding.clone();
    let refs = c.statements.iter().collect::<Vec<_>>();
    let a = Geometry::new(&refs);
    let selected = a.neighbours(0, &[true; 8]);
    assert!(!selected.contains(&7));
    assert!(selected.windows(2).all(|w| w[0] < w[1]));
    for s in &mut c.statements {
        s.position = [1e9, 1e9];
    }
    let refs = c.statements.iter().collect::<Vec<_>>();
    let b = Geometry::new(&refs);
    assert_eq!(a.similarity, b.similarity);
}
#[test]
fn pair_score_and_every_time_have_different_denominators() {
    let mut c = capture(120, 3);
    for i in 0..120 {
        add(&mut c, i, 0, VoteChoice::Agree);
        add(&mut c, i, 1, VoteChoice::Agree);
        add(&mut c, i, 2, VoteChoice::Pass);
    }
    let p = prepare(&c).unwrap();
    let core = Core {
        columns: vec![0, 1, 2],
        orientations: vec![VoteChoice::Agree; 3],
        minimum: 1.0,
    };
    assert_eq!(core.pair_score(&p.matrix), Some((1.0, 120)));
    assert_eq!(core.counts(&p.matrix, 0..120).eligible(), 0);
}
#[test]
fn across_groups_requires_every_group_and_includes_ungrouped_in_totals() {
    let counts = Classes {
        consistent_for: 60,
        consistent_against: 20,
        mixed: 20,
        too_few: 0,
    };
    let mut groups = vec![
        GroupCounts {
            group: Some(0),
            people: 50,
            counts: Classes {
                consistent_for: 40,
                consistent_against: 0,
                mixed: 10,
                too_few: 0,
            },
            expected: Expected::default(),
        },
        GroupCounts {
            group: Some(1),
            people: 50,
            counts: Classes {
                consistent_for: 20,
                consistent_against: 20,
                mixed: 10,
                too_few: 0,
            },
            expected: Expected::default(),
        },
    ];
    let a = across(&counts, &groups);
    assert_eq!(a.smallest_to_largest, Some(0.5));
    assert!(a.supported);
    assert!(!across(&counts, &groups[..1]).supported);
    assert!(!across(&counts, &[]).supported);
    groups[1].counts = Classes::default();
    assert!(!across(&counts, &groups).supported);
}
#[test]
fn pca_and_symmetric_eigensolve_reference_values() {
    let v = Matrix {
        n: 4,
        m: 2,
        x: vec![2.0, 0.0, -2.0, 0.0, 0.0, 1.0, 0.0, -1.0],
    };
    let p = Pca::fit(&v, 2);
    assert!(p.axes[0][0] > 0.999999);
    assert!(p.axes[1][1] > 0.999999);
    assert_eq!(p.means, vec![0.0, 0.0]);
    // Largest algebraic eigenvalue is 2, although the negative eigenvalue has
    // greater magnitude. Power iteration alone would choose the wrong axis.
    let u = leading_eigenvector(vec![-5.0, 0.0, 0.0, 2.0], 2);
    assert!(u[1] > 0.999999);
}
#[test]
fn null_preserves_masks_and_all_statement_totals() {
    let mut c = planted();
    c.votes.retain(|r| (r.person + r.statement) % 11 != 0);
    let p = prepare(&c).unwrap();
    let fitted = TwoDimensional::fit(&p.matrix).fitted(&p.matrix);
    for seed in 0..RULE.null_worlds {
        let world = null_world(&p.matrix, &fitted, seed as u64);
        for j in 0..world.m {
            let mut a = Vec::new();
            let mut b = Vec::new();
            for i in 0..world.n {
                assert_eq!(p.matrix.at(i, j).is_nan(), world.at(i, j).is_nan());
                if world.at(i, j).is_finite() {
                    a.push(p.matrix.at(i, j));
                    b.push(world.at(i, j));
                }
            }
            a.sort_by(f64::total_cmp);
            b.sort_by(f64::total_cmp);
            assert_eq!(a, b);
        }
    }
}
#[test]
fn public_map_fixtures_keep_positions_and_topics_and_refuse_missing_embeddings() {
    for fixture in [
        include_str!("../../tests/fixtures/biodiversity/proximity.json"),
        include_str!("../../tests/fixtures/bg2050/proximity.json"),
    ] {
        let points: crate::Proximity = serde_json::from_str(fixture).unwrap();
        let mut c = capture(0, 0);
        c.statements = points
            .proximity_data
            .into_iter()
            .map(|p| Statement {
                id: p.comment_id,
                text: format!("Public statement {}", p.comment_id),
                position: [p.umap_x, p.umap_y],
                topics: p
                    .clusters
                    .into_iter()
                    .filter(|(_, cluster)| *cluster >= 0)
                    .map(|(level, cluster)| TopicMembership {
                        level: level.parse().unwrap(),
                        cluster,
                    })
                    .collect(),
                embedding: Vec::new(),
            })
            .collect();
        c.submitted_statements = c.statements.len();
        assert!(c.statements.len() > 100);
        assert_eq!(
            compute(&c).unwrap_err().reason,
            "original statement embeddings"
        );
        // Synthetic unit embeddings are explicitly only for exercising the
        // empty computation with these public map positions and memberships.
        for s in &mut c.statements {
            s.embedding = vec![1.0];
        }
        c.source.embedding_sha256 = embedding_digest(&c.statements);
        let result = compute(&c);
        if c.statements.len() > MAX_ELIGIBLE_STATEMENTS {
            // The full public map alone exceeds the fixed document ceiling.
            // Never truncate statements or raise a limit to fit an example.
            assert_eq!(result.unwrap_err().kind, FailureKind::SizeRefusal);
            continue;
        }
        let d = result.unwrap();
        assert!(d.sets.is_empty());
        assert!(!d.topic_sets.is_empty());
        assert_eq!(d.statements.len(), c.statements.len());
        for s in &c.statements {
            assert_eq!(
                d.statements.iter().find(|x| x.id == s.id).unwrap().position,
                s.position
            );
        }
    }
}
#[test]
fn planted_residual_bloc_passes_the_whole_pipeline_and_is_deterministic() {
    let mut c = planted();
    let a = compute(&c).unwrap();
    assert!(!a.sets.is_empty(), "{}", wire(&a));
    for b in &a.sets {
        assert_eq!(b.validation.len(), RULE.half_splits);
        assert!(b.held_out_excess >= RULE.minimum_excess);
        assert!(b.minimum_signed_correlation >= RULE.minimum_signed_correlation);
        assert!(b.counts.eligible() >= 100);
        assert_eq!(
            b.counts.eligible() + b.counts.too_few,
            a.counts.captured_people
        );
        assert_eq!(
            b.orientations[b
                .core
                .iter()
                .position(|&j| j == b.heading_statement)
                .unwrap()],
            VoteChoice::Agree
        );
        for r in &b.validation {
            assert!(r.signal_gain > 2.0 * r.signal_standard_error);
            assert!(r.pair_people >= 20);
            assert!(r.null_pair_people_minimum >= 20);
        }
    }
    let text = wire(&a);
    assert!(!text.contains("storage_value"));
    assert!(!text.contains("person_id"));
    assert!(!text.contains("NaN"));
    c.statements.reverse();
    c.people.reverse();
    c.votes.reverse();
    assert_eq!(wire(&compute(&c).unwrap()), text);
}
#[test]
fn whole_pipeline_reselects_on_null_conversations() {
    let mut c = planted();
    let p = prepare(&c).unwrap();
    let fitted = TwoDimensional::fit(&p.matrix).fitted(&p.matrix);
    let worlds: Vec<_> = (0..RULE.null_worlds)
        .map(|seed| null_world(&p.matrix, &fitted, 7000 + seed as u64))
        .collect();
    drop(p);
    for world in worlds {
        c.votes.clear();
        for i in 0..world.n {
            for j in 0..world.m {
                add(&mut c, i, j, choice(world.at(i, j)).unwrap());
            }
        }
        assert!(compute(&c).unwrap().sets.is_empty());
    }
}
#[test]
fn only_two_vote_dimensions_do_not_create_a_bloc() {
    let mut c = planted();
    for row in &mut c.votes {
        if row.statement >= 24 {
            let yes = if row.statement % 2 == 0 {
                row.person % 2 == 0
            } else {
                (row.person / 2) % 2 == 0
            };
            row.storage_value = StorageConvention::CURRENT.encode(if yes {
                VoteChoice::Agree
            } else {
                VoteChoice::Disagree
            });
        }
    }
    assert!(compute(&c).unwrap().sets.is_empty());
}

#[test]
fn biodiversity_public_export_agree_counts_match_recorded_report() {
    use crate::report_numbers::votes::SOURCE_AGREE_EXPORT;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../delphi/real_data");
    let directory = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-biodiversity")
        })
        .unwrap();
    let files: Vec<_> = std::fs::read_dir(directory)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let votes_file = files
        .iter()
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("-votes.csv")
        })
        .unwrap();
    let math_file = files
        .iter()
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with("_math_blob.json")
        })
        .unwrap();
    let math: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(math_file).unwrap()).unwrap();
    let report: serde_json::Value = serde_json::from_str(include_str!(
        "../../../polis-contracts/tests/fixtures/topic-report/biodiversity.inputs.json"
    ))
    .unwrap();
    let prox: crate::Proximity = serde_json::from_str(include_str!(
        "../../tests/fixtures/biodiversity/proximity.json"
    ))
    .unwrap();
    let mut c = capture(0, 0);
    c.statements = prox
        .proximity_data
        .into_iter()
        .map(|p| Statement {
            id: p.comment_id,
            text: format!("Public statement {}", p.comment_id),
            position: [p.umap_x, p.umap_y],
            topics: p
                .clusters
                .into_iter()
                .filter(|(_, g)| *g >= 0)
                .map(|(l, cluster)| TopicMembership {
                    level: l.parse().unwrap(),
                    cluster,
                })
                .collect(),
            embedding: Vec::new(),
        })
        .collect();
    c.submitted_statements = c.statements.len();
    let visible: BTreeSet<_> = c.statements.iter().map(|s| s.id).collect();
    // Source convention is explicit; no raw export number enters capture.
    let source = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut latest: BTreeMap<(i64, i64), (u64, VoteChoice)> = BTreeMap::new();
    for line in std::fs::read_to_string(votes_file).unwrap().lines().skip(1) {
        let fields: Vec<_> = line.split(',').collect();
        let statement: i64 = fields[2].parse().unwrap();
        if !visible.contains(&statement) {
            continue;
        }
        let person: i64 = fields[3].parse().unwrap();
        let timestamp: u64 = fields[0].parse().unwrap();
        let choice = source.decode(Some(fields[4].parse().unwrap())).unwrap();
        let key = (person, statement);
        if let Some((previous, old)) = latest.get(&key) {
            if *previous > timestamp {
                continue;
            }
            if *previous == timestamp {
                assert_eq!(*old, choice);
            }
        }
        latest.insert(key, (timestamp, choice));
    }
    let bases = &math["base-clusters"];
    let base_members: BTreeMap<_, _> = bases["id"]
        .as_array()
        .unwrap()
        .iter()
        .zip(bases["members"].as_array().unwrap())
        .map(|(id, members)| (id.as_i64().unwrap(), members.as_array().unwrap()))
        .collect();
    let mut membership = BTreeMap::new();
    let mut groups = Vec::new();
    for group in math["group-clusters"].as_array().unwrap() {
        let id = group["id"].as_i64().unwrap();
        groups.push(Group {
            id,
            label: format!("Group {id}"),
        });
        for base in group["members"].as_array().unwrap() {
            for person in base_members[&base.as_i64().unwrap()] {
                membership.insert(person.as_i64().unwrap(), id);
            }
        }
    }
    c.groups = Some(groups);
    c.people = latest
        .keys()
        .map(|(p, _)| *p)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|id| Person {
            id,
            group: membership.get(&id).copied(),
        })
        .collect();
    c.conversation_people = c.people.len();
    c.votes = latest
        .into_iter()
        .map(|((person, statement), (_, choice))| SparseVote {
            person,
            statement,
            storage_value: StorageConvention::CURRENT.encode(choice),
        })
        .collect();
    assert_eq!(
        compute(&c).unwrap_err().reason,
        "original statement embeddings"
    );
    // Unit embeddings only exercise counts/empty output; they assert no real
    // semantic neighbours. Original vectors are absent from public fixtures.
    for s in &mut c.statements {
        s.embedding = vec![1.0];
    }
    c.source.embedding_sha256 = embedding_digest(&c.statements);
    let d = compute(&c).unwrap();
    assert!(d.sets.is_empty());
    let recorded = &report["inputs"]["comments"][0];
    let statement = d
        .statements
        .iter()
        .find(|s| s.id == recorded["id"].as_i64().unwrap())
        .unwrap();
    assert_eq!(
        statement.counts.agree,
        recorded["votes"]["agree"].as_u64().unwrap() as usize
    );
    assert_eq!(
        statement.counts.disagree,
        recorded["votes"]["disagree"].as_u64().unwrap() as usize
    );
    assert_eq!(
        statement.counts.pass,
        recorded["votes"]["pass"].as_u64().unwrap() as usize
    );
    assert_eq!(statement.counts.agree, 45);
    assert!(d.counts.ungrouped_people > 0);
}

#[test]
fn held_out_targets_and_near_copies_never_enter_predictor_scores() {
    let c = planted();
    let p = prepare(&c).unwrap();
    let train = p.matrix.rows(&(0..128).collect::<Vec<_>>());
    let mut held = p.matrix.rows(&(128..256).collect::<Vec<_>>());
    let fitted = Pca::fit(&train, 6);
    let before = fitted.scores(&held, &[24, 25]);
    for i in 0..held.n {
        held.x[i * held.m + 24] = f64::NAN;
        held.x[i * held.m + 25] = VoteChoice::Pass.semantic_value();
    }
    assert_eq!(before, fitted.scores(&held, &[24, 25]));
    assert_eq!(fitted.means, Pca::fit(&train, 6).means);
}

#[test]
fn mandatory_repeat_support_is_not_averaged_away() {
    let mut c = planted();
    c.votes.retain(|r| r.person < 90);
    let d = compute(&c).unwrap();
    assert!(d.sets.is_empty());
    assert_eq!(d.counts.completely_validated_seeds, 0);
    assert!(matches!(d.evidence, Evidence::InsufficientEvidence));
}

#[test]
fn stored_topic_and_geometric_selectors_use_the_same_numerical_gates() {
    let mut c = planted();
    let topic = TopicMembership {
        level: 1,
        cluster: 5,
    };
    for j in 24..30 {
        c.statements[j].topics.push(topic.clone());
    }
    let selected = topic_selector(&c, topic);
    let d = compute_selected(&c, &selected).unwrap();
    assert!(!d.sets.is_empty());
    assert!(
        d.sets
            .iter()
            .all(|b| b.selector == selected && b.core.iter().all(|id| selected.ids.contains(id)))
    );
    let geometric = neighbourhood_selector(&c, 24).unwrap();
    assert!(!compute_selected(&c, &geometric).unwrap().sets.is_empty());
    let mut wrong = geometric;
    wrong.ids.remove(0);
    assert_eq!(
        compute_selected(&c, &wrong).unwrap_err().kind,
        FailureKind::InvalidInput
    );
}

#[test]
fn support_variance_pair_and_core_boundaries_are_fixed() {
    let mut c = capture(50, 6);
    for i in 0..50 {
        for j in 0..6 {
            add(
                &mut c,
                i,
                j,
                if i < 10 {
                    VoteChoice::Agree
                } else if i < 20 {
                    VoteChoice::Disagree
                } else {
                    VoteChoice::Pass
                },
            );
        }
    }
    let p = prepare(&c).unwrap();
    assert!(analysis::split_statements(&p.matrix).iter().all(|x| *x));
    let smaller = p.matrix.rows(&(0..49).collect::<Vec<_>>());
    assert!(analysis::split_statements(&smaller).iter().all(|x| !*x));
    let core = Core {
        columns: vec![0, 1, 2],
        orientations: vec![VoteChoice::Agree; 3],
        minimum: 1.0,
    };
    assert_eq!(core.pair_score(&p.matrix), Some((1.0, 20)));
    let nineteen = p.matrix.rows(&(1..50).collect::<Vec<_>>());
    assert!(core.pair_score(&nineteen).is_none());
    let independent = Matrix {
        n: 32,
        m: 6,
        x: (0..32)
            .flat_map(|i| (0..6).map(move |j| if j == 5 { 0.0 } else { ((i >> j) & 1) as f64 }))
            .collect(),
    };
    let pruned = Core::fit(&independent, &[0, 1, 2, 3, 4, 5]);
    assert_eq!(pruned.columns, vec![3, 4, 5]);
    assert_eq!(pruned.minimum, 0.0);
}

#[test]
fn opposing_statement_orientations_align_people_without_flipping_raw_choices() {
    let mut c = capture(40, 5);
    for i in 0..40 {
        for j in 0..5 {
            let agrees = (i < 20) != (j % 2 == 1);
            add(
                &mut c,
                i,
                j,
                if agrees {
                    VoteChoice::Agree
                } else {
                    VoteChoice::Disagree
                },
            );
        }
    }
    let p = prepare(&c).unwrap();
    let geometry = Geometry::new(&p.statements);
    let mut core = Core::fit(&p.matrix, &[0, 1, 2, 3, 4]);
    assert_eq!(core.orient_heading(&geometry), 0);
    assert_eq!(
        core.orientations,
        vec![
            VoteChoice::Agree,
            VoteChoice::Disagree,
            VoteChoice::Agree,
            VoteChoice::Disagree,
            VoteChoice::Agree
        ]
    );
    assert!((core.minimum - 1.0).abs() < 1e-12);
    assert_eq!(core.pair_score(&p.matrix), Some((1.0, 40)));
    let counts = core.counts(&p.matrix, 0..40);
    assert_eq!(counts.consistent_for, 20);
    assert_eq!(counts.consistent_against, 20);
    assert_eq!(choice(p.matrix.at(0, 1)), Some(VoteChoice::Disagree));
    let eigen = leading_eigenvector(vec![1.0, 0.5, 0.5, 1.0], 2);
    let expected = 0.5_f64.sqrt();
    assert!((eigen[0] - expected).abs() < 1e-12);
    assert!((eigen[1] - expected).abs() < 1e-12);
}

#[test]
fn missing_neighbour_observations_are_not_measured_zero() {
    let mut c = capture(256, 10);
    c.groups = Some(vec![]);
    for person in &mut c.people {
        person.group = None;
    }
    for (j, statement) in c.statements.iter_mut().enumerate() {
        statement.embedding = vec![0.0; 10];
        if (1..5).contains(&j) {
            statement.embedding[0] = 0.8;
            statement.embedding[j] = 0.6;
        } else {
            statement.embedding[j] = 1.0;
        }
    }
    c.source.embedding_sha256 = embedding_digest(&c.statements);
    for i in 0..256 {
        for j in 0..10 {
            if !(1..5).contains(&j) || i < 49 {
                add(
                    &mut c,
                    i,
                    j,
                    if i % 2 == 0 {
                        VoteChoice::Agree
                    } else {
                        VoteChoice::Disagree
                    },
                );
            }
        }
    }
    let document = compute(&c).unwrap();
    assert_eq!(document.counts.geometric_seeds, 1);
    assert!(document.sets.is_empty());
    assert!(matches!(document.evidence, Evidence::InsufficientEvidence));
    // The same geometry with fully observed constant neighbours has a
    // measured variance failure, not a missing-observation failure.
    c.votes.retain(|v| !(1..5).contains(&v.statement));
    for i in 0..256 {
        for j in 1..5 {
            add(&mut c, i, j, VoteChoice::Agree);
        }
    }
    assert!(matches!(
        compute(&c).unwrap().evidence,
        Evidence::MeasuredZero
    ));
}

#[test]
fn repeat_training_is_independent_of_earlier_failures_and_current_held_out_votes() {
    let mut c = planted();
    let mut order: Vec<_> = (0..256).collect();
    Random(RULE.split_seed + 1).shuffle(&mut order);
    let training: BTreeSet<_> = order[..128].iter().copied().collect();
    let observed: BTreeSet<_> = order[..80].iter().copied().collect();
    // This seed has sufficient observations in repeat one's training half,
    // but relies on repeat one's held-out people to be eligible in repeat zero.
    c.votes.retain(|v| {
        v.statement != 24
            || !training.contains(&(v.person as usize))
            || observed.contains(&(v.person as usize))
    });
    let mut changed = c.clone();
    changed
        .votes
        .retain(|v| v.statement != 24 || training.contains(&(v.person as usize)));
    let a = prepare(&c).unwrap();
    let b = prepare(&changed).unwrap();
    for &i in &training {
        for j in 0..a.matrix.m {
            assert_eq!(a.matrix.at(i, j).to_bits(), b.matrix.at(i, j).to_bits());
        }
    }
    let trace = |p: &Prepared<'_>| {
        let geometry = Geometry::new(&p.statements);
        let mut traces = Vec::new();
        analysis::validate_observed(&p.matrix, &geometry, &p.statements, None, |repeat, t| {
            traces.push((
                repeat,
                t.candidates.clone(),
                t.signals.clone(),
                t.cores.clone(),
            ));
        });
        traces
    };
    let a = trace(&a);
    let b = trace(&b);
    assert!(
        a[0].3.contains_key(&24),
        "baseline seed passes the earlier signal gate"
    );
    assert!(
        !b[0].1.contains_key(&24),
        "changed seed fails earlier support"
    );
    assert!(a[1].1.contains_key(&24));
    assert!(!a[1].2.is_empty());
    assert!(!a[1].3.is_empty());
    // Includes candidates, selected component counts, gains/standard errors,
    // fitted core columns, orientations and minimum signed correlations.
    assert_eq!(a[1], b[1]);
}
