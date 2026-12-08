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
    JobContext {
        env: "test".into(),
        job_id: job,
        zid: 1,
        kind: MathKind::Pca,
        root_job_id: ROOT,
        chain_key: ChainKey::of(b"key"),
        source_id: format!("tick:{tick};capture:{}", "e".repeat(64)),
        order_key: tick,
        previous_job_id: (job != ROOT).then_some(JOB),
        manifest,
    }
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
            history_incomplete: false,
        }
    );
    // A root whose source id has no tick is not whole, and still stored.
    let mut odd = ctx(ROOT, 7, vec![]);
    odd.source_id = "no tick".into();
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

#[test]
fn only_a_missing_history_or_one_a_failed_read_left_is_rebuilt() {
    let whole = Carried::at_root(&ctx(ROOT, 1, vec![]), &json!({})).unwrap();
    let left = |why| Stored::Present(Carried::incomplete(why, None, entry(0)));
    assert!(rebuilds(&Stored::Absent));
    assert!(!rebuilds(&Stored::Present(whole)));
    assert!(rebuilds(&left(Incomplete::ReadFailed)));
    assert!(!rebuilds(&left(Incomplete::HistoryCut)));
    assert!(!rebuilds(&left(Incomplete::Unreadable)));
    // A read that ran out of its allowance is never walked again.
    assert!(!rebuilds(&left(Incomplete::OverBudget)));
    // There but not a history: never rebuilt in its place.
    assert!(!rebuilds(&Stored::Unreadable));
}

#[test]
fn with_no_connection_a_first_result_is_whole_and_a_later_one_is_marked_read_failed() {
    let facts = json!({"comments": 4, "in_conv": 20});
    let (root, mark) = build(None, &ctx(ROOT, 3, vec![]), &facts);
    assert_eq!((root.incomplete, mark), (None, None));
    assert_eq!(root.root_tick, Some(3));
    let (later, mark) = build(None, &ctx(JOB, 4, vec![]), &facts);
    assert_eq!(later.incomplete, Some(Incomplete::ReadFailed));
    // New here, so it is the mark to report once the result is stored.
    assert_eq!(mark, Some(Incomplete::ReadFailed));
    assert_eq!(later.recent, vec![PastUpdate::of_facts(false, &facts)]);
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
    for c in [whole, cut, over] {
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
