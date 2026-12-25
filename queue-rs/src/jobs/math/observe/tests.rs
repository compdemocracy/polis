#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::math::compare::tests as fixture;
use polis_pca_kmeans::state::{write_kmeans, write_pca, write_repness};
use std::collections::BTreeMap;

const JOB: Uuid = Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);
const CHAIN: Uuid = Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);
const FIRST: Uuid = Uuid::from_u128(0x3333_3333_3333_3333_3333_3333_3333_3333);

fn ctx() -> JobContext {
    JobContext::for_unit_test(
        "test".into(),
        JOB,
        fixture::ZID,
        MathKind::Repness,
        CHAIN,
        ChainKey::of(b"key"),
        "tick:41;capture:none".into(),
        41,
        None,
        vec![],
    )
}

fn row(output: Vec<u8>) -> ResultRow {
    ResultRow {
        job_id: JOB,
        zid: fixture::ZID,
        root_job_id: CHAIN,
        chain_key: ChainKey::of(b"key"),
        order_key: 41,
        code_digest: "ab".repeat(32),
        input_digest: None,
        output_sha256: "cd".repeat(32),
        output,
        facts: json!({}),
    }
}

/// A chain whose last updates show nothing: no seed in the window, and a
/// conversation that was not small at its first.
fn quiet() -> ChainPast {
    ChainPast {
        updates_since_seed: 9,
        recent: vec![PastUpdate::default(); WINDOW + 1],
        comments_at_root: Some(7),
        in_conv_at_root: Some(15),
        ..ChainPast::default()
    }
}

/// The same with one update changed, `age` updates back.
fn with(age: usize, change: impl FnOnce(&mut PastUpdate)) -> ChainPast {
    let mut past = quiet();
    change(&mut past.recent[age]);
    past
}

fn material(document: &Value, pca_past: ChainPast) -> Material {
    material_with(document, pca_past, quiet())
}

fn material_with(document: &Value, pca_past: ChainPast, kmeans_past: ChainPast) -> Material {
    let (pca, kmeans, repness) = fixture::outputs();
    let capture = fixture::capture(document);
    Material {
        capture: capture.canonical_bytes(),
        capture_sha256: capture.digest(),
        math_tick: 41,
        pca: row(write_pca(&pca).unwrap()),
        kmeans: row(write_kmeans(&kmeans).unwrap()),
        repness: row(write_repness(&repness).unwrap()),
        pca_past,
        kmeans_past,
    }
}

#[test]
fn the_reasons_are_the_facts_of_the_last_five_updates_of_the_chains() {
    let of = |pca: &ChainPast, kmeans: &ChainPast| -> Vec<&'static str> {
        reasons(pca, kmeans).keys().map(|r| r.name()).collect()
    };
    let none: [&str; 0] = [];
    assert_eq!(of(&quiet(), &quiet()), none);
    for age in 0..=WINDOW {
        assert_eq!(of(&with(age, |u| u.root = true), &quiet()), ["seeded"]);
        assert_eq!(of(&quiet(), &with(age, |u| u.root = true)), ["seeded"]);
        let parted = with(age, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Parted);
        });
        assert_eq!(of(&parted, &quiet()), ["reseeded_parted"]);
        assert_eq!(
            of(&with(age, |u| u.row_order_differs = true), &quiet()),
            ["row_order"]
        );
        assert_eq!(
            of(&with(age, |u| u.skipped = 2), &quiet()),
            ["skipped_updates"]
        );
        assert_eq!(
            of(&quiet(), &with(age, |u| u.skipped = 1)),
            ["skipped_updates"]
        );
    }
    // Rebuilt, with the size of the new k-means chain's first set.
    let rebuilt = with(2, |u| {
        u.root = true;
        u.reseed = Some(Reseed::Rebuilt);
    });
    for (size, expected) in [
        (15, &["reseeded_rebuilt", "restart_small_conversation"][..]),
        (16, &["reseeded_rebuilt"][..]),
    ] {
        let first = with(2, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Rebuilt);
            u.in_conv = Some(size);
        });
        assert_eq!(of(&rebuilt, &first), expected, "{size}");
        // A k-means chain that began an update later carries no class.
        let later = with(1, |u| {
            u.root = true;
            u.in_conv = Some(size);
        });
        assert_eq!(of(&rebuilt, &later), expected, "{size}");
    }
    // A small conversation whose chain was not seeded again has no excuse.
    assert_eq!(of(&quiet(), &with(0, |u| u.in_conv = Some(4))), none);
    // A re-seeded chain whose start vectors are older than the update before.
    let stale = ChainPast {
        started_from_an_older_update: true,
        ..rebuilt
    };
    assert_eq!(
        of(&stale, &quiet()),
        ["reseeded_rebuilt", "skipped_updates"]
    );
    // Passed over before the window: only what does not fade.
    let long_ago = ChainPast {
        skipped_since_seed: 3,
        ..quiet()
    };
    assert_eq!(of(&long_ago, &quiet()), ["skipped_since_seed"]);
}

#[test]
fn the_verdict_follows_the_differences_and_the_reasons_that_explain_them() {
    let judged = |change: fn(&mut Value), past: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        judge(&material(&d, past)).unwrap()
    };
    let seeded = || with(1, |u| u.root = true);
    let same: fn(&mut Value) = |_| {};
    assert_eq!(judged(same, quiet()).verdict(), "agrees");
    // Nothing differs in the window either: it agrees there too.
    let inside = judged(same, seeded());
    assert_eq!(inside.verdict(), "agrees");
    assert!(inside.reasons.keys().eq([&Reason::Seeded]));

    let outside = judged(fixture::move_a_base_cluster, quiet());
    assert_eq!(outside.verdict(), "differs");
    assert_eq!(
        outside.unexplained,
        BTreeSet::from([Field::Groups, Field::Repness])
    );
    let inside = judged(fixture::move_a_base_cluster, seeded());
    assert_eq!(inside.verdict(), "differs_in_window");
    assert_eq!(inside.unexplained, BTreeSet::new());

    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    assert_eq!(judged(center, seeded()).verdict(), "differs");
}

/// "Agrees" at a chain's first update is another verdict, and only what no
/// seed and no reason had a part in is judged.
#[test]
fn a_chains_first_update_agrees_at_seed_and_is_not_judged() {
    let first = || ChainPast {
        updates_since_seed: 0,
        recent: vec![PastUpdate {
            root: true,
            ..PastUpdate::default()
        }],
        ..quiet()
    };
    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        let judged = judge(&material_with(&d, pca, kmeans)).unwrap();
        (judged.verdict(), judged.is_judged())
    };
    let same: fn(&mut Value) = |_| {};
    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    assert_eq!(verdict(same, first(), first()), ("agrees_at_seed", false));
    // The younger of the two chains counts.
    assert_eq!(verdict(same, quiet(), first()), ("agrees_at_seed", false));
    // A difference there is one like any other.
    assert_eq!(verdict(center, first(), first()), ("differs", false));
    // Never judged at a seed, even if its reason were not found.
    let no_reason = || ChainPast {
        updates_since_seed: 0,
        ..quiet()
    };
    assert_eq!(verdict(center, no_reason(), quiet()), ("differs", false));
    // One update later the line says it agrees, in the window still.
    let second = || ChainPast {
        updates_since_seed: 1,
        ..with(1, |u| u.root = true)
    };
    assert_eq!(verdict(same, second(), second()), ("agrees", false));
    assert_eq!(verdict(same, quiet(), quiet()), ("agrees", true));
    assert_eq!(verdict(center, quiet(), quiet()), ("differs", true));
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    assert_eq!(
        verdict(groups, second(), quiet()),
        ("differs_in_window", false)
    );
}

/// A k-means chain seeded again as parted with no update passed over, from
/// Python's document of a warm state (`reseeded_warm`): every line names
/// `alternatives_unseeded`, in the window and past it, beside the window's
/// own reasons, which cover what they covered before, by either chain's
/// facts (unlike after a gap). Past the window k and the groups are not
/// judged; the PCA is.
#[test]
fn a_kmeans_chain_seeded_again_from_pythons_warm_state_leaves_k_unjudged_for_its_life() {
    let of = |pca: &ChainPast, kmeans: &ChainPast| -> Vec<&'static str> {
        reasons(pca, kmeans).keys().map(|r| r.name()).collect()
    };
    let parted = |age: usize| {
        with(age, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Parted);
        })
    };
    let warm = |past: ChainPast| ChainPast {
        reseeded_warm: true,
        ..past
    };
    for age in 0..=WINDOW {
        assert_eq!(
            of(&parted(age), &warm(parted(age))),
            ["reseeded_parted", "alternatives_unseeded"],
            "{age}"
        );
        // The PCA chain's reasons still cover the k-means fields they did.
        let row_order = with(age, |u| u.row_order_differs = true);
        assert_eq!(
            reasons(&row_order, &warm(quiet()))[&Reason::RowOrder],
            reasons(&row_order, &quiet())[&Reason::RowOrder],
            "{age}"
        );
        assert_eq!(
            reasons(&parted(age), &warm(quiet()))[&Reason::ReseededParted],
            reasons(&parted(age), &quiet())[&Reason::ReseededParted],
            "{age}"
        );
    }
    assert_eq!(of(&quiet(), &warm(quiet())), ["alternatives_unseeded"]);
    // Without the fact, the window is all there is (the build before this).
    assert_eq!(of(&quiet(), &quiet()), Vec::<&str>::new());

    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        let j = judge(&material_with(&d, pca, kmeans)).unwrap();
        (j.verdict(), j.is_judged())
    };
    let same: fn(&mut Value) = |_| {};
    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    assert_eq!(
        verdict(same, quiet(), warm(quiet())),
        ("agrees_in_part", true)
    );
    assert_eq!(
        verdict(groups, quiet(), warm(quiet())),
        ("differs_in_window", false)
    );
    assert_eq!(verdict(center, quiet(), warm(quiet())), ("differs", true));
    // The same chain read as the build before this read it.
    assert_eq!(verdict(groups, quiet(), quiet()), ("differs", true));
}

/// A seed completed after updates passed over (its first entry: the root, a
/// class, updates passed over): at its own update the reasons are those of a
/// seed, and a line where nothing differs says `seed`; once it is not the
/// newest entry it explains nothing. `alternatives_unseeded` on the k-means
/// chain holds on every update and explains k, the groups and what follows
/// from them; a `differs` it does not explain stays judged, agreement is not.
#[test]
fn a_seed_completed_after_a_gap_is_a_seed_at_its_update_and_no_window_after_it() {
    let of = |pca: &ChainPast, kmeans: &ChainPast| -> Vec<&'static str> {
        reasons(pca, kmeans).keys().map(|r| r.name()).collect()
    };
    let completed = |age: usize, since: i64| ChainPast {
        updates_since_seed: since,
        ..with(age, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Parted);
            u.skipped = 1;
        })
    };
    assert!(completed_a_seed(&completed(0, 0).recent[0]));
    let unseeded = |past: ChainPast| ChainPast {
        alternatives_unseeded: true,
        ..past
    };
    // At its own update: the seed's reasons, and the k-means chain's own.
    assert_eq!(
        of(&completed(0, 0), &unseeded(completed(0, 0))),
        [
            "reseeded_parted",
            "skipped_updates",
            "alternatives_unseeded"
        ]
    );
    // After it: only the k-means chain's, for as long as the chain lives.
    for age in 1..=WINDOW {
        let since = age as i64;
        assert_eq!(
            of(&completed(age, since), &unseeded(completed(age, since))),
            ["alternatives_unseeded"],
            "{age}"
        );
    }
    assert_eq!(of(&quiet(), &unseeded(quiet())), ["alternatives_unseeded"]);
    // A seed with no update passed over still has its window.
    let ordinary = with(2, |u| {
        u.root = true;
        u.reseed = Some(Reseed::Parted);
    });
    assert!(!completed_a_seed(&ordinary.recent[2]));
    assert_eq!(of(&ordinary, &quiet()), ["reseeded_parted"]);

    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        let j = judge(&material_with(&d, pca, kmeans)).unwrap();
        (j.verdict(), j.is_judged())
    };
    let same: fn(&mut Value) = |_| {};
    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    // The seed's own line: a copy, never an agreement.
    assert_eq!(
        verdict(same, completed(0, 0), unseeded(completed(0, 0))),
        ("seed", false)
    );
    assert_eq!(
        verdict(center, completed(0, 0), unseeded(completed(0, 0))),
        ("differs", false)
    );
    // The k-means chain alone completed a seed: its line says so too.
    assert_eq!(
        verdict(same, quiet(), unseeded(completed(0, 0))),
        ("seed", false)
    );
    // An ordinary first update still agrees at seed.
    let first = ChainPast {
        updates_since_seed: 0,
        recent: vec![PastUpdate {
            root: true,
            ..PastUpdate::default()
        }],
        ..quiet()
    };
    assert_eq!(
        verdict(same, first.clone(), first),
        ("agrees_at_seed", false)
    );
    // After it: what the groups explain is not judged; the PCA is.
    let next = || completed(1, 1);
    assert_eq!(
        verdict(groups, next(), unseeded(next())),
        ("differs_in_window", false)
    );
    assert_eq!(verdict(center, next(), unseeded(next())), ("differs", true));
    // Nothing differs: never `agrees` for the k and groups it did not
    // judge; the rest was judged equal (the build before this said
    // `agrees`, judged 0).
    assert_eq!(
        verdict(same, next(), unseeded(next())),
        ("agrees_in_part", true)
    );
    // A reason covering every field compared: nothing judged, and the word
    // says so.
    let d = fixture::document();
    let mut j = judge(&material_with(&d, next(), unseeded(next()))).unwrap();
    let every: BTreeSet<Field> = Field::ALL.into_iter().collect();
    j.reasons.insert(Reason::HistoryIncomplete, every.clone());
    assert!(j.judged_fields().is_empty());
    assert_eq!((j.verdict(), j.is_judged()), ("equal_unjudged", false));
    j.reasons.remove(&Reason::HistoryIncomplete);
    assert_eq!(
        j.judged_fields(),
        every
            .into_iter()
            .filter(|f| ![Field::K, Field::Groups, Field::GroupCenters].contains(f))
            .collect()
    );
    // Without a gap an agreement past the seed with no reason is `agrees`,
    // as before, and with one it is `agrees`, not judged, as before.
    assert_eq!(verdict(same, next(), next()), ("agrees", true));
    let window = with(1, |u| u.row_order_differs = true);
    assert_eq!(verdict(same, window, next()), ("agrees", false));
    // No reason beside it takes the line's judgment away: a centre no
    // reason explains is judged with the PCA chain's row order in its
    // window, and with its older seed (the build before this left such a
    // centre unjudged).
    let window = with(1, |u| u.row_order_differs = true);
    assert_eq!(verdict(center, window, unseeded(next())), ("differs", true));
    let older_seed = with(3, |u| u.root = true);
    assert_eq!(
        verdict(center, older_seed.clone(), unseeded(next())),
        ("differs", true)
    );
    // The PCA chain's older seed covers its own components, never the
    // k-means fields of a chain seeded after a gap: a base cluster's centre
    // apart, with the components equal, is judged `differs`.
    assert_eq!(
        reasons(&older_seed, &unseeded(next()))[&Reason::Seeded],
        BTreeSet::from([Field::PcaComps])
    );
    let base_centre: fn(&mut Value) = |d| d["base-clusters"]["x"][0] = json!(99.0);
    assert_eq!(
        verdict(base_centre, older_seed.clone(), unseeded(next())),
        ("differs", true)
    );
    // Without a gap the older seed still covers them, as before.
    assert_eq!(
        verdict(base_centre, older_seed, next()),
        ("differs_in_window", false)
    );
    // Without the reason, a chain past its seed is judged as before.
    assert_eq!(verdict(groups, next(), next()), ("differs", true));
}

/// Python's in-conversation set one participant short (and so its clusters),
/// with one update passed over long ago or just now: excused only when the
/// conversation was small at the chain's first update.
#[test]
fn an_update_passed_over_excuses_the_in_conversation_set_only_in_a_small_conversation() {
    let mut d = fixture::document();
    fixture::leave_a_participant_out(&mut d);
    let long_ago = ChainPast {
        skipped_since_seed: 1,
        updates_since_seed: 5_000,
        ..quiet()
    };
    let just_now = ChainPast {
        skipped_since_seed: 1,
        ..with(0, |u| u.skipped = 1)
    };
    for past in [long_ago, just_now] {
        for (comments, in_conv, small) in [(7, 15, false), (6, 15, true), (7, 14, true)] {
            let pca = ChainPast {
                comments_at_root: Some(comments),
                ..past.clone()
            };
            let kmeans = ChainPast {
                in_conv_at_root: Some(in_conv),
                ..past.clone()
            };
            let j = judge(&material_with(&d, pca, kmeans)).unwrap();
            assert!(j.compared.differing().contains(&Field::InConv));
            assert_eq!(
                (j.verdict(), j.unexplained.contains(&Field::InConv)),
                if small {
                    ("differs_in_window", false)
                } else {
                    ("differs", true)
                },
                "{comments} {in_conv}"
            );
        }
    }
}

/// The PCA never reads the k-means: what only the k-means chain did excuses
/// its own fields and no component.
#[test]
fn a_reason_of_the_kmeans_chain_alone_excuses_nothing_of_the_pca() {
    let component: fn(&mut Value) = |d| {
        let x = &mut d["pca"]["comps"][0][0];
        *x = json!(x.as_f64().unwrap() + 0.3);
    };
    let columns: fn(&mut Value) = |d| {
        d["tids"].as_array_mut().unwrap().swap(0, 3);
        d["pca"]["center"].as_array_mut().unwrap().swap(0, 3);
        for comp in d["pca"]["comps"].as_array_mut().unwrap() {
            comp.as_array_mut().unwrap().swap(0, 3);
        }
    };
    let rows: fn(&mut Value) = |d| d["in-conv"].as_array_mut().unwrap().swap(0, 1);
    let skipped = || ChainPast {
        skipped_since_seed: 1,
        ..with(0, |u| u.skipped = 1)
    };
    let new = || with(1, |u| u.root = true);
    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        judge(&material_with(&d, pca, kmeans)).unwrap().verdict()
    };
    for (change, seed_explains) in [(component, true), (columns, false), (rows, false)] {
        assert_eq!(verdict(change, quiet(), skipped()), "differs");
        assert_eq!(verdict(change, quiet(), new()), "differs");
        assert_eq!(verdict(change, skipped(), quiet()), "differs_in_window");
        let by_seed = if seed_explains {
            "differs_in_window"
        } else {
            "differs"
        };
        assert_eq!(verdict(change, new(), quiet()), by_seed);
        // Start vectors older than the update before are no more than that.
        let stale = ChainPast {
            started_from_an_older_update: true,
            ..quiet()
        };
        assert_eq!(verdict(change, stale, quiet()), by_seed);
    }
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    for kmeans in [skipped(), new()] {
        assert_eq!(verdict(groups, quiet(), kmeans), "differs_in_window");
    }
}

/// An update passed over before the window is named only while one of the two
/// things it lastingly changes still differs, so the chain is judged again.
#[test]
fn an_old_update_passed_over_is_named_only_while_its_effect_is_there() {
    let past = ChainPast {
        skipped_since_seed: 3,
        ..quiet()
    };
    let same = judge(&material(&fixture::document(), past.clone())).unwrap();
    assert_eq!((same.verdict(), same.is_judged()), ("agrees", true));
    assert_eq!(same.skipped_since_seed, 3);
    let mut d = fixture::document();
    d["tids"].as_array_mut().unwrap().swap(0, 3);
    d["pca"]["center"].as_array_mut().unwrap().swap(0, 3);
    for comp in d["pca"]["comps"].as_array_mut().unwrap() {
        comp.as_array_mut().unwrap().swap(0, 3);
    }
    let parted = judge(&material(&d, past)).unwrap();
    assert_eq!(
        (parted.verdict(), parted.is_judged()),
        ("differs_in_window", false)
    );
    assert!(parted.reasons.keys().eq([&Reason::SkippedSinceSeed]));
}

/// The whole of `observation` around a panic in either half: a line like any
/// other, and the caller goes on.
#[test]
fn a_panic_in_the_read_or_in_the_comparison_is_a_line() {
    let good = || material(&fixture::document(), quiet());
    let of = |l: String| held_to_the_list(&l);
    let first = |id: &mut Option<Uuid>| *id = Some(FIRST);
    let fine = of(observed(
        &ctx(),
        |id| {
            first(id);
            Ok(good())
        },
        judge,
    ));
    assert_eq!(
        (&fine["verdict"], &fine["judged"]),
        (&json!("agrees"), &json!(1))
    );
    let compared = of(observed(
        &ctx(),
        |id| {
            first(id);
            Ok(good())
        },
        |_| panic!("a panic in the comparison"),
    ));
    let read = of(observed(
        &ctx(),
        |id| {
            first(id);
            panic!("a panic in the read")
        },
        judge,
    ));
    for l in [compared, read] {
        assert_eq!(l["verdict"], "not_compared");
        assert_eq!(l["reason"], "panicked");
        assert_eq!(l["judged"], 0);
        // The conversation's id was read before it.
        assert_eq!(l["first_chain"], FIRST.to_string());
    }
}

#[test]
fn what_cannot_be_read_is_not_compared_with_its_reason() {
    let reason = |m: &Material| judge(m).unwrap_err();
    let good = || material(&fixture::document(), quiet());
    let mut m = good();
    m.capture = b"{}".to_vec();
    assert_eq!(reason(&m), NotCompared::CaptureUnreadable);
    let mut m = good();
    m.math_tick = 42;
    assert_eq!(reason(&m), NotCompared::CaptureUnreadable);
    let mut m = good();
    m.kmeans.output = b"not json".to_vec();
    assert_eq!(reason(&m), NotCompared::ResultUnreadable);
    let mut d = fixture::document();
    d["repness"] = json!(7);
    assert_eq!(
        reason(&material(&d, quiet())),
        NotCompared::DocumentUnreadable
    );
    assert_eq!(
        caught::<()>(|| panic!("a panic in the comparison")),
        Err(NotCompared::Panicked)
    );
    // No connection, and a manifest that is not one: a line all the same.
    let l: Value = serde_json::from_str(&observation(None, &ctx())).unwrap();
    assert_eq!(l["verdict"], "not_compared");
    assert_eq!(l["reason"], "no_connection");
}

/// What a key's value may be, besides null.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Exactly one of these.
    OneOf(&'static [&'static str]),
    /// Names of the closed lists, joined by commas, or "none".
    Names,
    Uuid,
    Hex12,
    Env,
    Int,
    Float,
    Bool,
}

/// The line's keys, all of them, and what each may hold.
fn keys() -> BTreeMap<String, Kind> {
    let mut keys: BTreeMap<String, Kind> = [
        ("event", Kind::OneOf(&[EVENT])),
        ("schema", Kind::OneOf(&[SCHEMA])),
        ("env", Kind::Env),
        ("job_id", Kind::Uuid),
        ("first_chain", Kind::Uuid),
        ("chain", Kind::Uuid),
        ("math_tick", Kind::Int),
        ("code", Kind::Hex12),
        ("verdict", Kind::OneOf(&VERDICTS)),
        ("judged", Kind::Int),
        ("reason", Kind::Names),
        ("updates_since_seed", Kind::Int),
        ("skipped_updates", Kind::Int),
        ("skipped_since_seed", Kind::Int),
        ("window_reasons", Kind::Names),
        ("differing", Kind::Names),
        ("unexplained", Kind::Names),
        ("k_rust", Kind::Int),
        ("k_python", Kind::Int),
        ("participants_in_another_group", Kind::Int),
        ("participants_in_another_base_cluster", Kind::Int),
        ("participants_in_one_in_conv_only", Kind::Int),
        ("read_ms", Kind::Int),
        ("compare_ms", Kind::Int),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for exact in [
        "comments",
        "column_order",
        "row_order",
        "in_conv",
        "base_clusters",
        "k",
        "groups",
        "repness",
        "consensus",
    ] {
        keys.insert(format!("{exact}_equal"), Kind::Bool);
    }
    for float in [
        "pca_center",
        "pca_comps",
        "base_centers",
        "group_centers",
        "repness_stats",
        "consensus_stats",
    ] {
        keys.insert(format!("{float}_equal"), Kind::Bool);
        keys.insert(format!("{float}_max_diff"), Kind::Float);
    }
    keys
}

fn held_to_the_list(line: &str) -> Value {
    assert!(
        line.len() <= MAX_LINE_BYTES && !line.contains('\n'),
        "{line}"
    );
    let value: Value = serde_json::from_str(line).unwrap();
    let object = value.as_object().unwrap();
    let keys = keys();
    assert_eq!(
        object.keys().collect::<BTreeSet<_>>(),
        keys.keys().collect::<BTreeSet<_>>()
    );
    let names: BTreeSet<&str> = Field::ALL
        .map(Field::name)
        .into_iter()
        .chain(Reason::ALL.map(Reason::name))
        .chain(NotCompared::ALL.map(NotCompared::name))
        .chain(["none"])
        .collect();
    for (key, v) in object {
        let ok = v.is_null()
            || match keys[key] {
                Kind::OneOf(list) => v.as_str().is_some_and(|s| list.contains(&s)),
                Kind::Names => v
                    .as_str()
                    .is_some_and(|s| s.split(',').all(|n| names.contains(n))),
                Kind::Uuid => v.as_str().is_some_and(|s| Uuid::parse_str(s).is_ok()),
                Kind::Hex12 => v
                    .as_str()
                    .is_some_and(|s| s.len() == 12 && s.bytes().all(|b| b.is_ascii_hexdigit())),
                Kind::Env => v == "test",
                Kind::Int => v.is_i64() || v.is_u64(),
                Kind::Float => v.is_f64(),
                Kind::Bool => v.is_boolean(),
            };
        assert!(ok, "{key}: {v}");
    }
    value
}

/// The fixture's participants are 700001 to 700024, its comments 800001 to
/// 800012 and its conversation 900001, so one of them anywhere in a line,
/// whole or inside a longer text, is seen.
fn names_no_one(line: &str) {
    for p in 0..fixture::PARTICIPANTS {
        assert!(
            !line.contains(&(fixture::FIRST_PID + p).to_string()),
            "{line}"
        );
    }
    for c in 0..fixture::COMMENTS {
        assert!(
            !line.contains(&(fixture::FIRST_TID + c).to_string()),
            "{line}"
        );
    }
    assert!(!line.contains(&fixture::ZID.to_string()), "{line}");
}

#[test]
fn a_line_has_the_fixed_keys_and_names_no_participant_comment_or_conversation() {
    let agrees = line(
        &ctx(),
        Some(FIRST),
        &judge(&material(&fixture::document(), quiet())),
        3,
        1,
    );
    let v = held_to_the_list(&agrees);
    names_no_one(&agrees);
    assert_eq!(v["verdict"], "agrees");
    assert_eq!(v["event"], "math_shadow_observation");
    assert_eq!(v["chain"], CHAIN.to_string());
    assert_eq!(v["first_chain"], FIRST.to_string());
    assert_eq!(v["code"], "abababababab");
    assert_eq!(
        (&v["differing"], &v["window_reasons"]),
        (&json!("none"), &json!("none"))
    );
    assert!(v["reason"].is_null());

    // Much different at once: the groups, both orders, the in-conversation
    // set, the PCA (its arrays no longer follow the comments) and the lists.
    let mut d = fixture::document();
    fixture::move_a_base_cluster(&mut d);
    d["tids"].as_array_mut().unwrap().reverse();
    d["in-conv"].as_array_mut().unwrap().reverse();
    d["in-conv"].as_array_mut().unwrap().push(json!(700_901));
    d["consensus"]["agree"].as_array_mut().unwrap().reverse();
    let differs = line(
        &ctx(),
        Some(FIRST),
        &judge(&material(&d, with(0, |u| u.skipped = 1))),
        3,
        1,
    );
    let v = held_to_the_list(&differs);
    names_no_one(&differs);
    assert!(!differs.contains("700901"), "{differs}");
    assert_eq!(v["participants_in_one_in_conv_only"], 1);
    assert_eq!(v["verdict"], "differs");
    assert_eq!(v["participants_in_another_group"], 1);

    // Nothing to compare is null, not equal: Python has no clusters yet.
    let mut d = fixture::document();
    for key in ["id", "members", "x", "y", "count"] {
        d["base-clusters"][key] = json!([]);
    }
    (d["in-conv"], d["group-clusters"]) = (json!([]), json!([]));
    (d["repness"], d["consensus"]) = (json!(null), json!(null));
    let empty = line(&ctx(), None, &judge(&material(&d, quiet())), 3, 1);
    let v = held_to_the_list(&empty);
    assert_eq!(v["verdict"], "differs");
    for key in [
        "base_centers",
        "group_centers",
        "repness_stats",
        "consensus_stats",
    ] {
        assert!(v[format!("{key}_equal")].is_null(), "{key}: {empty}");
        assert!(v[format!("{key}_max_diff")].is_null(), "{key}: {empty}");
    }
    assert_eq!(v["groups_equal"], false);
    assert_eq!(v["pca_center_equal"], true);

    for reason in NotCompared::ALL {
        let l = line(&ctx(), None, &Err(reason), 0, 0);
        let v = held_to_the_list(&l);
        names_no_one(&l);
        assert_eq!(v["verdict"], "not_compared");
        assert_eq!(v["reason"], reason.name());
        assert!(v["chain"].is_null() && v["groups_equal"].is_null());
    }
}

#[test]
fn the_longest_possible_line_is_within_the_bound() {
    let mut j = judge(&material(&fixture::document(), quiet())).unwrap();
    for o in j.compared.outcomes.values_mut() {
        o.equal = false;
        o.max_diff = Some(-1.2345e-300);
    }
    j.reasons = Reason::ALL.map(|r| (r, BTreeSet::new())).into();
    j.unexplained = Field::ALL.into_iter().collect();
    j.compared.k_rust = Some(usize::MAX);
    j.compared.k_python = Some(usize::MAX);
    j.compared.in_another_group = usize::MAX;
    j.compared.in_another_base_cluster = usize::MAX;
    j.compared.in_one_in_conv_only = usize::MAX;
    j.updates_since_seed = i64::MIN;
    j.skipped_updates = i64::MIN;
    j.skipped_since_seed = i64::MIN;
    let wide = JobContext::for_unit_test(
        "e".repeat(64),
        JOB,
        fixture::ZID,
        MathKind::Repness,
        CHAIN,
        ChainKey::of(b"key"),
        "tick:41;capture:none".into(),
        i64::MIN,
        None,
        vec![],
    );
    let l = line(&wide, Some(FIRST), &Ok(j), u64::MAX, u64::MAX);
    assert!(l.len() <= MAX_LINE_BYTES, "{} bytes", l.len());
}

/// The log queries in the README name the line's keys, and no other.
#[test]
fn the_readmes_queries_name_the_lines_own_keys() {
    let readme = include_str!("../../../../README.md");
    let queries: Vec<&str> = readme
        .split("```")
        .filter(|block| block.contains("filter event = \"math_shadow_observation\""))
        .collect();
    assert_eq!(queries.len(), 5);
    let keys = keys();
    const WORDS: [&str; 19] = [
        "filter",
        "and",
        "stats",
        "count",
        "count_distinct",
        "sum",
        "max",
        "as",
        "by",
        "sort",
        "asc",
        "desc",
        "fields",
        "limit",
        "timestamp",
        "updates",
        "chains",
        "reached",
        "judged_updates",
    ];
    for query in queries {
        // Every other piece is inside quotes: a verdict, or the event.
        for (i, piece) in query.split('"').enumerate() {
            if i % 2 == 1 {
                assert!(piece == EVENT || VERDICTS.contains(&piece), "{piece}");
                continue;
            }
            for word in piece.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                assert!(
                    word.is_empty()
                        || word.bytes().all(|b| b.is_ascii_digit())
                        || WORDS.contains(&word)
                        || keys.contains_key(word),
                    "{word} in {query}"
                );
            }
        }
    }
}

#[test]
fn the_comparison_is_not_in_the_steps_code_identity() {
    // A comparison decides no stored byte, so changing it changes no digest:
    // the list the digest covers names neither file.
    let steps = include_str!("../steps.rs");
    let list = steps.split("const MANIFESTS").next().unwrap_or(steps);
    for file in ["observe.rs", "compare.rs"] {
        assert!(!list.contains(file), "{file}");
    }
}

/// A chain whose carried history is incomplete is read as inside its window:
/// what its past could explain is explained, the update is not judged, and
/// the line says null for the counts since the seed.
#[test]
fn an_incomplete_history_is_inside_its_window_and_its_counts_are_null() {
    let cut = ChainPast {
        history_incomplete: true,
        updates_since_seed: 3,
        recent: vec![PastUpdate::default(); 3],
        ..ChainPast::default()
    };
    let mut d = fixture::document();
    fixture::move_a_base_cluster(&mut d);
    let j = judge(&material(&d, cut.clone())).unwrap();
    assert_eq!((j.verdict(), j.is_judged()), ("differs_in_window", false));
    assert!(j.reasons.contains_key(&Reason::HistoryIncomplete));
    let l = line(&ctx(), Some(FIRST), &Ok(j), 3, 1);
    let v = held_to_the_list(&l);
    assert!(v["updates_since_seed"].is_null(), "{l}");
    assert!(v["skipped_since_seed"].is_null(), "{l}");
    assert_eq!(v["skipped_updates"], 0);
    assert_eq!(v["window_reasons"], "history_incomplete");
    assert_eq!(v["judged"], 0);
    // By the k-means chain, with nothing different: agrees, not judged.
    let j = judge(&material_with(&fixture::document(), quiet(), cut)).unwrap();
    assert_eq!((j.verdict(), j.is_judged()), ("agrees", false));
    // A whole history says its counts as before.
    let whole = judge(&material(&fixture::document(), quiet())).unwrap();
    let v = held_to_the_list(&line(&ctx(), None, &Ok(whole), 3, 1));
    assert_eq!(v["updates_since_seed"], 9);
    assert_eq!(v["skipped_since_seed"], 0);
}

/// Unknown history stays explicit past the five-update window (never silently
/// promoted to whole or given numeric lifetime counts), and a proper re-seed
/// driven by the due rule restores whole history and judged updates; also
/// confirms `not_carried` applies only to a continuation whose predecessor
/// lacks `chain_past` (a pre-admitted root starts whole, and representativeness
/// carries no history).
#[test]
fn unknown_history_stays_explicit_past_window_until_reseed_restores_it() {
    use super::carried::{self, Carried, Incomplete, Stored};
    use crate::jobs::math::{
        MathKind,
        due::{self, ChainRead, Decision, End, Start, Tail, View},
        store::{self, ChainKey, ChainState, JobContext},
    };

    let root = Uuid::from_u128(0x100);
    let cont = Uuid::from_u128(0x101);
    let new_root = Uuid::from_u128(0x200);
    let mk_ctx = |kind: MathKind, job: Uuid, r: Uuid, tick: i64| {
        JobContext::for_unit_test(
            "test".into(),
            job,
            1,
            kind,
            r,
            ChainKey::of(b"pca"),
            format!("tick:{tick};capture:{}", "e".repeat(64)),
            tick,
            (job != r).then_some(r),
            vec![],
        )
    };

    // A pre-admitted root starts whole; representativeness carries no history.
    let pre_root = store::carried_facts(
        &mk_ctx(MathKind::Pca, root, root, 1),
        None,
        json!({}),
        carried::FirstUpdate::Undeclared,
    );
    assert_eq!(pre_root.new_mark, None);
    assert!(Stored::of(&pre_root.facts).is_whole());
    let rep = store::carried_facts(
        &mk_ctx(MathKind::Repness, cont, root, 2),
        Some(&json!({})),
        json!({"ok": true}),
        carried::FirstUpdate::Undeclared,
    );
    assert_eq!(rep.new_mark, None);
    assert_eq!(rep.facts, json!({"ok": true}));

    // A continuation whose predecessor lacks `chain_past` gets `not_carried`
    // as a new mark; subsequent continuations carry it on with no new mark and
    // stay incomplete past WINDOW + 1 updates.
    let first = store::carried_facts(
        &mk_ctx(MathKind::Pca, cont, root, 2),
        Some(&json!({"comments": 10})),
        json!({"skipped_updates": 0, "in_conv": 30}),
        carried::FirstUpdate::Undeclared,
    );
    assert_eq!(first.new_mark, Some(Incomplete::NotCarried));
    let mut prev_facts = first.facts;
    for tick in 3..=10_i64 {
        let next = store::carried_facts(
            &mk_ctx(MathKind::Pca, cont, root, tick),
            Some(&prev_facts),
            json!({"skipped_updates": 0, "in_conv": 30}),
            carried::FirstUpdate::Undeclared,
        );
        assert_eq!(
            next.new_mark, None,
            "carried mark is not new at tick {tick}"
        );
        let stored = Stored::of(&next.facts);
        assert!(!stored.is_whole(), "tick {tick}");
        let past = stored.present().unwrap().past(tick);
        assert!(past.history_incomplete, "tick {tick}");
        let j = judge(&material(&fixture::document(), past)).unwrap();
        assert!(!j.is_judged(), "tick {tick}");
        assert!(
            j.reasons.contains_key(&Reason::HistoryIncomplete),
            "tick {tick}"
        );
        let v = held_to_the_list(&line(&ctx(), Some(FIRST), &Ok(j), 1, 1));
        assert!(v["updates_since_seed"].is_null(), "tick {tick}: {v}");
        assert!(v["skipped_since_seed"].is_null(), "tick {tick}: {v}");
        assert_eq!(v["judged"], 0, "tick {tick}: {v}");
        prev_facts = next.facts;
    }

    // The due rule supersedes the incomplete chain and starts a new root.
    let tail_whole = Stored::of(&prev_facts).is_whole();
    assert!(!tail_whole);
    let d = due::decide(&View {
        kind: MathKind::Pca,
        zid: 1,
        chain_key: ChainKey::of(b"pca"),
        math_tick: Some(11),
        modified: Some(11),
        chain: Some(ChainRead {
            root_job_id: root,
            state: ChainState::Active,
            refused_order_key: None,
            refused_reason: None,
            retry_ready: false,
            tail: Some(Tail {
                job_id: cont,
                tick: 10,
                capture_timeout_placeholder: false,
                state: Some("succeeded".into()),
                output_sha256: Some("ab".repeat(32)),
                whole_history: tail_whole,
            }),
        }),
        upstream_root: None,
        upstream: None,
        strays: vec![],
    });
    assert!(
        matches!(
            d,
            Decision::Act {
                ref ends,
                start: Some(Start::Root)
            } if matches!(ends.as_slice(), [End::Supersede { root_job_id, .. }] if *root_job_id == root)
        ),
        "{d:?}"
    );

    // Re-seeding at a new root restores whole history and judged updates once
    // past the five-update seed window.
    let reseed = store::carried_facts(
        &mk_ctx(MathKind::Pca, new_root, new_root, 11),
        Some(&prev_facts),
        json!({"comments": 12, "in_conv": 30}),
        carried::FirstUpdate::Undeclared,
    );
    assert_eq!(reseed.new_mark, None);
    let mut c: Carried = serde_json::from_value(reseed.facts[carried::KEY].clone()).unwrap();
    assert!(c.is_whole());
    for tick in 12..=16_i64 {
        let next = store::carried_facts(
            &mk_ctx(
                MathKind::Pca,
                Uuid::from_u128(0x200 + tick as u128),
                new_root,
                tick,
            ),
            Some(&json!({carried::KEY: serde_json::to_value(&c).unwrap()})),
            json!({"skipped_updates": 0, "in_conv": 30}),
            carried::FirstUpdate::Undeclared,
        );
        assert_eq!(next.new_mark, None);
        c = Stored::of(&next.facts).present().unwrap();
        assert!(c.is_whole());
    }
    let past = c.past(16);
    assert!(!past.history_incomplete);
    let j = judge(&material(&fixture::document(), past)).unwrap();
    assert_eq!((j.verdict(), j.is_judged()), ("agrees", true));
    let v = held_to_the_list(&line(&ctx(), Some(FIRST), &Ok(j), 1, 1));
    assert_eq!(v["updates_since_seed"], 5);
    assert_eq!(v["skipped_since_seed"], 0);
    assert_eq!(v["window_reasons"], "none");
    assert_eq!(v["judged"], 1);
}

/// A k-means chain whose PCA root's gap was not found within the read's
/// bound (`gap_not_found`) is read exactly as one seeded after a gap
/// (`alternatives_unseeded`), under its own reason: k, the groups and their
/// centres unjudged on every line, the PCA chain's reasons covering no
/// k-means field, a difference nothing explains judged, and never `agrees`.
#[test]
fn a_gap_not_found_is_read_as_a_gap_never_as_none() {
    let next = || ChainPast {
        updates_since_seed: 1,
        ..with(1, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Parted);
            u.skipped = 1;
        })
    };
    let not_found = |past: ChainPast| ChainPast {
        gap_not_found: true,
        ..past
    };
    let unseeded = |past: ChainPast| ChainPast {
        alternatives_unseeded: true,
        ..past
    };
    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        let j = judge(&material_with(&d, pca, kmeans)).unwrap();
        (j.verdict(), j.is_judged(), j.reasons)
    };
    let same: fn(&mut Value) = |_| {};
    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    let base_centre: fn(&mut Value) = |d| d["base-clusters"]["x"][0] = json!(99.0);
    for change in [same, center, groups, base_centre] {
        let (gap_word, gap_judged, gap_reasons) = verdict(change, next(), unseeded(next()));
        let (word, judged, reasons) = verdict(change, next(), not_found(next()));
        assert_eq!((word, judged), (gap_word, gap_judged));
        assert_eq!(
            reasons[&Reason::GapNotFound],
            gap_reasons[&Reason::AlternativesUnseeded]
        );
        assert!(!reasons.contains_key(&Reason::AlternativesUnseeded));
        assert_ne!(word, "agrees");
    }
    assert_eq!(
        reasons(&next(), &not_found(next()))[&Reason::GapNotFound],
        BTreeSet::from([Field::K, Field::Groups, Field::GroupCenters])
    );
    let older_seed = with(3, |u| u.root = true);
    assert_eq!(
        reasons(&older_seed, &not_found(next()))[&Reason::Seeded],
        BTreeSet::from([Field::PcaComps])
    );
    let (word, judged, _) = verdict(same, next(), not_found(next()));
    assert_eq!((word, judged), ("agrees_in_part", true));
}

/// A result of other code, or one carrying the fact `other_code`, makes
/// the line hold the reason `other_code`: k, the groups and their centres
/// unjudged, read as after a gap, never `agrees`; the PCA judged. A result
/// of this build's own code with no such fact holds nothing new.
#[test]
fn a_chain_other_code_wrote_to_leaves_k_unjudged_and_this_builds_own_does_not() {
    let mut own = row(vec![]);
    own.code_digest = crate::jobs::math::steps::code_digest().into();
    assert!(!chain_past(&own, own.order_key).other_code);
    let mut other = own.clone();
    other.code_digest = "0".repeat(64);
    assert!(chain_past(&other, other.order_key).other_code);
    let mut marked = own.clone();
    marked.facts[OTHER_CODE] = json!(true);
    assert!(chain_past(&marked, marked.order_key).other_code);

    let next = || ChainPast {
        updates_since_seed: 1,
        ..with(1, |u| {
            u.root = true;
            u.reseed = Some(Reseed::Parted);
            u.skipped = 1;
        })
    };
    let other = |past: ChainPast| ChainPast {
        other_code: true,
        ..past
    };
    let verdict = |change: fn(&mut Value), pca: ChainPast, kmeans: ChainPast| {
        let mut d = fixture::document();
        change(&mut d);
        let j = judge(&material_with(&d, pca, kmeans)).unwrap();
        (j.verdict(), j.is_judged(), j.reasons)
    };
    let same: fn(&mut Value) = |_| {};
    let center: fn(&mut Value) = |d| d["pca"]["center"][0] = json!(0.9);
    let groups: fn(&mut Value) = fixture::move_a_base_cluster;
    for (pca, kmeans) in [(other(next()), next()), (next(), other(next()))] {
        let (word, judged, reasons) = verdict(same, pca.clone(), kmeans.clone());
        assert_eq!((word, judged), ("agrees_in_part", true));
        assert_eq!(
            reasons[&Reason::OtherCode],
            BTreeSet::from([Field::K, Field::Groups, Field::GroupCenters])
        );
        let (word, judged, _) = verdict(center, pca.clone(), kmeans.clone());
        assert_eq!((word, judged), ("differs", true));
        let (word, _, _) = verdict(groups, pca, kmeans);
        assert_ne!(word, "agrees");
    }
    let (word, judged, reasons) = verdict(same, next(), next());
    assert!(!reasons.contains_key(&Reason::OtherCode));
    assert_eq!((word, judged), ("agrees", true));
}
