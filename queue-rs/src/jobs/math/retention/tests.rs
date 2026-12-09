#![allow(clippy::unwrap_used)]

use super::*;
use MathKind::{Kmeans, Pca, Repness, RoutingWeights};
use Removal::{ResultOnly, WholeJob};
use std::time::{Duration, UNIX_EPOCH};

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn digest(n: u128) -> String {
    format!("{n:064x}")
}

fn binding(job: u128) -> BoundResult {
    BoundResult {
        job: id(job),
        output_digest: digest(job),
    }
}

fn keep(n: usize) -> NonZeroUsize {
    NonZeroUsize::new(n).unwrap()
}

struct Fixture {
    program: Program,
    rows: Rows,
    pages: BTreeMap<Uuid, Candidates>,
}

impl Fixture {
    fn math() -> Self {
        Self {
            program: Program::Math {
                zid: 1,
                label: "test".into(),
            },
            rows: Rows {
                chains: BTreeMap::new(),
                results: BTreeMap::new(),
                frames: vec![],
                manifests: BTreeMap::new(),
                records: BTreeMap::new(),
                inputs: BTreeSet::new(),
                refused: BTreeSet::new(),
            },
            pages: BTreeMap::new(),
        }
    }

    fn routing() -> Self {
        let mut f = Self::math();
        f.program = Program::Routing {
            keys: BTreeSet::from([ChainKey::of(b"rule")]),
        };
        f
    }

    // Job IDs run consecutively from root; order keys can skip or restart.
    fn chain(&mut self, root: u128, kind: MathKind, parent: Option<u128>, ticks: &[i64]) {
        let key = if kind == RoutingWeights {
            ChainKey::of(b"rule")
        } else {
            chain_key(1, "test", kind, parent.map(id))
        };
        let mut page = Candidates::default();
        let mut previous = None;
        for (i, &order) in ticks.iter().enumerate() {
            let n = root + i as u128;
            let record = format!("run-{n}");
            let folded_in = parent
                .and_then(|p| {
                    self.rows
                        .results
                        .iter()
                        .find(|(_, r)| r.root == id(p) && r.order == order)
                })
                .map(|(&job, r)| BoundResult {
                    job,
                    output_digest: r.output_digest.clone(),
                });
            self.rows
                .records
                .insert(record.clone(), RunRecord { folded_in });
            self.rows.results.insert(
                id(n),
                StoredResult {
                    root: id(root),
                    order,
                    output_digest: digest(n),
                    input_digest: Some(record),
                },
            );
            let candidate = || Candidate {
                job: id(n),
                previous,
                order,
                state: "succeeded".into(),
                has_result: true,
            };
            page.oldest.push(candidate());
            page.from_tail.push(candidate());
            previous = Some(id(n));
        }
        page.from_tail.reverse();
        let last = &page.from_tail[0];
        let c = Chain {
            key,
            kind,
            state: ChainState::Active,
            created: UNIX_EPOCH + Duration::from_secs(root as u64),
            root_order: ticks[0],
            tail: Tail {
                job: last.job,
                previous: last.previous,
                source: format!("tick:{}", last.order),
                state: Some("succeeded".into()),
                newest: Some(last.job),
                unexpected_successor: None,
            },
        };
        self.rows.chains.insert(id(root), c);
        self.pages.insert(id(root), page);
    }

    fn end(&mut self, root: u128) {
        self.rows.chains.get_mut(&id(root)).unwrap().state = ChainState::Superseded;
    }

    fn unfinished(&mut self, root: u128, state: &str, upstream: Option<u128>, start: Option<u128>) {
        let c = self.rows.chains.get_mut(&id(root)).unwrap();
        let t = &mut c.tail;
        t.state = Some(state.into());
        t.newest = t.previous;
        self.rows.results.remove(&t.job);
        let page = self.pages.get_mut(&id(root)).unwrap();
        page.oldest.retain(|r| r.job != t.job);
        page.from_tail[0].state = state.into();
        page.from_tail[0].has_result = false;
        let manifest = format!("manifest-{}", t.job);
        let capture = format!("capture-{}", t.job);
        let seed =
            (t.previous.is_none() && c.kind != RoutingWeights).then(|| format!("seed-{}", t.job));
        self.rows.inputs.insert(capture.clone());
        self.rows.inputs.extend(seed.clone());
        self.rows.frames.push(AdmissionFrame {
            schema: ADMISSION_SCHEMA.into(),
            kind: c.kind.name().into(),
            chain_key: c.key.as_str().into(),
            source_id: t.source.clone(),
            order_key: page.from_tail[0].order,
            previous_job_id: t.previous.map(|p| p.to_string()),
            manifest_sha256: manifest.clone(),
        });
        self.rows.manifests.insert(
            manifest,
            Manifest {
                capture,
                seed,
                previous: t.previous.map(|p| binding(p.as_u128())),
                upstream: upstream.map(binding),
                pca_start: start.map(binding),
            },
        );
    }

    fn plan(&self, n: usize) -> Result<Vec<Removal>, NoPlan> {
        plan(&self.program, keep(n), Ok(&self.rows), &self.pages)
    }

    fn two_updates() -> Self {
        let mut f = Self::math();
        f.chain(10, Pca, None, &[1, 2]);
        f.chain(20, Kmeans, Some(10), &[1, 2]);
        f.chain(30, Repness, Some(20), &[1, 2]);
        f
    }
}

#[test]
fn retention_keeps_only_the_newest_after_the_second_update() {
    let f = Fixture::two_updates();
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(30)),
            ResultOnly(id(20)),
            ResultOnly(id(10))
        ])
    );
    let p = protect(&f.program, keep(1), Ok(&f.rows)).unwrap();
    assert_eq!(
        p.excluded_results(),
        &BTreeSet::from([id(11), id(21), id(31)])
    );
}

#[test]
fn two_results_per_active_chain_and_oldest_middle_first() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.pages.get_mut(&id(10)).unwrap().oldest.reverse();
    assert_eq!(
        f.plan(2),
        Ok(vec![ResultOnly(id(10)), WholeJob(id(11)), WholeJob(id(12))])
    );
}

#[test]
fn downstream_counts_and_folded_in_survive_different_update_rates() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.chain(20, Kmeans, Some(10), &[1, 2, 3]);
    f.chain(30, Repness, Some(20), &[1]);
    // PCA 3 is folded in; 4 and 5 feed the next k-means count. K-means
    // 2 and 3 feed the next representativeness count.
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(20)),
            ResultOnly(id(10)),
            WholeJob(id(11))
        ])
    );
}

#[test]
fn queued_repness_opens_the_bound_kmeans_runs_folded_in_pca() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3]);
    f.chain(20, Kmeans, Some(10), &[1, 2, 3]);
    f.chain(30, Repness, Some(20), &[1, 2]);
    f.unfinished(30, "queued", Some(21), None);
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(20)), ResultOnly(id(10))]));
    f.rows.records.remove("run-21");
    assert_eq!(f.plan(1), Err(NoPlan(Read::RunRecords, Failure::Missing)));
}

#[test]
fn a_superseded_pca_result_can_still_be_folded_in() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3]);
    f.chain(20, Kmeans, Some(10), &[1, 2]);
    f.end(10);
    f.chain(40, Pca, None, &[4]);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(20)),
            ResultOnly(id(10)),
            WholeJob(id(12))
        ])
    );
}

#[test]
fn a_reseed_keeps_pca_start_then_ended_chains_go_downstream_first() {
    let mut f = Fixture::two_updates();
    for root in [10, 20, 30] {
        f.end(root);
    }
    f.chain(40, Pca, None, &[3]);
    f.unfinished(40, "queued", None, Some(11));
    assert_eq!(
        f.plan(1),
        Ok(vec![
            WholeJob(id(31)),
            WholeJob(id(30)),
            WholeJob(id(21)),
            WholeJob(id(20)),
            ResultOnly(id(10))
        ])
    );
    f.chain(40, Pca, None, &[3]);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            WholeJob(id(31)),
            WholeJob(id(30)),
            WholeJob(id(21)),
            WholeJob(id(20)),
            WholeJob(id(11)),
            WholeJob(id(10))
        ])
    );
}

#[test]
fn a_bounded_or_missing_child_page_does_not_release_its_ancestry() {
    let mut f = Fixture::two_updates();
    for root in [10, 20, 30] {
        f.end(root);
    }
    f.chain(40, Pca, None, &[3]);
    f.pages.get_mut(&id(30)).unwrap().from_tail.truncate(1);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            WholeJob(id(31)),
            ResultOnly(id(20)),
            WholeJob(id(21)),
            ResultOnly(id(10)),
            WholeJob(id(11))
        ])
    );
    f.pages.remove(&id(30));
    assert!(!f.plan(1).unwrap().contains(&WholeJob(id(20))));
}

#[test]
fn newest_due_chain_keeps_its_dead_tail_and_newest_result() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2]);
    f.end(10);
    f.chain(20, Pca, None, &[1, 2, 3]);
    f.unfinished(20, "dead", None, None);
    f.rows.chains.get_mut(&id(20)).unwrap().state = ChainState::Stopped;
    assert_eq!(
        f.plan(1),
        Ok(vec![WholeJob(id(11)), WholeJob(id(10)), ResultOnly(id(20))])
    );
}

#[test]
fn routing_keeps_a_served_middle_and_the_fallback_across_supersession() {
    let mut f = Fixture::routing();
    f.chain(10, RoutingWeights, None, &[1, 20, 100, 101]);
    f.unfinished(10, "dead", None, None);
    f.end(10);
    f.chain(20, RoutingWeights, None, &[20]);
    f.end(20);
    f.chain(30, RoutingWeights, None, &[10]);
    let before = f.plan(1).unwrap();
    assert_eq!(
        before,
        vec![
            ResultOnly(id(10)),
            WholeJob(id(11)),
            WholeJob(id(13)),
            WholeJob(id(20))
        ]
    );
    f.end(30);
    assert_eq!(f.plan(1).unwrap(), before);
}

#[test]
fn routing_serving_tie_uses_the_smaller_job_id() {
    let mut f = Fixture::routing();
    for (root, tick) in [(10, 30), (20, 30), (30, 10)] {
        f.chain(root, RoutingWeights, None, &[tick]);
        f.end(root);
    }
    assert_eq!(f.plan(1), Ok(vec![WholeJob(id(20))]));
}

#[test]
fn ended_running_routing_job_keeps_its_previous_by_id_and_digest() {
    let mut f = Fixture::routing();
    f.chain(10, RoutingWeights, None, &[1, 2, 3]);
    f.unfinished(10, "running", None, None);
    f.end(10);
    f.chain(20, RoutingWeights, None, &[4]);
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
    let m = f.rows.manifests.values_mut().next().unwrap();
    m.previous.as_mut().unwrap().output_digest = digest(999);
    assert_eq!(f.plan(1), Err(NoPlan(Read::Results, Failure::Unreadable)));
    let m = f.rows.manifests.values_mut().next().unwrap();
    m.previous = Some(binding(10));
    assert_eq!(f.plan(1), Err(NoPlan(Read::Manifests, Failure::Unreadable)));
}

#[test]
fn root_without_a_result_counts_from_its_admitted_order() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4]);
    f.chain(20, Kmeans, Some(10), &[2]);
    f.unfinished(20, "queued", Some(11), None);
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
}

#[test]
fn late_success_cannot_delete_the_tail_or_move_the_count_floor() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4]);
    f.chain(20, Kmeans, Some(10), &[2]);
    f.unfinished(20, "running", Some(11), None);
    f.rows.results.insert(
        id(20),
        StoredResult {
            root: id(20),
            order: 2,
            output_digest: digest(20),
            input_digest: None,
        },
    );
    for ended in [false, true] {
        if ended {
            f.end(20);
        }
        let p = protect(&f.program, keep(1), Ok(&f.rows)).unwrap();
        assert!(p.excluded_results().contains(&id(20)));
        let late = || Candidate {
            job: id(20),
            previous: None,
            state: "succeeded".into(),
            order: 2,
            has_result: true,
        };
        f.pages.insert(
            id(20),
            Candidates {
                oldest: vec![late()],
                from_tail: vec![late()],
            },
        );
        let plan = p.removals(&f.pages);
        assert!(!plan.contains(&ResultOnly(id(20))));
        assert!(!plan.contains(&WholeJob(id(20))));
        assert!(!plan.contains(&WholeJob(id(11))));
        if !ended {
            assert!(!plan.contains(&WholeJob(id(12))));
        }
    }
}

#[test]
fn unfinished_chain_defers_whole_jobs_even_before_a_failure_is_recorded() {
    for state in ["queued", "running", "retry_wait", "parked"] {
        let mut f = Fixture::math();
        f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
        f.unfinished(10, state, None, None);
        // A delayed failure increment and a successful retry may follow this
        // read. Neither a later queue state nor a failure count is needed.
        assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
    }
}

#[test]
fn every_frame_matching_two_jobs_contributes_its_dependencies() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3]);
    f.end(10);
    f.chain(20, Pca, None, &[4]);
    f.unfinished(20, "running", None, Some(11));
    f.end(20);
    f.chain(30, Pca, None, &[4]);
    f.unfinished(30, "queued", None, Some(12));
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
    f.rows.frames.reverse();
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
}

#[test]
fn a_missing_protection_dependency_cancels_even_unrelated_removals() {
    for read in [
        Read::Frames,
        Read::Manifests,
        Read::Inputs,
        Read::Results,
        Read::RunRecords,
    ] {
        let mut f = Fixture::two_updates();
        f.unfinished(30, "running", Some(21), None);
        match read {
            Read::Frames => f.rows.frames.clear(),
            Read::Manifests => f.rows.manifests.clear(),
            Read::Inputs => f.rows.inputs.clear(),
            Read::Results => {
                f.rows.results.remove(&id(21));
            }
            Read::RunRecords => f.rows.records.clear(),
            _ => unreachable!(),
        }
        assert_eq!(f.plan(1), Err(NoPlan(read, Failure::Missing)));
    }
}

#[test]
fn missing_state_or_an_unexpected_successor_cancels_the_pass() {
    let mut f = Fixture::two_updates();
    f.rows.chains.get_mut(&id(30)).unwrap().tail.state = None;
    assert_eq!(f.plan(1), Err(NoPlan(Read::QueueStates, Failure::Missing)));
    let tail = &mut f.rows.chains.get_mut(&id(30)).unwrap().tail;
    tail.state = Some("queued".into());
    tail.unexpected_successor = Some(id(32));
    assert_eq!(
        f.plan(1),
        Err(NoPlan(Read::Tails, Failure::UnexpectedSuccessor))
    );
}

#[test]
fn incomplete_reads_report_the_read_and_cause_instead_of_an_empty_success() {
    let f = Fixture::two_updates();
    for error in [
        NoPlan(Read::Chains, Failure::Failed),
        NoPlan(Read::Frames, Failure::RowLimit),
        NoPlan(Read::Results, Failure::TimeLimit),
        NoPlan(Read::RunRecords, Failure::Unexamined),
        NoPlan(Read::Manifests, Failure::Unreadable),
    ] {
        assert_eq!(plan(&f.program, keep(1), Err(error), &f.pages), Err(error));
    }
}

#[test]
fn exclusion_before_limit_passes_a_refused_prefix_in_one_page() {
    let mut f = Fixture::math();
    f.chain(100, Pca, None, &(1..=67).collect::<Vec<_>>());
    f.rows.refused.extend((100..164).map(id));
    // The protection query returned only the newest result. Old rows appear
    // solely in the bounded candidate query.
    f.rows.results.retain(|&job, _| job == id(166));
    let p = protect(&f.program, keep(1), Ok(&f.rows)).unwrap();
    let page = f.pages.get_mut(&id(100)).unwrap();
    page.oldest
        .retain(|c| !p.excluded_results().contains(&c.job));
    page.oldest.truncate(1);
    assert_eq!(p.removals(&f.pages), vec![WholeJob(id(164))]);
}

#[test]
fn parked_tails_and_chains_outside_the_programs_lineage_stay() {
    let mut f = Fixture::math();
    for root in 100..146 {
        f.chain(root, Pca, None, &[1]);
        f.unfinished(root, "parked", None, None);
        f.end(root);
    }
    f.chain(10, Pca, None, &[1, 2]);
    f.rows.chains.get_mut(&id(10)).unwrap().key = chain_key(1, "other", Pca, None);
    f.chain(20, Kmeans, Some(10), &[1, 2]);
    f.chain(30, RoutingWeights, None, &[1, 2]);
    assert_eq!(f.plan(1), Ok(vec![]));
}

#[test]
fn truncated_tail_walk_leaves_the_rest_of_the_suffix_for_a_later_pass() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.end(10);
    f.chain(20, Pca, None, &[6]);
    f.unfinished(20, "running", None, Some(11));
    f.pages.get_mut(&id(10)).unwrap().from_tail.truncate(1);
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10)), WholeJob(id(14))]));
}

#[test]
fn an_ended_root_whose_result_went_in_an_earlier_pass_can_go_last() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1]);
    f.end(10);
    f.chain(20, Pca, None, &[2]);
    f.rows.chains.get_mut(&id(10)).unwrap().tail.newest = None;
    f.rows.results.remove(&id(10));
    let page = f.pages.get_mut(&id(10)).unwrap();
    page.oldest.clear();
    page.from_tail[0].has_result = false;
    assert_eq!(f.plan(1), Ok(vec![WholeJob(id(10))]));
}

#[test]
fn stored_format_decoders_name_the_unreadable_dependency() {
    assert!(matches!(
        Manifest::math(b"{}"),
        Err(NoPlan(Read::Manifests, Failure::Unreadable))
    ));
    assert!(matches!(
        RunRecord::math(b"{}"),
        Err(NoPlan(Read::RunRecords, Failure::Unreadable))
    ));
}

#[test]
fn missing_active_tail_result_and_unrecognized_state_cancel_the_pass() {
    let mut f = Fixture::two_updates();
    let tail = &mut f.rows.chains.get_mut(&id(30)).unwrap().tail;
    tail.state = Some("invalid".into());
    assert_eq!(
        f.plan(1),
        Err(NoPlan(Read::QueueStates, Failure::Unreadable))
    );
    let tail = &mut f.rows.chains.get_mut(&id(30)).unwrap().tail;
    tail.newest = Some(id(30));
    tail.state = Some("succeeded".into());
    f.rows.results.remove(&id(31));
    assert_eq!(f.plan(1), Err(NoPlan(Read::Results, Failure::Missing)));
}
