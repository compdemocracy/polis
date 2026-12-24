//! Each rule on hand-made pairs: what it accepts, what it reports, and how
//! the table chooses the rule for a part.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_math_parity::compare::{DiffKind, LeafType, compare, compare_updates, float};
use polis_math_parity::rule::{RelativeTo, Rule, RuleTable, Tolerance};
use serde_json::{Value, json};

fn exact() -> RuleTable {
    RuleTable::new("made-up", Rule::Exact).unwrap()
}

fn only(rule: Rule) -> RuleTable {
    RuleTable::new("made-up", rule).unwrap()
}

fn kinds(table: &RuleTable, rust: &Value, python: &Value) -> Vec<DiffKind> {
    compare(table, rust, python)
        .differences
        .into_iter()
        .map(|d| d.kind)
        .collect()
}

const ABS: Tolerance = Tolerance {
    abs: 1e-6,
    rel: 0.0,
    relative_to: RelativeTo::Python,
};

#[test]
fn exact_accepts_the_same_value_whatever_the_order_of_its_keys() {
    let rust: Value =
        serde_json::from_str(r#"{"b": [1, 2.5, "x"], "a": {"d": null, "c": true}}"#).unwrap();
    let python: Value =
        serde_json::from_str(r#"{"a": {"c": true, "d": null}, "b": [1, 2.5, "x"]}"#).unwrap();
    let report = compare(&exact(), &rust, &python);
    assert!(report.agrees(), "{:?}", report.differences);
}

#[test]
fn exact_tells_a_whole_number_from_a_decimal() {
    let rust: Value = serde_json::from_str("3").unwrap();
    let python: Value = serde_json::from_str("3.0").unwrap();
    assert_eq!(
        kinds(&exact(), &rust, &python),
        vec![DiffKind::Type {
            rust: LeafType::Integer,
            python: LeafType::Decimal
        }]
    );
    // The same under a float rule: the leaf's type is part of what is served.
    assert_eq!(kinds(&only(Rule::Float(ABS)), &rust, &python).len(), 1);
    // And under the leaf type rule, which compares nothing else.
    assert_eq!(kinds(&only(Rule::SameLeafType), &rust, &python).len(), 1);
}

#[test]
fn negative_zero_against_zero() {
    let rust = float(-0.0);
    let python = float(0.0);
    assert_eq!(rust.to_string(), "-0.0");
    // Exact compares decimals by their bits.
    assert_eq!(kinds(&exact(), &rust, &python), vec![DiffKind::Value]);
    // A float rule finds no difference, and counts the differing bits.
    let report = compare(&only(Rule::Float(ABS)), &rust, &python);
    assert!(report.agrees());
    let stat = &report.floats[""];
    assert_eq!((stat.values, stat.bits_differ, stat.max_abs), (1, 1, 0.0));
    // Through text and back, the sign of zero survives.
    let read: Value = serde_json::from_str(&rust.to_string()).unwrap();
    assert_eq!(kinds(&exact(), &read, &rust), vec![]);
}

#[test]
fn a_float_just_inside_and_just_outside_its_tolerance() {
    let table = only(Rule::Float(ABS));
    let python = float(1.0);
    assert!(compare(&table, &float(1.0 + 0.9e-6), &python).agrees());
    assert!(compare(&table, &float(1.0 - 0.9e-6), &python).agrees());
    let out = kinds(&table, &float(1.0 + 1.1e-6), &python);
    assert!(
        matches!(out.as_slice(), [DiffKind::OverTolerance { difference, allowed }]
            if *difference > 1e-6 && *allowed == 1e-6),
        "{out:?}"
    );
    // The relative part: 1e-4 of the larger magnitude, or of Python's.
    let larger = Tolerance {
        abs: 0.0,
        rel: 1e-4,
        relative_to: RelativeTo::Larger,
    };
    let python_scale = Tolerance {
        relative_to: RelativeTo::Python,
        ..larger
    };
    let (r, p) = (1000.0 + 0.10001, 1000.0);
    assert!(compare(&only(Rule::Float(larger)), &float(r), &float(p)).agrees());
    assert!(!compare(&only(Rule::Float(python_scale)), &float(r), &float(p)).agrees());
    // The report keeps the largest difference and where it was.
    let rust = json!([1.0, 2.0 + 0.5e-6, 3.0]);
    let python = json!([1.0, 2.0, 3.0 + 0.25e-6]);
    let report = compare(&table, &rust, &python);
    assert!(report.agrees());
    let stat = &report.floats[""];
    assert_eq!(stat.values, 3);
    assert_eq!(stat.bits_differ, 2);
    assert_eq!(stat.max_abs_at.as_ref().unwrap().path, "/1");
}

#[test]
fn nan_is_never_within_and_never_passes_a_finite_rule() {
    let nan = float(f64::NAN);
    assert_eq!(nan, json!("NaN"));
    assert_eq!(float(f64::INFINITY), json!("Infinity"));
    assert_eq!(float(f64::NEG_INFINITY), json!("-Infinity"));
    let table = only(Rule::Float(ABS));
    assert_eq!(kinds(&table, &nan, &nan), vec![DiffKind::NonFinite]);
    assert_eq!(kinds(&table, &nan, &float(1.0)), vec![DiffKind::NonFinite]);
    assert_eq!(kinds(&table, &float(1.0), &nan), vec![DiffKind::NonFinite]);
    let finite = only(Rule::NoNonFinite);
    assert_eq!(
        kinds(
            &finite,
            &json!({"a": [1.5, "Infinity"]}),
            &json!({"a": [2.5, 3.5]})
        ),
        vec![DiffKind::NonFinite]
    );
    // Values are not compared by the finite rule; structure is.
    assert!(compare(&finite, &json!([1.5, 2]), &json!([9.5, 7])).agrees());
    assert_eq!(
        kinds(&finite, &json!([1.5]), &json!([1.5, 2.5])),
        vec![DiffKind::Length { rust: 1, python: 2 }]
    );
    // The tolerance itself says no for NaN.
    assert!(!ABS.within(f64::NAN, f64::NAN));
}

#[test]
fn same_leaf_type_compares_types_and_structure_only() {
    let table = only(Rule::SameLeafType);
    assert!(
        compare(
            &table,
            &json!({"a": 1, "b": [0.5, "x"]}),
            &json!({"a": 7, "b": [9.5, "y"]})
        )
        .agrees()
    );
    assert_eq!(
        kinds(&table, &json!({"a": 1}), &json!({"a": 1, "b": 2})),
        vec![DiffKind::MissingInRust]
    );
    assert_eq!(
        kinds(&table, &json!({"a": null}), &json!({"a": 0})),
        vec![DiffKind::Type {
            rust: LeafType::Null,
            python: LeafType::Integer
        }]
    );
}

#[test]
fn exact_reports_missing_keys_lengths_and_values_by_path() {
    let report = compare(
        &exact(),
        &json!({"a": [1, 2], "r": 1, "s": "x"}),
        &json!({"a": [1, 3, 4], "p": 1, "s": "x"}),
    );
    let got: Vec<(String, DiffKind)> = report
        .differences
        .iter()
        .map(|d| (d.path.clone(), d.kind.clone()))
        .collect();
    assert_eq!(
        got,
        vec![
            ("/a".to_owned(), DiffKind::Length { rust: 2, python: 3 }),
            ("/a/1".to_owned(), DiffKind::Value),
            ("/p".to_owned(), DiffKind::MissingInRust),
            ("/r".to_owned(), DiffKind::MissingInPython),
        ]
    );
}

#[test]
fn a_set_of_sets_in_any_order_and_the_empty_set() {
    let table = only(Rule::SetOfSets { members: None });
    // Equal members in another order, sets in another order.
    assert!(compare(&table, &json!([[3], [2, 1]]), &json!([[1, 2], [3]])).agrees());
    // The empty set is a set.
    assert!(compare(&table, &json!([[], [1]]), &json!([[1], []])).agrees());
    assert!(compare(&table, &json!([]), &json!([])).agrees());
    assert_eq!(
        kinds(&table, &json!([]), &json!([[]])),
        vec![DiffKind::SetOnlyInPython]
    );
    assert_eq!(
        kinds(&table, &json!([[]]), &json!([])),
        vec![DiffKind::SetOnlyInRust]
    );
    // A member moved from one set to another is two differences each way.
    assert_eq!(
        kinds(&table, &json!([[1, 2], [3]]), &json!([[1], [2, 3]])),
        vec![
            DiffKind::SetOnlyInRust,
            DiffKind::SetOnlyInRust,
            DiffKind::SetOnlyInPython,
            DiffKind::SetOnlyInPython
        ]
    );
    // A duplicated set counts twice.
    assert_eq!(
        kinds(&table, &json!([[1], [1]]), &json!([[1]])),
        vec![DiffKind::SetOnlyInRust]
    );
    // Not an array of arrays.
    assert!(matches!(
        kinds(&table, &json!([1]), &json!([[1]])).as_slice(),
        [DiffKind::Shape { .. }]
    ));
}

#[test]
fn a_set_of_sets_under_a_key_ignores_ids() {
    let table = RuleTable::new("made-up", Rule::Exact)
        .unwrap()
        .with(
            "/groups",
            Rule::SetOfSets {
                members: Some("members".to_owned()),
            },
        )
        .unwrap();
    let rust = json!({"groups": [{"id": 7, "members": [4, 5]}, {"id": 8, "members": [1]}]});
    let python = json!({"groups": [{"id": 0, "members": [1]}, {"id": 1, "members": [5, 4]}]});
    assert!(compare(&table, &rust, &python).agrees());
    let python = json!({"groups": [{"id": 0, "members": [1]}, {"id": 1, "member": [5, 4]}]});
    assert!(matches!(
        kinds(&table, &rust, &python).as_slice(),
        [DiffKind::Shape { .. }]
    ));
}

#[test]
fn a_tie_aware_order_names_reordered_equal_keys_and_refuses_the_rest() {
    let table = only(Rule::TieAwareOrder {
        key: "/rank".to_owned(),
    });
    let python = json!([
        {"tid": 1, "rank": 0.5},
        {"tid": 2, "rank": 0.5},
        {"tid": 3, "rank": 0.25}
    ]);
    // Equal keys in a different order: a tie, named, not a difference.
    let swapped = json!([
        {"tid": 2, "rank": 0.5},
        {"tid": 1, "rank": 0.5},
        {"tid": 3, "rank": 0.25}
    ]);
    let report = compare(&table, &swapped, &python);
    assert!(report.agrees(), "{:?}", report.differences);
    assert_eq!(report.ties.len(), 1);
    assert_eq!((report.ties[0].from, report.ties[0].to), (0, 2));
    assert_eq!(report.ties[0].key, json!(0.5));
    // The same order: nothing to name.
    assert!(compare(&table, &python, &python).ties.is_empty());
    // Across runs: a difference.
    let across = json!([
        {"tid": 1, "rank": 0.5},
        {"tid": 3, "rank": 0.25},
        {"tid": 2, "rank": 0.5}
    ]);
    assert_eq!(
        kinds(&table, &across, &python),
        vec![
            DiffKind::RunDiffers { from: 0, to: 2 },
            DiffKind::RunDiffers { from: 2, to: 3 }
        ]
    );
    // Another element inside a run: a difference.
    let other = json!([
        {"tid": 4, "rank": 0.5},
        {"tid": 1, "rank": 0.5},
        {"tid": 3, "rank": 0.25}
    ]);
    assert_eq!(
        kinds(&table, &other, &python),
        vec![DiffKind::RunDiffers { from: 0, to: 2 }]
    );
    // Elements are matched exactly: a whole number for a decimal is not the same element.
    let typed =
        json!([{"tid": 2, "rank": 0.5}, {"tid": 1, "rank": 0.5}, {"tid": 3.0, "rank": 0.25}]);
    assert_eq!(
        kinds(&table, &typed, &python),
        vec![DiffKind::RunDiffers { from: 2, to: 3 }]
    );
    // The key is the element itself when the key is "".
    let plain = only(Rule::TieAwareOrder { key: String::new() });
    assert!(compare(&plain, &json!([2, 1]), &json!([2, 1])).agrees());
    assert_eq!(kinds(&plain, &json!([1, 2]), &json!([2, 1])).len(), 2);
    // Different lengths.
    assert_eq!(
        kinds(&plain, &json!([1]), &json!([2, 1])),
        vec![DiffKind::Length { rust: 1, python: 2 }]
    );
}

#[test]
fn the_most_specific_entry_judges_a_part_and_its_children_inherit_it() {
    let loose = Tolerance {
        abs: 0.5,
        rel: 0.0,
        relative_to: RelativeTo::Python,
    };
    let table = RuleTable::new("made-up", Rule::Exact)
        .unwrap()
        .with("/xs/*", Rule::Float(ABS))
        .unwrap()
        .with("/xs/1", Rule::Float(loose))
        .unwrap()
        .with("/nested", Rule::Float(loose))
        .unwrap();
    let rust = json!({"xs": [1.0, 1.25, 3.0], "nested": {"a": [1.25]}, "n": 1});
    let python = json!({"xs": [1.0, 1.0, 3.0], "nested": {"a": [1.0]}, "n": 1});
    let report = compare(&table, &rust, &python);
    assert!(report.agrees(), "{:?}", report.differences);
    assert_eq!(report.floats["/xs/1"].max_abs, 0.25);
    assert_eq!(report.floats["/xs/*"].values, 2);
    assert_eq!(report.floats["/nested"].values, 1);
    // A part no entry names is judged by the default.
    let report = compare(
        &table,
        &json!({"xs": [], "nested": {}, "n": 1.0}),
        &json!({"xs": [], "nested": {}, "n": 1}),
    );
    assert_eq!(report.differences.len(), 1);
    // Two entries for one path are refused.
    assert!(table.clone().with("/xs/*", Rule::Exact).is_err());
    // A path that is not a pointer, a negative tolerance and an output name
    // that is not a name are refused.
    assert!(
        RuleTable::new("made-up", Rule::Exact)
            .unwrap()
            .with("xs", Rule::Exact)
            .is_err()
    );
    let negative = Tolerance { abs: -1e-6, ..ABS };
    assert!(RuleTable::new("made-up", Rule::Float(negative)).is_err());
    assert!(RuleTable::new("Made Up", Rule::Exact).is_err());
}

#[test]
fn a_rule_table_reads_back_what_it_writes() {
    let table = RuleTable::new("made-up", Rule::Exact)
        .unwrap()
        .with("/proj/*/*", Rule::Float(Tolerance::REPLAY))
        .unwrap()
        .with(
            "/groups",
            Rule::SetOfSets {
                members: Some("members".to_owned()),
            },
        )
        .unwrap()
        .with(
            "/consensus",
            Rule::TieAwareOrder {
                key: "/rank".to_owned(),
            },
        )
        .unwrap()
        .with("/doc", Rule::SameLeafType)
        .unwrap()
        .with("/doc~1x", Rule::NoNonFinite)
        .unwrap();
    let text = table.to_json().unwrap();
    assert_eq!(RuleTable::from_json(text.as_bytes()).unwrap(), table);
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["format"], "polis-parity-rules/1");
    assert_eq!(
        written["rules"][0],
        json!({"path": "/proj/*/*", "rule": "float", "abs": 1e-6, "rel": 1e-4, "relative_to": "larger"})
    );
    // "~1" is a "/" inside a key.
    let report = compare(
        &table,
        &json!({"doc/x": ["Infinity"]}),
        &json!({"doc/x": [1.5]}),
    );
    assert_eq!(report.differences[0].path, "/doc~1x/0");
    assert_eq!(report.differences[0].kind, DiffKind::NonFinite);
}

#[test]
fn an_update_on_one_side_only_is_a_difference() {
    let report = compare_updates(&exact(), &[json!(1), json!(2)], &[json!(1)]);
    assert_eq!(report.updates, 2);
    assert_eq!(report.differences.len(), 1);
    assert_eq!(report.differences[0].update, 1);
    assert_eq!(report.differences[0].kind, DiffKind::UpdateMissingInPython);
    let report = compare_updates(&exact(), &[json!(1)], &[json!(1), json!(3)]);
    assert_eq!(report.differences[0].kind, DiffKind::UpdateMissingInRust);
    // A report is JSON, for a run folder.
    let text = serde_json::to_string(&report).unwrap();
    assert!(
        text.contains("\"kind\":\"update_missing_in_rust\""),
        "{text}"
    );
}

#[test]
fn a_container_opposite_a_scalar_is_a_type_difference_under_every_rule() {
    // The finite rule judges no leaf type, so a container opposite a scalar
    // must be refused before any leaf policy: under it {"x":["NaN"]} and
    // {"x":0} once agreed.
    let rules = [
        Rule::Exact,
        Rule::Float(ABS),
        Rule::SameLeafType,
        Rule::NoNonFinite,
    ];
    for rule in rules {
        let table = only(rule.clone());
        let report = compare(&table, &json!({"x": ["NaN"]}), &json!({"x": 0}));
        let got: Vec<(String, DiffKind)> = report
            .differences
            .iter()
            .map(|d| (d.path.clone(), d.kind.clone()))
            .collect();
        assert_eq!(
            got,
            vec![(
                "/x".to_owned(),
                DiffKind::Type {
                    rust: LeafType::Array,
                    python: LeafType::Integer
                }
            )],
            "{rule:?}"
        );
        assert_eq!(
            kinds(&table, &json!({"x": 0}), &json!({"x": {"y": 1}})),
            vec![DiffKind::Type {
                rust: LeafType::Integer,
                python: LeafType::Object
            }],
            "{rule:?}"
        );
        assert_eq!(
            kinds(&table, &json!([{}]), &json!([[]])),
            vec![DiffKind::Type {
                rust: LeafType::Object,
                python: LeafType::Array
            }],
            "{rule:?}"
        );
    }
}

#[test]
fn integer_tie_keys_are_compared_exactly() {
    // 9007199254740992 and 9007199254740993 are one binary64 number; as
    // keys they are two, so swapping them is a difference, not a tie.
    let plain = only(Rule::TieAwareOrder { key: String::new() });
    let python: Value = serde_json::from_str("[9007199254740992, 9007199254740993]").unwrap();
    let rust: Value = serde_json::from_str("[9007199254740993, 9007199254740992]").unwrap();
    let report = compare(&plain, &rust, &python);
    assert!(report.ties.is_empty(), "{:?}", report.ties);
    assert_eq!(
        kinds(&plain, &rust, &python),
        vec![
            DiffKind::RunDiffers { from: 0, to: 1 },
            DiffKind::RunDiffers { from: 1, to: 2 }
        ]
    );
    // Under a key pointer too.
    let table = only(Rule::TieAwareOrder {
        key: "/rank".to_owned(),
    });
    let python: Value = serde_json::from_str(
        r#"[{"tid": 1, "rank": 9007199254740993}, {"tid": 2, "rank": 9007199254740992}]"#,
    )
    .unwrap();
    let rust: Value = serde_json::from_str(
        r#"[{"tid": 2, "rank": 9007199254740992}, {"tid": 1, "rank": 9007199254740993}]"#,
    )
    .unwrap();
    assert_eq!(kinds(&table, &rust, &python).len(), 2);
    // Equal large integers are still a tie, and named with their exact key.
    let python: Value = serde_json::from_str(
        r#"[{"tid": 1, "rank": 9007199254740993}, {"tid": 2, "rank": 9007199254740993}]"#,
    )
    .unwrap();
    let rust: Value = serde_json::from_str(
        r#"[{"tid": 2, "rank": 9007199254740993}, {"tid": 1, "rank": 9007199254740993}]"#,
    )
    .unwrap();
    let report = compare(&table, &rust, &python);
    assert!(report.agrees(), "{:?}", report.differences);
    assert_eq!(report.ties.len(), 1);
    assert_eq!(report.ties[0].key.to_string(), "9007199254740993");
    // An integer key never equals a decimal key.
    let python = json!([{"tid": 1, "rank": 1}, {"tid": 2, "rank": 1.0}]);
    let rust = json!([{"tid": 2, "rank": 1.0}, {"tid": 1, "rank": 1}]);
    assert_eq!(kinds(&table, &rust, &python).len(), 2);
}

#[test]
fn the_tolerance_refuses_a_value_that_is_not_finite() {
    // Under the larger magnitude an infinity once made the allowance
    // infinite, so infinity was within of any finite number.
    for t in [
        Tolerance::REPLAY,
        Tolerance::GEOMETRY,
        Tolerance::COUNTED,
        ABS,
    ] {
        for bad in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert!(!t.within(bad, 1.0), "{t:?} {bad}");
            assert!(!t.within(1.0, bad), "{t:?} {bad}");
            assert!(!t.within(bad, bad), "{t:?} {bad}");
        }
        assert!(t.within(1.0, 1.0), "{t:?}");
    }
}
