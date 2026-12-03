#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::math::compare::tests as fixture;
use polis_pca_kmeans::state::{write_kmeans, write_pca, write_repness};
use std::collections::BTreeMap;

const JOB: Uuid = Uuid::from_u128(0x1111_1111_1111_1111_1111_1111_1111_1111);
const CHAIN: Uuid = Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);

fn ctx() -> JobContext {
    JobContext {
        env: "test".into(),
        job_id: JOB,
        zid: fixture::ZID,
        kind: MathKind::Repness,
        root_job_id: CHAIN,
        chain_key: ChainKey::of(b"key"),
        source_id: "tick:41;capture:none".into(),
        order_key: 41,
        previous_job_id: None,
        manifest: vec![],
    }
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

/// A chain whose last updates show nothing: no seed in the window.
fn quiet() -> ChainPast {
    ChainPast {
        updates_since_seed: 9,
        recent: vec![PastUpdate::default(); WINDOW + 1],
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
        kmeans_past: quiet(),
    }
}

#[test]
fn the_reasons_are_the_facts_of_the_last_five_updates_of_the_chains() {
    let of = |pca: &ChainPast, kmeans: &ChainPast| -> Vec<&'static str> {
        reasons(pca, kmeans).iter().map(|r| r.name()).collect()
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
    assert_eq!(inside.reasons, BTreeSet::from([Reason::Seeded]));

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
        ("chain", Kind::Uuid),
        ("math_tick", Kind::Int),
        ("code", Kind::Hex12),
        ("verdict", Kind::OneOf(&VERDICTS)),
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
        &judge(&material(&fixture::document(), quiet())),
        3,
        1,
    );
    let v = held_to_the_list(&agrees);
    names_no_one(&agrees);
    assert_eq!(v["verdict"], "agrees");
    assert_eq!(v["event"], "math_shadow_observation");
    assert_eq!(v["chain"], CHAIN.to_string());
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

    for reason in NotCompared::ALL {
        let l = line(&ctx(), &Err(reason), 0, 0);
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
    j.reasons = Reason::ALL.into_iter().collect();
    j.unexplained = Field::ALL.into_iter().collect();
    j.compared.k_rust = Some(usize::MAX);
    j.compared.k_python = Some(usize::MAX);
    j.compared.in_another_group = usize::MAX;
    j.compared.in_another_base_cluster = usize::MAX;
    j.compared.in_one_in_conv_only = usize::MAX;
    j.updates_since_seed = i64::MIN;
    j.skipped_updates = i64::MIN;
    j.skipped_since_seed = i64::MIN;
    let mut wide = ctx();
    wide.env = "e".repeat(64);
    wide.order_key = i64::MIN;
    let l = line(&wide, &Ok(j), u64::MAX, u64::MAX);
    assert!(l.len() <= MAX_LINE_BYTES, "{} bytes", l.len());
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
