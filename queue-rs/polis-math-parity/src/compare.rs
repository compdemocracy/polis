//! The one comparer: two JSON values (Rust's and the recording's) and a
//! rule table in; a report out. The report lists every discrete difference
//! with its update and path, the largest float difference of every field,
//! and every tie it named. It never loosens a rule: a difference is a
//! difference, and a tie is named beside the differences, never instead of
//! one.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Number, Value};

use crate::rule::{Governing, PathSegment, Rule, RuleTable, Tolerance, pointer};

/// How a float that is not finite is written in a recording or a Rust
/// result (JSON has no number for it): NaN, positive and negative infinity.
pub const NON_FINITE: [&str; 3] = ["NaN", "Infinity", "-Infinity"];

/// A float as this crate's formats write it: a JSON number, or one of
/// [`NON_FINITE`].
pub fn float(x: f64) -> Value {
    match Number::from_f64(x) {
        Some(n) => Value::Number(n),
        None if x.is_nan() => Value::String(NON_FINITE[0].to_owned()),
        None if x > 0.0 => Value::String(NON_FINITE[1].to_owned()),
        None => Value::String(NON_FINITE[2].to_owned()),
    }
}

fn is_non_finite(v: &Value) -> bool {
    matches!(v, Value::String(s) if NON_FINITE.contains(&s.as_str()))
}

/// The type of a JSON value, as the rules see it: an integer (`3`) and a
/// decimal (`3.0`) are different types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LeafType {
    Null,
    Bool,
    Integer,
    Decimal,
    String,
    Array,
    Object,
}

pub fn leaf_type(v: &Value) -> LeafType {
    match v {
        Value::Null => LeafType::Null,
        Value::Bool(_) => LeafType::Bool,
        Value::Number(n) if n.is_f64() => LeafType::Decimal,
        Value::Number(_) => LeafType::Integer,
        Value::String(_) => LeafType::String,
        Value::Array(_) => LeafType::Array,
        Value::Object(_) => LeafType::Object,
    }
}

/// What kind of difference.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DiffKind {
    /// Same type, different value.
    Value,
    /// Different types (`3` against `3.0`, a number against a string).
    Type { rust: LeafType, python: LeafType },
    /// A key Python has and Rust does not.
    MissingInRust,
    /// A key Rust has and Python does not.
    MissingInPython,
    /// Arrays of different lengths.
    Length { rust: usize, python: usize },
    /// A non-finite float where a rule refuses one (on either side).
    NonFinite,
    /// Two numbers further apart than the tolerance allows.
    OverTolerance { difference: f64, allowed: f64 },
    /// A value not of the shape its rule needs (a set of sets that is not an
    /// array of arrays, an element without its key).
    Shape { detail: String },
    /// A set (of a set of sets) that only Rust has.
    SetOnlyInRust,
    /// A set (of a set of sets) that only Python has.
    SetOnlyInPython,
    /// A run of equal key whose elements are not the same on both sides.
    RunDiffers { from: usize, to: usize },
    /// An update Python recorded that Rust did not give.
    UpdateMissingInRust,
    /// An update Rust gave that Python did not record.
    UpdateMissingInPython,
}

/// One difference: the update (0-based), the path in the output, what kind,
/// and short excerpts of both sides.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Diff {
    pub update: usize,
    pub path: String,
    #[serde(flatten)]
    pub kind: DiffKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rust: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub python: Option<String>,
}

/// Where a value is: its update and path.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Place {
    pub update: usize,
    pub path: String,
}

/// The floats one field compared: how many, how many differ in any bit,
/// the largest absolute and relative differences and where the largest
/// absolute one is, and how many were over the tolerance.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FloatStat {
    pub values: u64,
    pub bits_differ: u64,
    pub max_abs: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_abs_at: Option<Place>,
    pub max_rel: f64,
    pub over: u64,
}

/// A run of exactly equal key that the two sides order differently. Not a
/// difference; named so that it is seen.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tie {
    pub update: usize,
    pub path: String,
    pub key: Value,
    pub from: usize,
    pub to: usize,
}

/// What the comparer found.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    pub output: String,
    pub updates: usize,
    pub differences: Vec<Diff>,
    /// By field: the path of the rule table entry that judged the floats
    /// (`""` for the table's default).
    pub floats: BTreeMap<String, FloatStat>,
    pub ties: Vec<Tie>,
}

impl Report {
    /// The verdict: no difference at all.
    pub fn agrees(&self) -> bool {
        self.differences.is_empty()
    }
}

/// One update: Rust's value against Python's, numbered update 0.
pub fn compare(table: &RuleTable, rust: &Value, python: &Value) -> Report {
    compare_updates(
        table,
        std::slice::from_ref(rust),
        std::slice::from_ref(python),
    )
}

/// Every update of one case, in order. An update on one side only is a
/// difference.
pub fn compare_updates(table: &RuleTable, rust: &[Value], python: &[Value]) -> Report {
    let mut walk = Walk {
        table,
        update: 0,
        report: Report {
            output: table.output().to_string(),
            updates: rust.len().max(python.len()),
            differences: Vec::new(),
            floats: BTreeMap::new(),
            ties: Vec::new(),
        },
    };
    for update in 0..rust.len().max(python.len()) {
        walk.update = update;
        match (rust.get(update), python.get(update)) {
            (Some(r), Some(p)) => walk.node(&mut Vec::new(), r, p, table.top()),
            (None, Some(p)) => walk.diff(&[], DiffKind::UpdateMissingInRust, None, Some(p)),
            (Some(r), None) => walk.diff(&[], DiffKind::UpdateMissingInPython, Some(r), None),
            (None, None) => {}
        }
    }
    walk.report
}

const EXCERPT: usize = 200;

fn excerpt(v: &Value) -> String {
    let text = v.to_string();
    if text.len() <= EXCERPT {
        return text;
    }
    let mut end = EXCERPT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &text[..end])
}

/// A value's text with every object's keys sorted, so two values are the
/// same exactly when their texts are.
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                if let Some(item) = map.get(*k) {
                    write_canonical(item, out);
                }
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

struct Walk<'t> {
    table: &'t RuleTable,
    update: usize,
    report: Report,
}

/// How the leaves under a structural rule are judged.
#[derive(Clone, Copy)]
enum Leaves<'r> {
    Exact,
    Float(&'r Tolerance),
    TypeOnly,
    FiniteOnly,
}

impl<'t> Walk<'t> {
    fn diff(
        &mut self,
        path: &[PathSegment],
        kind: DiffKind,
        rust: Option<&Value>,
        python: Option<&Value>,
    ) {
        self.report.differences.push(Diff {
            update: self.update,
            path: pointer(path),
            kind,
            rust: rust.map(excerpt),
            python: python.map(excerpt),
        });
    }

    fn node(
        &mut self,
        path: &mut Vec<PathSegment>,
        rust: &Value,
        python: &Value,
        inherited: Governing<'t>,
    ) {
        let gov = if path.is_empty() {
            inherited
        } else {
            self.table.entry_for(path).unwrap_or(inherited)
        };
        match gov.rule {
            Rule::Exact => self.structure(path, rust, python, gov, Leaves::Exact),
            Rule::Float(t) => self.structure(path, rust, python, gov, Leaves::Float(t)),
            Rule::SameLeafType => self.structure(path, rust, python, gov, Leaves::TypeOnly),
            Rule::NoNonFinite => self.structure(path, rust, python, gov, Leaves::FiniteOnly),
            Rule::SetOfSets { members } => self.set_of_sets(path, rust, python, members.as_deref()),
            Rule::TieAwareOrder { key } => self.tie_aware(path, rust, python, key),
        }
    }

    fn structure(
        &mut self,
        path: &mut Vec<PathSegment>,
        rust: &Value,
        python: &Value,
        gov: Governing<'t>,
        leaves: Leaves<'_>,
    ) {
        match (rust, python) {
            (Value::Object(r), Value::Object(p)) => {
                let mut keys: Vec<&String> = r.keys().chain(p.keys()).collect();
                keys.sort();
                keys.dedup();
                for k in keys {
                    path.push(PathSegment::Key(k.clone()));
                    match (r.get(k), p.get(k)) {
                        (Some(rv), Some(pv)) => self.node(path, rv, pv, gov),
                        (None, Some(pv)) => {
                            self.diff(path, DiffKind::MissingInRust, None, Some(pv))
                        }
                        (Some(rv), None) => {
                            self.diff(path, DiffKind::MissingInPython, Some(rv), None)
                        }
                        (None, None) => {}
                    }
                    path.pop();
                }
            }
            (Value::Array(r), Value::Array(p)) => {
                if r.len() != p.len() {
                    self.diff(
                        path,
                        DiffKind::Length {
                            rust: r.len(),
                            python: p.len(),
                        },
                        Some(rust),
                        Some(python),
                    );
                }
                for (i, (rv, pv)) in r.iter().zip(p).enumerate() {
                    path.push(PathSegment::Index(i));
                    self.node(path, rv, pv, gov);
                    path.pop();
                }
            }
            _ => {
                // A container opposite anything of another kind is a
                // different structure under every rule; no leaf policy (the
                // finite rule skips leaf types) may judge it.
                let (rt, pt) = (leaf_type(rust), leaf_type(python));
                let container = |t: LeafType| matches!(t, LeafType::Array | LeafType::Object);
                if rt != pt && (container(rt) || container(pt)) {
                    self.diff(
                        path,
                        DiffKind::Type {
                            rust: rt,
                            python: pt,
                        },
                        Some(rust),
                        Some(python),
                    );
                } else {
                    self.leaf(path, rust, python, gov.field, leaves);
                }
            }
        }
    }

    fn leaf(
        &mut self,
        path: &[PathSegment],
        rust: &Value,
        python: &Value,
        field: &str,
        leaves: Leaves<'_>,
    ) {
        let refuses_non_finite = matches!(leaves, Leaves::Float(_) | Leaves::FiniteOnly);
        if refuses_non_finite && (is_non_finite(rust) || is_non_finite(python)) {
            self.diff(path, DiffKind::NonFinite, Some(rust), Some(python));
            return;
        }
        let (rt, pt) = (leaf_type(rust), leaf_type(python));
        if rt != pt && !matches!(leaves, Leaves::FiniteOnly) {
            self.diff(
                path,
                DiffKind::Type {
                    rust: rt,
                    python: pt,
                },
                Some(rust),
                Some(python),
            );
            return;
        }
        match leaves {
            Leaves::TypeOnly | Leaves::FiniteOnly => {}
            Leaves::Exact => {
                if !exactly_equal(rust, python) {
                    self.diff(path, DiffKind::Value, Some(rust), Some(python));
                }
            }
            Leaves::Float(t) => match (rust.as_f64(), python.as_f64()) {
                (Some(r), Some(p)) => self.float(path, r, p, field, t),
                _ => {
                    if !exactly_equal(rust, python) {
                        self.diff(path, DiffKind::Value, Some(rust), Some(python));
                    }
                }
            },
        }
    }

    fn float(&mut self, path: &[PathSegment], r: f64, p: f64, field: &str, t: &Tolerance) {
        let difference = (r - p).abs();
        let allowed = t.allowed(r, p);
        let scale = r.abs().max(p.abs());
        let relative = if scale > 0.0 { difference / scale } else { 0.0 };
        let within = t.within(r, p);
        let update = self.update;
        let stat = self.report.floats.entry(field.to_owned()).or_default();
        stat.values += 1;
        if r.to_bits() != p.to_bits() {
            stat.bits_differ += 1;
        }
        if difference > stat.max_abs {
            stat.max_abs = difference;
            stat.max_abs_at = Some(Place {
                update,
                path: pointer(path),
            });
        }
        if relative > stat.max_rel {
            stat.max_rel = relative;
        }
        if !within {
            stat.over += 1;
            self.diff(
                path,
                DiffKind::OverTolerance {
                    difference,
                    allowed,
                },
                Some(&float(r)),
                Some(&float(p)),
            );
        }
    }

    fn set_of_sets(
        &mut self,
        path: &[PathSegment],
        rust: &Value,
        python: &Value,
        members: Option<&str>,
    ) {
        let (Some(r), Some(p)) = (
            self.sets(path, rust, members, true),
            self.sets(path, python, members, false),
        ) else {
            return;
        };
        let mut only_python = p.clone();
        let mut only_rust = Vec::new();
        for set in r {
            if let Some(i) = only_python.iter().position(|s| *s == set) {
                only_python.remove(i);
            } else {
                only_rust.push(set);
            }
        }
        for set in only_rust {
            let v = Value::Array(set.into_iter().map(Value::String).collect());
            self.diff(path, DiffKind::SetOnlyInRust, Some(&v), None);
        }
        for set in only_python {
            let v = Value::Array(set.into_iter().map(Value::String).collect());
            self.diff(path, DiffKind::SetOnlyInPython, None, Some(&v));
        }
    }

    /// Each element's members as sorted canonical texts; None (after
    /// reporting why) when the value is not a set of sets.
    fn sets(
        &mut self,
        path: &[PathSegment],
        v: &Value,
        members: Option<&str>,
        is_rust: bool,
    ) -> Option<Vec<Vec<String>>> {
        let shape = |detail: String| DiffKind::Shape { detail };
        let side = if is_rust { "rust" } else { "python" };
        let Some(items) = v.as_array() else {
            self.diff(
                path,
                shape(format!("{side}: a set of sets is an array")),
                Some(v),
                None,
            );
            return None;
        };
        let mut out = Vec::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            let set = match members {
                Some(key) => item.get(key),
                None => Some(item),
            };
            let Some(set) = set.and_then(Value::as_array) else {
                let detail = match members {
                    Some(key) => format!("{side}: element {i} has no array under {key:?}"),
                    None => format!("{side}: element {i} is not an array"),
                };
                self.diff(path, shape(detail), Some(item), None);
                return None;
            };
            let mut texts: Vec<String> = set.iter().map(canonical).collect();
            texts.sort();
            out.push(texts);
        }
        Some(out)
    }

    fn tie_aware(&mut self, path: &[PathSegment], rust: &Value, python: &Value, key: &str) {
        let (Some(r), Some(p)) = (rust.as_array(), python.as_array()) else {
            self.diff(
                path,
                DiffKind::Shape {
                    detail: "an ordered list is an array".to_owned(),
                },
                Some(rust),
                Some(python),
            );
            return;
        };
        if r.len() != p.len() {
            self.diff(
                path,
                DiffKind::Length {
                    rust: r.len(),
                    python: p.len(),
                },
                Some(rust),
                Some(python),
            );
            return;
        }
        let mut keys = Vec::with_capacity(p.len());
        for (i, item) in p.iter().enumerate() {
            match item.pointer(key).and_then(tie_key) {
                Some(k) => keys.push(k),
                None => {
                    self.diff(
                        path,
                        DiffKind::Shape {
                            detail: format!("python: element {i} has no number at {key:?}"),
                        },
                        None,
                        Some(item),
                    );
                    return;
                }
            }
        }
        let mut from = 0;
        while from < p.len() {
            let mut to = from + 1;
            while to < p.len() && keys[to] == keys[from] {
                to += 1;
            }
            let mut want: Vec<String> = p[from..to].iter().map(canonical).collect();
            let got: Vec<String> = r[from..to].iter().map(canonical).collect();
            let in_order = want == got;
            want.sort();
            let mut sorted_got = got.clone();
            sorted_got.sort();
            if want != sorted_got {
                self.diff(
                    path,
                    DiffKind::RunDiffers { from, to },
                    Some(&Value::Array(r[from..to].to_vec())),
                    Some(&Value::Array(p[from..to].to_vec())),
                );
            } else if !in_order {
                let key_value = p[from].pointer(key).cloned().unwrap_or(Value::Null);
                self.report.ties.push(Tie {
                    update: self.update,
                    path: pointer(path),
                    key: key_value,
                    from,
                    to,
                });
            }
            from = to;
        }
    }
}

/// A tie key as `exact` reads it: an integer exactly as written, a decimal
/// as binary64. An integer never equals a decimal.
#[derive(Clone, Copy, PartialEq)]
enum TieKey {
    Integer(i128),
    Decimal(f64),
}

fn tie_key(v: &Value) -> Option<TieKey> {
    let Value::Number(n) = v else {
        return None;
    };
    if n.is_f64() {
        n.as_f64().map(TieKey::Decimal)
    } else if let Some(i) = n.as_i64() {
        Some(TieKey::Integer(i.into()))
    } else {
        n.as_u64().map(|u| TieKey::Integer(u.into()))
    }
}

/// Two leaves of the same type with the same value; decimals by their bits.
fn exactly_equal(rust: &Value, python: &Value) -> bool {
    match (rust, python) {
        (Value::Number(r), Value::Number(p)) => {
            if r.is_f64() && p.is_f64() {
                r.as_f64().map(f64::to_bits) == p.as_f64().map(f64::to_bits)
            } else if let (Some(a), Some(b)) = (r.as_i64(), p.as_i64()) {
                a == b
            } else if let (Some(a), Some(b)) = (r.as_u64(), p.as_u64()) {
                a == b
            } else {
                false
            }
        }
        _ => rust == python,
    }
}
