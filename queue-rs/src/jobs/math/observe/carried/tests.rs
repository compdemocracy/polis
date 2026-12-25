use super::*;
use crate::jobs::math::MathKind;
use crate::jobs::math::admission::{CaptureRef, JobRef, MANIFEST_SCHEMA, Reseed, SeedRef};
use crate::jobs::math::observe::reasons;
use crate::jobs::math::store::ChainKey;
use crate::math::compare::Reason;
use polis_pca_kmeans::votes::StorageConvention;
use serde_json::json;
use uuid::Uuid;

const ROOT: Uuid = Uuid::from_u128(0x10);
const JOB: Uuid = Uuid::from_u128(0x20);

fn ctx(job: Uuid, tick: i64, manifest: Vec<u8>) -> JobContext {
    JobContext::for_unit_test(
        "test".into(),
        job,
        1,
        MathKind::Pca,
        ROOT,
        ChainKey::of(b"key"),
        format!("tick:{tick};capture:{}", "e".repeat(64)),
        tick,
        (job != ROOT).then_some(JOB),
        manifest,
    )
}

/// A chain's first job's manifest, seeded again with `class`, its PCA
/// started from the update `start` when there is one.
fn reseeded(kind: MathKind, tick: i64, class: Reseed, start: Option<i64>) -> Vec<u8> {
    let job_ref = |t: i64| JobRef {
        root_job_id: Uuid::from_u128(0x99).to_string(),
        job_id: Uuid::from_u128(0x98).to_string(),
        output_sha256: "a".repeat(64),
        math_tick: t,
    };
    Manifest {
        schema: MANIFEST_SCHEMA.into(),
        kind: kind.name().into(),
        zid: 1,
        math_env: "prod".into(),
        chain_key: ChainKey::of(b"key").as_str().into(),
        capture: CaptureRef {
            sha256: "e".repeat(64),
            schema: "capture".into(),
            math_tick: tick,
            t: 0,
        },
        upstream: None,
        previous: None,
        seed: Some(SeedRef {
            sha256: "f".repeat(64),
            schema: "seed".into(),
        }),
        skipped_updates: 0,
        storage_agree: StorageConvention::CURRENT.agree,
        reseed: Some(class),
        pca_start: start.map(job_ref),
    }
    .bytes()
    .unwrap()
}

/// A k-means job's context with its manifest.
fn kmeans_ctx(job: Uuid, manifest: Vec<u8>) -> JobContext {
    JobContext::for_unit_test(
        "test".into(),
        job,
        1,
        MathKind::Kmeans,
        ROOT,
        ChainKey::of(b"key"),
        format!("tick:7;capture:{}", "e".repeat(64)),
        7,
        (job != ROOT).then_some(JOB),
        manifest,
    )
}

/// A chain's first k-means job seeded again after `passed` updates passed
/// over.
fn kmeans_reseeded(passed: i64) -> Vec<u8> {
    let mut m = Manifest::parse(&reseeded(MathKind::Kmeans, 7, Reseed::Parted, None)).unwrap();
    m.skipped_updates = passed;
    m.bytes().unwrap()
}

#[test]
fn a_kmeans_chain_whose_first_job_completed_a_seed_carries_the_fact_for_its_life() {
    // Its first job: from its own manifest.
    assert!(alternatives_unseeded(
        &kmeans_ctx(ROOT, kmeans_reseeded(1)),
        None
    ));
    assert!(!alternatives_unseeded(
        &kmeans_ctx(ROOT, kmeans_reseeded(0)),
        None
    ));
    assert!(!alternatives_unseeded(
        &kmeans_ctx(ROOT, b"not a manifest".to_vec()),
        None
    ));
    // Later jobs: from the result they continued from, whatever their own
    // manifest says.
    let carrying = json!({ ALTERNATIVES_UNSEEDED: true });
    let not = json!({ "chosen_k": 2 });
    assert!(alternatives_unseeded(
        &kmeans_ctx(JOB, vec![]),
        Some(&carrying)
    ));
    assert!(!alternatives_unseeded(&kmeans_ctx(JOB, vec![]), Some(&not)));
    assert!(!alternatives_unseeded(&kmeans_ctx(JOB, vec![]), None));
    // Never on a PCA result.
    let pca = reseeded(MathKind::Pca, 7, Reseed::Parted, None);
    let mut m = Manifest::parse(&pca).unwrap();
    m.skipped_updates = 1;
    assert!(!alternatives_unseeded(
        &ctx(ROOT, 7, m.bytes().unwrap()),
        None
    ));
    assert!(!alternatives_unseeded(
        &ctx(JOB, 7, vec![]),
        Some(&carrying)
    ));
}

/// A chain's first k-means job's manifest at update `tick`: bound to its PCA
/// chain's first job when `at_pca_root`, with `class` and `passed` updates
/// passed over.
fn kmeans_first(tick: i64, at_pca_root: bool, class: Option<Reseed>, passed: i64) -> Vec<u8> {
    let mut m = Manifest::parse(&reseeded(MathKind::Kmeans, tick, Reseed::Parted, None)).unwrap();
    m.reseed = class;
    m.skipped_updates = passed;
    m.upstream = Some(JobRef {
        root_job_id: Uuid::from_u128(0x99).to_string(),
        job_id: Uuid::from_u128(if at_pca_root { 0x99 } else { 0x98 }).to_string(),
        output_sha256: "a".repeat(64),
        math_tick: tick,
    });
    m.bytes().unwrap()
}

/// The classes a manifest can bind, and none, walked by a successor matched
/// with no wildcard: a class added to `Reseed` does not compile here until it
/// is given its place, and then the test below classifies its starts.
fn after(class: Option<Reseed>) -> Option<Option<Reseed>> {
    match class {
        None => Some(Some(Reseed::Rebuilt)),
        Some(Reseed::Rebuilt) => Some(Some(Reseed::Parted)),
        Some(Reseed::Parted) => None,
    }
}

/// What the daemon can be told of the source of Python's updates, walked by
/// a successor matched with no wildcard: a declaration added to
/// `FirstUpdate` does not compile here until it is given its place.
fn declared_after(first: FirstUpdate, tick: i64) -> Option<FirstUpdate> {
    match first {
        FirstUpdate::Undeclared => Some(FirstUpdate::FromEmptyAt(tick)),
        FirstUpdate::FromEmptyAt(_) => None,
    }
}

/// Every way a k-means chain's first job can be admitted, by what its
/// manifest binds (each class or none, updates passed over or not, bound to
/// its PCA chain's first job or a later one, at the source's first update or
/// a later one) and by what the daemon was told of the source (nothing, or
/// that it computes its first update from empty state): 48 starts, and
/// exactly one is cold, the chain's first job at the first update of a
/// source declared to compute it from empty state, at its PCA chain's first
/// job, with no class and nothing passed over. Every other is warm and
/// carries `reseeded_warm`; with nothing declared, none is cold, at any
/// update. A start the admission or the due rule gains later binds one of
/// these, or a field, a class or a declaration `KmeansStart::of` names with
/// no wildcard, so it cannot be added without being classified.
#[test]
fn every_kmeans_start_but_a_declared_cold_one_is_warm() {
    const FIRST: i64 = 1;
    let mut seen = 0;
    let mut cold = vec![];
    let mut first = Some(FirstUpdate::Undeclared);
    while let Some(f) = first {
        let mut class = Some(None);
        while let Some(c) = class {
            for passed in [0, 2] {
                for at_pca_root in [true, false] {
                    for tick in [FIRST, FIRST + 3] {
                        let bytes = kmeans_first(tick, at_pca_root, c, passed);
                        let m = Manifest::parse(&bytes).unwrap();
                        let start = KmeansStart::of(&m, f);
                        let want = match (c, passed > 0) {
                            (_, true) => KmeansStart::AfterAGap,
                            (Some(Reseed::Parted), false) => KmeansStart::Parted,
                            (Some(Reseed::Rebuilt), false) => KmeansStart::Rebuilt,
                            (None, _) if !at_pca_root => KmeansStart::AfterItsPcaChain,
                            (None, _) if f == FirstUpdate::Undeclared => KmeansStart::Undeclared,
                            (None, _) if tick != FIRST => KmeansStart::AfterPythonsFirstUpdate,
                            (None, _) => KmeansStart::Cold,
                        };
                        assert_eq!(start, want, "{f:?} {c:?} {passed} {at_pca_root} {tick}");
                        assert_eq!(kmeans_start::begins_cold(&m, f), !start.is_warm());
                        let ctx = kmeans_ctx(ROOT, bytes);
                        assert_eq!(reseeded_warm(&ctx, None, f), start.is_warm(), "{start:?}");
                        if !start.is_warm() {
                            cold.push((f, c, passed, at_pca_root, tick));
                        }
                        seen += 1;
                    }
                }
            }
            class = after(c);
        }
        first = declared_after(f, FIRST);
    }
    assert_eq!(seen, 48);
    assert_eq!(
        cold,
        [(FirstUpdate::FromEmptyAt(FIRST), None, 0, true, FIRST)]
    );
    // Nothing declared (production): a chain's first job at update 0, at its
    // PCA chain's first job, with no class and nothing passed over (the row
    // a promotion to an empty label numbers 0, whatever Python computed it
    // from) is warm, and so at every other number: the decision does not
    // depend on how the updates are numbered.
    for tick in 0..=5 {
        let bytes = kmeans_first(tick, true, None, 0);
        let m = Manifest::parse(&bytes).unwrap();
        assert_eq!(
            KmeansStart::of(&m, FirstUpdate::Undeclared),
            KmeansStart::Undeclared,
            "{tick}"
        );
        assert!(reseeded_warm(
            &kmeans_ctx(ROOT, bytes),
            None,
            FirstUpdate::default()
        ));
    }
    // A source declared with Python's own numbering: its first update is 0.
    let at_zero = kmeans_first(PYTHON_FIRST_TICK, true, None, 0);
    let declared = FirstUpdate::FromEmptyAt(PYTHON_FIRST_TICK);
    assert!(!reseeded_warm(
        &kmeans_ctx(ROOT, at_zero.clone()),
        None,
        declared
    ));
    assert!(reseeded_warm(
        &kmeans_ctx(ROOT, kmeans_first(1, true, None, 0)),
        None,
        declared
    ));
    // No PCA job bound at all: not known to be at its PCA chain's first job.
    let mut none = Manifest::parse(&at_zero).unwrap();
    none.upstream = None;
    assert_eq!(
        KmeansStart::of(&none, declared),
        KmeansStart::AfterItsPcaChain
    );
    // A manifest that does not parse is read as warm.
    assert!(reseeded_warm(
        &kmeans_ctx(ROOT, b"not a manifest".to_vec()),
        None,
        FirstUpdate::FromEmptyAt(FIRST)
    ));
}

/// The fact is carried for the chain's life from its first job; later jobs
/// read it from the result they continued from, whatever their own manifest
/// says; a PCA result never carries it; and a seed after a gap carries it
/// beside `alternatives_unseeded`, a warm start that is not one after a gap
/// never the other fact.
#[test]
fn a_warm_kmeans_chain_carries_the_fact_for_its_life() {
    const DECLARED: FirstUpdate = FirstUpdate::FromEmptyAt(1);
    let carrying = json!({ RESEEDED_WARM: true });
    let gap = json!({ ALTERNATIVES_UNSEEDED: true });
    assert!(reseeded_warm(
        &kmeans_ctx(JOB, vec![]),
        Some(&carrying),
        DECLARED
    ));
    assert!(!reseeded_warm(
        &kmeans_ctx(JOB, vec![]),
        Some(&gap),
        DECLARED
    ));
    assert!(!reseeded_warm(&kmeans_ctx(JOB, vec![]), None, DECLARED));
    let pca = reseeded(MathKind::Pca, 7, Reseed::Parted, None);
    assert!(!reseeded_warm(&ctx(ROOT, 7, pca), None, DECLARED));
    assert!(!reseeded_warm(
        &ctx(JOB, 7, vec![]),
        Some(&carrying),
        DECLARED
    ));
    assert!(reseeded_warm(
        &kmeans_ctx(ROOT, kmeans_reseeded(1)),
        None,
        DECLARED
    ));
    assert!(alternatives_unseeded(
        &kmeans_ctx(ROOT, kmeans_reseeded(1)),
        None
    ));
    assert!(reseeded_warm(
        &kmeans_ctx(ROOT, kmeans_reseeded(0)),
        None,
        DECLARED
    ));
    assert!(!alternatives_unseeded(
        &kmeans_ctx(ROOT, kmeans_reseeded(0)),
        None
    ));
}

fn entry(skipped: i64) -> PastUpdate {
    PastUpdate::of_facts(false, &json!({"skipped_updates": skipped, "in_conv": 30}))
}

#[test]
fn a_chains_first_result_carries_its_own_facts_and_tick() {
    let facts = json!({"comments": 12, "in_conv": 40, "row_order": "agrees"});
    let c = Carried::at_root(&ctx(ROOT, 7, vec![]), &facts).unwrap();
    assert_eq!(c.updates_since_seed, 0);
    assert_eq!(c.root_tick, Some(7));
    assert_eq!(
        c.past(7),
        ChainPast {
            updates_since_seed: 0,
            skipped_since_seed: 0,
            recent: vec![PastUpdate::of_facts(true, &facts)],
            comments_at_root: Some(12),
            in_conv_at_root: Some(40),
            started_from_an_older_update: false,
            alternatives_unseeded: false,
            gap_not_found: false,
            reseeded_warm: false,
            other_code: false,
            history_incomplete: false,
        }
    );
    // A root whose source id has no tick is not whole, and still stored.
    let odd = JobContext::for_unit_test(
        "test".into(),
        ROOT,
        1,
        MathKind::Pca,
        ROOT,
        ChainKey::of(b"key"),
        "no tick".into(),
        7,
        None,
        vec![],
    );
    assert_eq!(Carried::at_root(&odd, &facts), Err(Incomplete::Unreadable));
}

#[test]
fn a_reseeded_root_started_from_an_older_update_says_so_while_it_is_in_the_window() {
    let facts = json!({"reseed": "parted", "comments": 12});
    for (start, older) in [
        (Some(3), true),
        (Some(5), true),
        (Some(6), false),
        (None, false),
    ] {
        let manifest = reseeded(MathKind::Pca, 7, Reseed::Parted, start);
        let c = Carried::at_root(&ctx(ROOT, 7, manifest), &facts).unwrap();
        assert_eq!(c.root_started_from_an_older_update, older, "{start:?}");
        assert_eq!(c.past(7).started_from_an_older_update, older);
        // Gone once the first job's entry has left the window.
        let mut later = c.clone();
        for tick in 8..=8 + WINDOW as i64 {
            later = later.then(entry(0));
            let in_window = tick - 7 <= WINDOW as i64;
            assert_eq!(
                later.past(tick).started_from_an_older_update,
                older && in_window,
                "{tick}"
            );
        }
    }
    // No reseed fact: the manifest is not read at all.
    let c = Carried::at_root(&ctx(ROOT, 7, b"not a manifest".to_vec()), &json!({})).unwrap();
    assert!(!c.root_started_from_an_older_update);
    // A reseed fact with a manifest that does not parse.
    assert_eq!(
        Carried::at_root(&ctx(ROOT, 7, b"not a manifest".to_vec()), &facts),
        Err(Incomplete::Unreadable)
    );
}

#[test]
fn the_window_is_cut_to_five_newest_first_and_the_counts_go_on() {
    let mut c = Carried::at_root(&ctx(ROOT, 1, vec![]), &json!({"comments": 9})).unwrap();
    // Ticks 2, 3, then 5 (one passed over), then 6 to 9.
    let ticks = [2, 3, 5, 6, 7, 8, 9];
    for (n, tick) in ticks.into_iter().enumerate() {
        c = c.then(entry(i64::from(tick == 5)));
        let past = c.past(tick);
        assert_eq!(past.updates_since_seed, n as i64 + 1);
        assert_eq!(past.skipped_since_seed, i64::from(tick >= 5));
        assert_eq!(past.recent.len(), (n + 2).min(WINDOW + 1));
        assert_eq!(past.recent.iter().any(|u| u.root), n + 2 <= WINDOW + 1);
        assert_eq!(past.comments_at_root, Some(9));
    }
    // Newest first: the update passed over is fourth from the newest.
    let skipped: Vec<i64> = c.recent.iter().map(|u| u.skipped).collect();
    assert_eq!(skipped, [0, 0, 0, 0, 1]);
}

#[test]
fn a_kmeans_root_at_or_under_the_floor_seeded_again_as_rebuilt_is_a_small_restart() {
    let pca = Carried::at_root(
        &ctx(ROOT, 4, reseeded(MathKind::Pca, 4, Reseed::Rebuilt, None)),
        &json!({"reseed": "rebuilt", "comments": 30}),
    )
    .unwrap();
    let kmeans = Carried::at_root(
        &ctx(
            ROOT,
            4,
            reseeded(MathKind::Kmeans, 4, Reseed::Rebuilt, None),
        ),
        &json!({"reseed": "rebuilt", "in_conv": 12}),
    )
    .unwrap();
    assert_eq!(kmeans.in_conv_at_root, Some(12));
    let held = reasons(&pca.past(4), &kmeans.past(4));
    assert!(
        held.contains_key(&Reason::RestartSmallConversation),
        "{held:?}"
    );
    assert!(held.contains_key(&Reason::ReseededRebuilt), "{held:?}");
    assert!(!held.contains_key(&Reason::HistoryIncomplete));
}

#[test]
fn an_incomplete_history_is_read_as_inside_its_window_until_the_next_seed() {
    let c = Carried::incomplete(Incomplete::HistoryCut, None, entry(2));
    let past = c.past(10);
    assert!(past.history_incomplete);
    assert_eq!(past.updates_since_seed, 1);
    assert_eq!((past.comments_at_root, past.in_conv_at_root), (None, None));
    // It stays so along the chain, the counts a lower bound.
    let mut later = c.clone();
    for n in 2..=8 {
        later = later.then(entry(0));
        assert_eq!(later.incomplete, Some(Incomplete::HistoryCut));
        assert_eq!(later.updates_since_seed, n);
        assert!(later.recent.len() <= WINDOW + 1);
        let held = reasons(
            &later.past(10 + n),
            &Carried::at_root(&ctx(ROOT, 1, vec![]), &json!({}))
                .unwrap()
                .then(entry(0))
                .past(2),
        );
        assert!(held.contains_key(&Reason::HistoryIncomplete), "{held:?}");
    }
    // A failed read after one: it goes on from what was known.
    let again = Carried::incomplete(Incomplete::ReadFailed, Some(&later), entry(0));
    assert_eq!(again.updates_since_seed, later.updates_since_seed + 1);
    assert_eq!(again.incomplete, Some(Incomplete::ReadFailed));
    // A chain's first result is whole whatever came before it.
    let root = Carried::at_root(&ctx(ROOT, 20, vec![]), &json!({})).unwrap();
    assert_eq!(root.incomplete, None);
}

/// The facts of a predecessor whose carried history is `c`.
fn holding(c: &Carried) -> Value {
    json!({"comments": 3, KEY: serde_json::to_value(c).unwrap()})
}

#[test]
fn a_continuation_extends_the_whole_history_its_step_bound_by_one() {
    let root_facts = json!({"comments": 4, "in_conv": 20});
    let (root, mark) = build(&ctx(ROOT, 3, vec![]), None, &root_facts);
    assert_eq!((root.incomplete, mark), (None, None));
    assert_eq!(root.root_tick, Some(3));
    // A root is built from its own facts whatever it is given.
    let (again, _) = build(&ctx(ROOT, 3, vec![]), Some(&json!({KEY: "x"})), &root_facts);
    assert_eq!(again, root);
    let facts = json!({"skipped_updates": 0, "in_conv": 21});
    let (next, mark) = build(&ctx(JOB, 4, vec![]), Some(&holding(&root)), &facts);
    assert_eq!(mark, None);
    assert_eq!(next, root.then(PastUpdate::of_facts(false, &facts)));
    assert!(next.is_whole());
    assert_eq!(next.past(4).updates_since_seed, 1);
}

#[test]
fn each_kind_of_predecessor_gives_its_history_and_whether_its_mark_is_new() {
    let facts = json!({"skipped_updates": 1});
    let own = PastUpdate::of_facts(false, &facts);
    let after = |previous: Option<&Value>| build(&ctx(JOB, 9, vec![]), previous, &facts);
    // Stored before histories were carried: unknown, newly so.
    let (c, mark) = after(Some(&json!({"comments": 3})));
    assert_eq!(
        c,
        Carried::incomplete(Incomplete::NotCarried, None, own.clone())
    );
    assert_eq!(mark, Some(Incomplete::NotCarried));
    assert!(c.past(9).history_incomplete);
    // There but not a history: unreadable, newly so.
    for odd in [json!("x"), json!(null), json!({"updates_since_seed": 1})] {
        let (c, mark) = after(Some(&json!({KEY: odd})));
        assert_eq!(c.incomplete, Some(Incomplete::Unreadable), "{odd}");
        assert_eq!(mark, Some(Incomplete::Unreadable), "{odd}");
    }
    // An object that parses, with no mark and a null root tick: not whole.
    let mut no_root = Carried::at_root(&ctx(ROOT, 1, vec![]), &json!({})).unwrap();
    no_root.root_tick = None;
    assert!(!no_root.is_whole());
    let (c, mark) = after(Some(&holding(&no_root)));
    assert_eq!(
        (c.incomplete, mark),
        (Some(Incomplete::Unreadable), Some(Incomplete::Unreadable))
    );
    // No predecessor bound for a job that is not its chain's first.
    let (c, mark) = after(None);
    assert_eq!(
        (c.incomplete, mark),
        (Some(Incomplete::Unreadable), Some(Incomplete::Unreadable))
    );
    // Every existing mark is carried on, counting on, and is not new here.
    for why in [
        Incomplete::ReadFailed,
        Incomplete::HistoryCut,
        Incomplete::Unreadable,
        Incomplete::OverBudget,
        Incomplete::NotCarried,
    ] {
        let marked = Carried::incomplete(why, None, entry(0)).then(entry(0));
        let (c, mark) = after(Some(&holding(&marked)));
        assert_eq!(c.incomplete, Some(why), "{why:?}");
        assert_eq!(mark, None, "{why:?}");
        assert_eq!(c.updates_since_seed, marked.updates_since_seed + 1);
        assert_eq!(c.recent.first(), Some(&own));
        assert!(c.past(9).history_incomplete);
    }
}

#[test]
fn a_mark_is_carried_through_consecutive_results_until_the_next_seed() {
    for why in [Incomplete::OverBudget, Incomplete::NotCarried] {
        let mut c = Carried::incomplete(why, None, entry(0));
        for (n, tick) in (2..=9).enumerate() {
            let (next, mark) = build(&ctx(JOB, tick, vec![]), Some(&holding(&c)), &json!({}));
            assert_eq!((next.incomplete, mark), (Some(why), None), "{tick}");
            assert_eq!(next.updates_since_seed, n as i64 + 2);
            assert!(next.recent.len() <= WINDOW + 1);
            c = next;
        }
        // A new root is whole, whatever the chain before it carried.
        let (seed, mark) = build(&ctx(ROOT, 10, vec![]), Some(&holding(&c)), &json!({}));
        assert_eq!((seed.incomplete, mark), (None, None));
        assert!(seed.is_whole());
    }
}

/// What the due rule reads is the value under the key, not the facts: the
/// statement projects `facts->'chain_past'`.
#[test]
fn the_value_under_the_key_is_read_as_itself() {
    let whole = Carried::at_root(&ctx(ROOT, 1, vec![]), &json!({})).unwrap();
    let inner = serde_json::to_value(&whole).unwrap();
    assert!(Stored::of_value(Some(&inner)).is_whole());
    assert_eq!(Stored::of_value(Some(&inner)), Stored::of(&holding(&whole)));
    // Read as whole facts, the inner value has no key: absent, never whole.
    assert_eq!(Stored::of(&inner), Stored::Absent);
    assert_eq!(Stored::of_value(None), Stored::Absent);
    assert!(!Stored::of_value(None).is_whole());
    assert_eq!(Stored::of_value(Some(&json!(null))), Stored::Unreadable);
    let marked = Carried::incomplete(Incomplete::OverBudget, None, entry(0));
    assert!(!Stored::of_value(Some(&serde_json::to_value(&marked).unwrap())).is_whole());
}

#[test]
fn the_carried_form_is_read_back_exactly_and_nothing_else_is() {
    let manifest = reseeded(MathKind::Pca, 7, Reseed::Rebuilt, Some(2));
    let whole = Carried::at_root(
        &ctx(ROOT, 7, manifest),
        &json!({"reseed": "rebuilt", "comments": 3}),
    )
    .unwrap()
    .then(entry(1));
    let cut = Carried::incomplete(Incomplete::HistoryCut, None, entry(0));
    let over = Carried::incomplete(Incomplete::OverBudget, None, entry(0));
    let not_carried = Carried::incomplete(Incomplete::NotCarried, None, entry(0));
    for c in [whole, cut, over, not_carried] {
        let facts = json!({"comments": 3, KEY: serde_json::to_value(&c).unwrap()});
        assert_eq!(Stored::of(&facts), Stored::Present(c.clone()));
        // Whole ones carry no `incomplete` key at all.
        assert_eq!(
            facts[KEY].get("incomplete").is_some(),
            c.incomplete.is_some()
        );
    }
    // Absent, and there but unreadable, are told apart.
    assert_eq!(Stored::of(&json!({"comments": 3})), Stored::Absent);
    assert_eq!(
        Stored::of(&json!({KEY: {"updates_since_seed": 1}})),
        Stored::Unreadable
    );
    assert_eq!(Stored::of(&json!({KEY: "x"})), Stored::Unreadable);
    assert_eq!(Stored::of(&json!({KEY: null})), Stored::Unreadable);
    let mut extra =
        serde_json::to_value(Carried::incomplete(Incomplete::Unreadable, None, entry(0))).unwrap();
    extra["more"] = json!(1);
    assert_eq!(Stored::of(&json!({KEY: extra})), Stored::Unreadable);
    let mut unknown_mark =
        serde_json::to_value(Carried::incomplete(Incomplete::HistoryCut, None, entry(0))).unwrap();
    unknown_mark["incomplete"] = json!("another_reason");
    assert_eq!(Stored::of(&json!({KEY: unknown_mark})), Stored::Unreadable);
}

/// The over-budget mark is its own stored name, carried on by every later
/// result with null lifetime counts, and gone at the chain's next seed.
#[test]
fn an_over_budget_history_is_carried_on_until_the_next_seed() {
    assert_eq!(Incomplete::OverBudget.name(), "over_budget");
    assert_eq!(Incomplete::NotCarried.name(), "not_carried");
    let over = Carried::incomplete(Incomplete::OverBudget, None, entry(0));
    assert_eq!(
        serde_json::to_value(&over).unwrap()["incomplete"],
        json!("over_budget")
    );
    let later = over.then(entry(0)).then(entry(0));
    assert_eq!(later.incomplete, Some(Incomplete::OverBudget));
    let past = later.past(9);
    assert!(past.history_incomplete);
    assert_eq!(
        (
            past.comments_at_root,
            past.in_conv_at_root,
            past.skipped_since_seed
        ),
        (None, None, 0)
    );
    assert!(reasons(&past, &past).contains_key(&Reason::HistoryIncomplete));
    let seed = Carried::at_root(&ctx(ROOT, 9, vec![]), &json!({})).unwrap();
    assert_eq!(seed.incomplete, None);
}

#[test]
fn the_carried_history_is_not_in_the_steps_code_identity() {
    let steps = include_str!("../../steps.rs");
    let list = steps.split("const MANIFESTS").next().unwrap_or(steps);
    for file in ["carried.rs", "observe.rs", "store.rs", "compare.rs"] {
        assert!(!list.contains(file), "{file}");
    }
}
