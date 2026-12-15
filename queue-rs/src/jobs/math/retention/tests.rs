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
fn a_reseed_keeps_pca_start_and_last_success_per_kind_then_ended_chains_go_downstream_first() {
    let mut f = Fixture::two_updates();
    for root in [10, 20, 30] {
        f.end(root);
    }
    // Queued replacement PCA keeps pca_start (11) and each kind keeps its last
    // successful result (11, 21, 31) and roots (10, 20, 30).
    f.chain(40, Pca, None, &[3]);
    f.unfinished(40, "queued", None, Some(11));
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(30)),
            ResultOnly(id(20)),
            ResultOnly(id(10))
        ])
    );
    // Replacement PCA succeeds: old PCA 11 can go, while root 10 stays as
    // ancestry for old k-means 21 and old representativeness 31.
    f.chain(40, Pca, None, &[3]);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(30)),
            ResultOnly(id(20)),
            ResultOnly(id(10)),
            WholeJob(id(11))
        ])
    );
    // Replacement k-means succeeds: old k-means 21 can go, while roots 20 and
    // 10 stay as ancestry for old representativeness 31.
    f.chain(50, Kmeans, Some(40), &[3]);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(30)),
            ResultOnly(id(20)),
            WholeJob(id(21)),
            ResultOnly(id(10)),
            WholeJob(id(11))
        ])
    );
    // Replacement representativeness succeeds: all three kinds now have a newer
    // committed success, so all three ended chains go whole downstream-first.
    f.chain(60, Repness, Some(50), &[3]);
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
    f.chain(50, Kmeans, Some(40), &[3]);
    f.chain(60, Repness, Some(50), &[3]);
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
        let plan = p.removals(&f.pages).unwrap();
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
    assert_eq!(p.removals(&f.pages), Ok(vec![WholeJob(id(164))]));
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
    f.end(20);
    f.chain(30, Pca, None, &[7]);
    f.unfinished(30, "running", None, Some(11));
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

fn assert_short_results(f: &Fixture, n: usize) {
    let want = Err(NoPlan(Read::Results, Failure::Unexamined));
    assert_eq!(f.plan(n), want, "plan");
    let p = protect(&f.program, keep(n), Ok(&f.rows)).unwrap();
    assert_eq!(p.removals(&f.pages), want, "split protect -> removals");
}

fn with_only_oldest(pages: &BTreeMap<Uuid, Candidates>, root: Uuid) -> BTreeMap<Uuid, Candidates> {
    pages
        .iter()
        .map(|(&k, v)| {
            let mut copy = Candidates {
                oldest: v.oldest.clone(),
                from_tail: v.from_tail.clone(),
            };
            if k == root {
                copy.from_tail.clear();
            }
            (k, copy)
        })
        .collect()
}

fn with_only_from_tail(
    pages: &BTreeMap<Uuid, Candidates>,
    root: Uuid,
) -> BTreeMap<Uuid, Candidates> {
    pages
        .iter()
        .map(|(&k, v)| {
            let mut copy = Candidates {
                oldest: v.oldest.clone(),
                from_tail: v.from_tail.clone(),
            };
            if k == root {
                copy.oldest.clear();
            }
            (k, copy)
        })
        .collect()
}

#[test]
fn short_downstream_range_read_cancels_the_entire_pass() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.chain(20, Kmeans, Some(10), &[1, 2]);
    // Active k-means keeps PCA 3, 4 and 5 above floor 2. Omitting PCA 3 and 4
    // from rows.results while they still appear on candidate pages proves the
    // protection read was short and cancels the whole pass (including sweep).
    f.rows.results.remove(&id(12));
    f.rows.results.remove(&id(13));
    assert_short_results(&f, 1);

    let want = Err(NoPlan(Read::Results, Failure::Unexamined));
    for pages in [
        with_only_oldest(&f.pages, id(10)),
        with_only_from_tail(&f.pages, id(10)),
    ] {
        assert_eq!(plan(&f.program, keep(1), Ok(&f.rows), &pages), want);
        let p = protect(&f.program, keep(1), Ok(&f.rows)).unwrap();
        assert_eq!(p.removals(&pages), want);
    }
}

#[test]
fn short_newest_n_read_with_missing_second_newest_or_fewer_than_n_fails_closed() {
    let want = Err(NoPlan(Read::Results, Failure::Unexamined));

    // keep = 2, second-newest result (PCA 4) omitted while 2 results remain supplied.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.rows.results.remove(&id(13));
    assert_short_results(&f, 2);
    for pages in [
        with_only_oldest(&f.pages, id(10)),
        with_only_from_tail(&f.pages, id(10)),
    ] {
        assert_eq!(plan(&f.program, keep(2), Ok(&f.rows), &pages), want);
        let p = protect(&f.program, keep(2), Ok(&f.rows)).unwrap();
        assert_eq!(p.removals(&pages), want);
    }

    // Fewer than N supplied: keep = 2, only newest result (PCA 5) supplied in
    // rows.results while an older stored result appears on either page path.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.rows.results.retain(|&job, _| job == id(14));
    assert_short_results(&f, 2);
    for pages in [
        with_only_oldest(&f.pages, id(10)),
        with_only_from_tail(&f.pages, id(10)),
    ] {
        assert_eq!(plan(&f.program, keep(2), Ok(&f.rows), &pages), want);
        let p = protect(&f.program, keep(2), Ok(&f.rows)).unwrap();
        assert_eq!(p.removals(&pages), want);
    }

    // A rows.results entry with mismatched root or order does not satisfy the
    // candidate's membership in this root's protected range.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.rows.results.get_mut(&id(13)).unwrap().order = 1;
    assert_short_results(&f, 2);

    // Genuinely fewer than N results on the chain: complete read succeeds.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2]);
    assert_eq!(f.plan(3), Ok(vec![]));
}

#[test]
fn downstream_root_floor_without_newest_and_equal_to_floor_boundary() {
    // No newest result yet on downstream chain: floor comes from root_order (2).
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4]);
    f.chain(20, Kmeans, Some(10), &[2]);
    f.unfinished(20, "queued", Some(11), None);
    // Valid sparse read omitting PCA 1 (below root floor 2) stays removable.
    f.rows.results.remove(&id(10));
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(10))]));
    // Omitting PCA 3 (above root floor 2) proves a short protection read.
    f.rows.results.remove(&id(12));
    assert_short_results(&f, 1);
    let want = Err(NoPlan(Read::Results, Failure::Unexamined));
    for pages in [
        with_only_oldest(&f.pages, id(10)),
        with_only_from_tail(&f.pages, id(10)),
    ] {
        assert_eq!(plan(&f.program, keep(1), Ok(&f.rows), &pages), want);
        let p = protect(&f.program, keep(1), Ok(&f.rows)).unwrap();
        assert_eq!(p.removals(&pages), want);
    }

    // Equal-to-floor boundary: active repness at tick 2 sets floor = 2 on
    // active k-means (ticks 1..4). K-means tick 2 is equal to the floor and
    // is not required in rows.results, so it stays removable when omitted.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4]);
    f.chain(20, Kmeans, Some(10), &[1, 2, 3, 4]);
    f.chain(30, Repness, Some(20), &[1, 2]);
    f.rows.results.remove(&id(20)); // order 1 < floor 2
    f.rows.results.remove(&id(21)); // order 2 == floor 2
    let plan_ok = f.plan(1).unwrap();
    assert!(plan_ok.contains(&ResultOnly(id(20))), "{plan_ok:?}");
    assert!(plan_ok.contains(&WholeJob(id(21))), "{plan_ok:?}");
    // Omitting k-means tick 3 (order 3 > floor 2) fails closed.
    f.rows.results.remove(&id(22));
    assert_short_results(&f, 1);
}

#[test]
fn contradiction_after_earlier_chains_yielded_work_cancels_all_removals() {
    let mut f = Fixture::two_updates();
    for root in [10, 20, 30] {
        f.end(root);
    }
    f.chain(40, Pca, None, &[3, 4, 5, 6, 7]);
    f.chain(50, Kmeans, Some(40), &[3, 4]);
    f.chain(60, Repness, Some(50), &[3, 4]);
    // Before omitting a protected PCA result, earlier chains (30, 20, 10, 50)
    // all yield removals before PCA 40 is checked.
    let before = f.plan(1).unwrap();
    assert!(before.contains(&WholeJob(id(31))), "{before:?}");
    assert!(before.contains(&WholeJob(id(21))), "{before:?}");
    assert!(before.contains(&WholeJob(id(11))), "{before:?}");
    assert!(before.contains(&ResultOnly(id(50))), "{before:?}");

    // Downstream-range contradiction discovered on the last root (PCA 40)
    // discards all earlier work and returns Err.
    let mut by_floor = f;
    by_floor.rows.results.remove(&id(42)); // order 5 > floor 4
    assert_short_results(&by_floor, 1);

    // Same for a newest-N contradiction discovered after ended chains yielded work.
    let mut by_newest = Fixture::two_updates();
    for root in [10, 20, 30] {
        by_newest.end(root);
    }
    by_newest.chain(40, Pca, None, &[3, 4, 5, 6, 7]);
    by_newest.chain(50, Kmeans, Some(40), &[3, 4]);
    by_newest.chain(60, Repness, Some(50), &[3, 4]);
    assert!(by_newest.plan(2).unwrap().contains(&WholeJob(id(31))));
    by_newest.rows.results.remove(&id(43)); // 2nd newest for keep = 2
    assert_short_results(&by_newest, 2);
}

#[test]
fn sparse_old_candidates_resultless_jobs_and_late_finishes_stay_valid() {
    // Valid sparse protection read (only newest N=2 supplied) still removes old rows.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4, 5]);
    f.rows
        .results
        .retain(|&job, _| job == id(13) || job == id(14));
    assert_eq!(
        f.plan(2),
        Ok(vec![ResultOnly(id(10)), WholeJob(id(11)), WholeJob(id(12))])
    );

    // Result-less terminal job sitting above both the newest-N cutoff and a
    // downstream floor is NOT a missing stored result.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3, 4]);
    f.unfinished(10, "dead", None, None);
    f.chain(20, Kmeans, Some(10), &[1, 2]);
    // Valid sparse read omitting PCA 1 (below floor 2 and below cutoff 3).
    f.rows.results.remove(&id(10));
    // Dead job id(13) at order 4 has has_result = false; include it on both pages.
    f.pages.get_mut(&id(10)).unwrap().oldest.push(Candidate {
        job: id(13),
        previous: Some(id(12)),
        order: 4,
        state: "dead".into(),
        has_result: false,
    });
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(20)), ResultOnly(id(10))]));

    // Pruned result-less root on an active chain with fewer than N results left
    // does not trigger a false short-read error; a result-bearing missing row does.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2]);
    f.rows.results.remove(&id(10));
    let page = f.pages.get_mut(&id(10)).unwrap();
    for c in page.oldest.iter_mut().chain(&mut page.from_tail) {
        if c.job == id(10) {
            c.has_result = false;
        }
    }
    assert_eq!(f.plan(2), Ok(vec![]));
    f.pages.get_mut(&id(10)).unwrap().oldest[0].has_result = true;
    assert_short_results(&f, 2);

    // An unfinished tail finishing late with a result (even above floor / within N)
    // is omitted from rows.results by contract and must not trigger Unexamined.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3]);
    f.unfinished(10, "running", None, None);
    let late = Candidate {
        job: id(12),
        previous: Some(id(11)),
        order: 3,
        state: "succeeded".into(),
        has_result: true,
    };
    let page = f.pages.get_mut(&id(10)).unwrap();
    page.oldest.push(Candidate {
        job: late.job,
        previous: late.previous,
        order: late.order,
        state: late.state.clone(),
        has_result: late.has_result,
    });
    page.from_tail[0] = late;
    assert_eq!(f.plan(2), Ok(vec![]));
}

#[test]
fn ended_chain_contradicting_its_newest_result_fails_closed() {
    let mut f = Fixture::routing();
    f.chain(10, RoutingWeights, None, &[1, 2]);
    f.end(10);
    f.chain(20, RoutingWeights, None, &[5]);
    // Valid sparse old candidate (order 1 < newest order 2) stays removable.
    f.rows.results.remove(&id(10));
    assert_eq!(f.plan(1), Ok(vec![WholeJob(id(11)), WholeJob(id(10))]));
    // A missing result newer than tail.newest on an ended chain fails closed.
    f.pages.get_mut(&id(10)).unwrap().oldest.push(Candidate {
        job: id(12),
        previous: Some(id(11)),
        order: 3,
        state: "succeeded".into(),
        has_result: true,
    });
    assert_short_results(&f, 1);

    // An ended chain whose tail.newest is None cannot have a non-unfinished
    // candidate claiming a stored result.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1]);
    f.end(10);
    f.chain(20, Pca, None, &[2]);
    f.rows.chains.get_mut(&id(10)).unwrap().tail.newest = None;
    f.rows.results.remove(&id(10));
    assert_short_results(&f, 1);
}

#[test]
fn canonical_manifest_and_run_record_decode_for_folded_in_kmeans_and_reseeded_pca() {
    use crate::jobs::math::admission::{CaptureRef, JobRef, MANIFEST_SCHEMA, Reseed, SeedRef};
    use crate::jobs::math::steps::{RUN_SCHEMA, ResultRef, VotesRef};
    use crate::math::votes::VOTES_SCHEMA;
    use polis_pca_kmeans::votes::StorageConvention;

    let agree = StorageConvention::CURRENT.agree;

    // 1. Canonical re-seeded PCA root manifest with pca_start.
    let pca_manifest = admission::Manifest {
        schema: MANIFEST_SCHEMA.into(),
        kind: Pca.name().into(),
        zid: 1,
        math_env: "test".into(),
        chain_key: chain_key(1, "test", Pca, None).as_str().into(),
        capture: CaptureRef {
            sha256: digest(100),
            schema: "polis-math.capture/1".into(),
            math_tick: 4,
            t: 400,
        },
        upstream: None,
        previous: None,
        seed: Some(SeedRef {
            sha256: digest(101),
            schema: "polis-math.seed/1".into(),
        }),
        skipped_updates: 0,
        storage_agree: agree,
        reseed: Some(Reseed::Parted),
        pca_start: Some(JobRef {
            root_job_id: id(10).to_string(),
            job_id: id(11).to_string(),
            output_sha256: digest(11),
            math_tick: 2,
        }),
    };
    let pca_bytes = pca_manifest.bytes().unwrap();
    let decoded_pca = Manifest::math(&pca_bytes).unwrap();
    assert_eq!(decoded_pca.capture, digest(100));
    assert_eq!(decoded_pca.seed.as_deref(), Some(digest(101).as_str()));
    assert!(decoded_pca.previous.is_none());
    assert!(decoded_pca.upstream.is_none());
    let start = decoded_pca.pca_start.as_ref().unwrap();
    assert_eq!(
        (start.job, start.output_digest.as_str()),
        (id(11), digest(11).as_str())
    );

    // Non-canonical bytes are rejected.
    let mut padded = pca_bytes.clone();
    padded.push(b'\n');
    assert!(matches!(
        Manifest::math(&padded),
        Err(NoPlan(Read::Manifests, Failure::Unreadable))
    ));

    // 2. Canonical k-means continuation manifest + folded-in k-means RunRecord.
    let km_manifest = admission::Manifest {
        schema: MANIFEST_SCHEMA.into(),
        kind: Kmeans.name().into(),
        zid: 1,
        math_env: "test".into(),
        chain_key: chain_key(1, "test", Kmeans, Some(id(10))).as_str().into(),
        capture: CaptureRef {
            sha256: digest(102),
            schema: "polis-math.capture/1".into(),
            math_tick: 3,
            t: 300,
        },
        upstream: Some(JobRef {
            root_job_id: id(10).to_string(),
            job_id: id(12).to_string(),
            output_sha256: digest(12),
            math_tick: 3,
        }),
        previous: Some(JobRef {
            root_job_id: id(20).to_string(),
            job_id: id(21).to_string(),
            output_sha256: digest(21),
            math_tick: 2,
        }),
        seed: None,
        skipped_updates: 0,
        storage_agree: agree,
        reseed: None,
        pca_start: None,
    };
    let km_bytes = km_manifest.bytes().unwrap();
    let decoded_km = Manifest::math(&km_bytes).unwrap();
    assert_eq!(decoded_km.capture, digest(102));
    assert!(decoded_km.seed.is_none());
    assert_eq!(decoded_km.previous.as_ref().unwrap().job, id(21));
    assert_eq!(decoded_km.upstream.as_ref().unwrap().job, id(12));
    assert!(decoded_km.pca_start.is_none());

    let km_record = steps::RunRecord {
        schema: RUN_SCHEMA.into(),
        kind: Kmeans.name().into(),
        manifest_sha256: digest(200),
        code_digest: digest(201),
        votes: VotesRef {
            schema: VOTES_SCHEMA.into(),
            t: 200,
            storage_agree: agree,
            rows: 12,
            exact_duplicates: 0,
            sha256: digest(202),
        },
        previous: Some(ResultRef {
            job_id: id(20).to_string(),
            output_sha256: digest(20),
        }),
        seed_sha256: None,
        upstream: Some(ResultRef {
            job_id: id(11).to_string(),
            output_sha256: digest(11),
        }),
        folded_in: Some(ResultRef {
            job_id: id(11).to_string(),
            output_sha256: digest(11),
        }),
    };
    let rec_bytes = km_record.bytes();
    let decoded_rec = RunRecord::math(&rec_bytes).unwrap();
    let folded = decoded_rec.folded_in.as_ref().unwrap();
    assert_eq!(
        (folded.job, folded.output_digest.as_str()),
        (id(11), digest(11).as_str())
    );

    let mut padded_rec = rec_bytes.clone();
    padded_rec.push(b' ');
    assert!(matches!(
        RunRecord::math(&padded_rec),
        Err(NoPlan(Read::RunRecords, Failure::Unreadable))
    ));

    // Malformed UUID inside folded_in is rejected as Unreadable.
    let mut bad_rec = km_record;
    bad_rec.folded_in.as_mut().unwrap().job_id = "not-a-uuid".into();
    assert!(matches!(
        RunRecord::math(&bad_rec.bytes()),
        Err(NoPlan(Read::RunRecords, Failure::Unreadable))
    ));

    // 3. Drive real planning end-to-end with the canonically decoded structs:
    // active k-means keeps folded-in PCA 11 via decoded RunRecord, and queued
    // re-seeded PCA root keeps pca_start PCA 11 via decoded Manifest.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[1, 2, 3]);
    f.chain(20, Kmeans, Some(10), &[1, 2]);
    f.rows.records.insert("run-21".into(), decoded_rec);
    f.end(10);
    f.chain(40, Pca, None, &[4]);
    f.unfinished(40, "queued", None, None);
    let m_key = format!("manifest-{}", id(40));
    f.rows.inputs.insert(digest(100));
    f.rows.inputs.insert(digest(101));
    f.rows.manifests.insert(m_key.clone(), decoded_pca);
    // While re-seeded PCA 40 is still queued, PCA 12 stays as last PCA success
    // and PCA 11 stays via both decoded folded_in and decoded pca_start.
    assert_eq!(f.plan(1), Ok(vec![ResultOnly(id(20)), ResultOnly(id(10))]));
    // Once a newer PCA 35 has already succeeded (so 12 is no longer last PCA
    // success), decoded folded_in + pca_start still keep 11 while 12 goes.
    f.chain(35, Pca, None, &[4]);
    f.end(35);
    assert_eq!(
        f.plan(1),
        Ok(vec![
            ResultOnly(id(20)),
            ResultOnly(id(10)),
            WholeJob(id(12)),
        ])
    );
    // Tampering with the decoded pca_start digest fails closed.
    f.rows
        .manifests
        .get_mut(&m_key)
        .unwrap()
        .pca_start
        .as_mut()
        .unwrap()
        .output_digest = digest(999);
    assert_eq!(f.plan(1), Err(NoPlan(Read::Results, Failure::Unreadable)));
}

#[test]
fn review_failed_replacement() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[90, 91]);
    f.end(10);
    f.chain(20, Pca, None, &[1]);
    f.unfinished(20, "dead", None, None);
    f.rows.chains.get_mut(&id(20)).unwrap().state = ChainState::Stopped;
    let p = f.plan(1).unwrap();
    assert!(
        !p.contains(&WholeJob(id(11))) && !p.contains(&ResultOnly(id(11))),
        "{p:?}"
    );
}

#[test]
fn review_downstream_replacement_pending() {
    let mut f = Fixture::two_updates();
    for r in [10, 20, 30] {
        f.end(r);
    }
    f.chain(40, Pca, None, &[1]);
    let p = f.plan(1).unwrap();
    for r in [21, 31] {
        assert!(
            !p.contains(&WholeJob(id(r))) && !p.contains(&ResultOnly(id(r))),
            "{p:?}"
        );
    }
}

#[test]
fn review_new_lower_tick_succeeded() {
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[90, 91]);
    f.end(10);
    f.chain(20, Pca, None, &[1]);
    let p = f.plan(1).unwrap();
    assert!(
        p.contains(&WholeJob(id(11)))
            && !p.contains(&WholeJob(id(20)))
            && !p.contains(&ResultOnly(id(20))),
        "{p:?}"
    );
}

#[test]
fn review_pending_kmeans_after_reset() {
    let mut f = Fixture::two_updates();
    for r in [10, 20, 30] {
        f.end(r);
    }
    f.chain(40, Pca, None, &[1]);
    f.chain(50, Kmeans, Some(40), &[1]);
    f.unfinished(50, "queued", Some(40), None);
    let p = f.plan(1).unwrap();
    assert!(
        !p.contains(&WholeJob(id(21))) && !p.contains(&ResultOnly(id(21))),
        "{p:?}"
    );
}

fn assert_kept_on_both_apis(
    f: &Fixture,
    n: usize,
    keep_results: &[u128],
    keep_roots: &[u128],
) -> Vec<Removal> {
    let via_plan = f.plan(n).unwrap();
    let prot = protect(&f.program, keep(n), Ok(&f.rows)).unwrap();
    let via_split = prot.removals(&f.pages).unwrap();
    assert_eq!(
        via_plan, via_split,
        "plan and split protect -> removals must match"
    );
    for &r in keep_results {
        assert!(
            prot.excluded_results().contains(&id(r)),
            "excluded_results missing {r}: {:?}",
            prot.excluded_results()
        );
        assert!(
            !via_plan.contains(&WholeJob(id(r))) && !via_plan.contains(&ResultOnly(id(r))),
            "removed protected result {r}: {via_plan:?}"
        );
    }
    for &root in keep_roots {
        assert!(
            !via_plan.contains(&WholeJob(id(root))),
            "removed protected root {root}: {via_plan:?}"
        );
    }
    via_plan
}

#[test]
fn last_success_survives_failed_or_pending_replacement_across_tick_reset_on_both_apis() {
    // Failed replacement after tick reset (90, 91 -> dead root at 1).
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[90, 91]);
    f.end(10);
    f.chain(20, Pca, None, &[1]);
    f.unfinished(20, "dead", None, None);
    f.rows.chains.get_mut(&id(20)).unwrap().state = ChainState::Stopped;
    let plan = assert_kept_on_both_apis(&f, 1, &[11], &[10, 20]);
    assert_eq!(plan, vec![ResultOnly(id(10))]);

    // Pending (unfinished) replacement at lower tick across all non-terminal states.
    for state in ["queued", "running", "retry_wait", "parked"] {
        let mut f = Fixture::math();
        f.chain(10, Pca, None, &[90, 91]);
        f.end(10);
        f.chain(20, Pca, None, &[1]);
        f.unfinished(20, state, None, None);
        let plan = assert_kept_on_both_apis(&f, 1, &[11], &[10, 20]);
        assert_eq!(plan, vec![ResultOnly(id(10))], "state={state}");
    }

    // Once replacement succeeds at lower tick 1, old 91 and 90 are released and 1 stays.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[90, 91]);
    f.end(10);
    f.chain(20, Pca, None, &[1]);
    let plan = assert_kept_on_both_apis(&f, 1, &[20], &[20]);
    assert_eq!(plan, vec![WholeJob(id(11)), WholeJob(id(10))]);
}

#[test]
fn last_success_per_math_kind_keeps_ancestry_until_each_kind_replaces_on_both_apis() {
    // Ended 3-chain lineage, new PCA at tick 1 succeeded, new k-means queued.
    let mut f = Fixture::two_updates();
    for root in [10, 20, 30] {
        f.end(root);
    }
    f.chain(40, Pca, None, &[1]);
    f.chain(50, Kmeans, Some(40), &[1]);
    f.unfinished(50, "queued", Some(40), None);
    let plan = assert_kept_on_both_apis(&f, 1, &[40, 21, 31], &[10, 20, 30, 40, 50]);
    assert_eq!(
        plan,
        vec![
            ResultOnly(id(30)),
            ResultOnly(id(20)),
            ResultOnly(id(10)),
            WholeJob(id(11)),
        ]
    );

    // K-means re-seeded alone under the same active PCA root: dead/queued
    // replacement keeps previous k-means success; succeeded replacement releases it.
    let mut solo = Fixture::math();
    solo.chain(10, Pca, None, &[1, 2, 3]);
    solo.chain(20, Kmeans, Some(10), &[1, 2]);
    solo.end(20);
    solo.chain(25, Kmeans, Some(10), &[3]);
    solo.unfinished(25, "dead", Some(12), None);
    solo.rows.chains.get_mut(&id(25)).unwrap().state = ChainState::Stopped;
    assert_kept_on_both_apis(&solo, 1, &[12, 21], &[10, 20, 25]);

    let mut solo_ok = Fixture::math();
    solo_ok.chain(10, Pca, None, &[1, 2, 3]);
    solo_ok.chain(20, Kmeans, Some(10), &[1, 2]);
    solo_ok.end(20);
    solo_ok.chain(25, Kmeans, Some(10), &[3]);
    let plan = assert_kept_on_both_apis(&solo_ok, 1, &[12, 25], &[10, 25]);
    assert!(
        plan.contains(&WholeJob(id(21))) && plan.contains(&WholeJob(id(20))),
        "{plan:?}"
    );
}

#[test]
fn ambiguous_recency_retains_possible_last_success_winners_on_both_apis() {
    let same = UNIX_EPOCH + Duration::from_secs(100);

    // 1. Two ended PCA chains with equal created timestamp while replacement died.
    let mut f = Fixture::math();
    f.chain(10, Pca, None, &[90, 91]);
    f.end(10);
    f.chain(20, Pca, None, &[1, 2]);
    f.end(20);
    f.rows.chains.get_mut(&id(10)).unwrap().created = same;
    f.rows.chains.get_mut(&id(20)).unwrap().created = same;
    f.chain(30, Pca, None, &[3]);
    f.unfinished(30, "dead", None, None);
    let c30 = f.rows.chains.get_mut(&id(30)).unwrap();
    c30.state = ChainState::Stopped;
    c30.created = UNIX_EPOCH + Duration::from_secs(110);
    let plan = assert_kept_on_both_apis(&f, 1, &[11, 21], &[10, 20, 30]);
    assert_eq!(plan, vec![ResultOnly(id(10)), ResultOnly(id(20))]);

    // 2. Clock skew: active PCA has an earlier created timestamp than ended PCA.
    let mut skew = Fixture::math();
    skew.chain(10, Pca, None, &[1, 2]);
    skew.end(10);
    skew.chain(20, Pca, None, &[3]);
    skew.rows.chains.get_mut(&id(10)).unwrap().created = UNIX_EPOCH + Duration::from_secs(200);
    skew.rows.chains.get_mut(&id(20)).unwrap().created = UNIX_EPOCH + Duration::from_secs(50);
    assert_kept_on_both_apis(&skew, 1, &[11, 20], &[10, 20]);

    // 3. Two ended k-means chains under ended PCA roots with equal created timestamps.
    let mut km_tie = Fixture::math();
    km_tie.chain(10, Pca, None, &[1, 2]);
    km_tie.chain(20, Kmeans, Some(10), &[1, 2]);
    km_tie.end(10);
    km_tie.end(20);
    km_tie.chain(15, Pca, None, &[3, 4]);
    km_tie.chain(25, Kmeans, Some(15), &[3, 4]);
    km_tie.end(15);
    km_tie.end(25);
    km_tie.rows.chains.get_mut(&id(10)).unwrap().created = same;
    km_tie.rows.chains.get_mut(&id(15)).unwrap().created = same;
    km_tie.chain(40, Pca, None, &[5]);
    assert_kept_on_both_apis(&km_tie, 1, &[40, 21, 26], &[10, 15, 20, 25, 40]);

    // 4. Downstream clock inversion: replacement k-means has earlier created than old k-means.
    let mut km_skew = Fixture::math();
    km_skew.chain(10, Pca, None, &[1, 2]);
    km_skew.chain(20, Kmeans, Some(10), &[1, 2]);
    km_skew.end(10);
    km_skew.end(20);
    km_skew.chain(40, Pca, None, &[3]);
    km_skew.chain(50, Kmeans, Some(40), &[3]);
    km_skew.rows.chains.get_mut(&id(20)).unwrap().created = UNIX_EPOCH + Duration::from_secs(500);
    km_skew.rows.chains.get_mut(&id(50)).unwrap().created = UNIX_EPOCH + Duration::from_secs(30);
    assert_kept_on_both_apis(&km_skew, 1, &[40, 21, 50], &[10, 20, 40, 50]);

    // 5. Diverging ancestor clock skew: active PCA parent has earlier created
    //    than ended PCA parent even though child k-means timestamps increase.
    let mut up_skew = Fixture::math();
    up_skew.chain(10, Pca, None, &[1, 2]);
    up_skew.chain(20, Kmeans, Some(10), &[1, 2]);
    up_skew.end(10);
    up_skew.end(20);
    up_skew.chain(40, Pca, None, &[3]);
    up_skew.chain(50, Kmeans, Some(40), &[3]);
    up_skew.rows.chains.get_mut(&id(10)).unwrap().created = UNIX_EPOCH + Duration::from_secs(200);
    up_skew.rows.chains.get_mut(&id(20)).unwrap().created = UNIX_EPOCH + Duration::from_secs(210);
    up_skew.rows.chains.get_mut(&id(40)).unwrap().created = UNIX_EPOCH + Duration::from_secs(50);
    up_skew.rows.chains.get_mut(&id(50)).unwrap().created = UNIX_EPOCH + Duration::from_secs(300);
    assert_kept_on_both_apis(&up_skew, 1, &[11, 40, 21, 50], &[10, 20, 40, 50]);
}
