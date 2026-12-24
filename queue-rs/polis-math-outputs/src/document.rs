//! The `math_main` document, as the Python poller writes it, from this
//! crate's outputs: the PCA, the comment geometry, k-means, the
//! representativeness, the tallies, the comment priorities, the moderation
//! state, the comments' arrival order and the timestamps.
//!
//! What it reproduces, step by step, is what the poller's writer stores for
//! one update (`delphi/polismath/poller/math_writer.py`,
//! `MathWriter.write_conv_updates`): `Conversation.to_dict()`
//! (`delphi/polismath/conversation/conversation.py`), including its legacy
//! blob shaping (`_apply_legacy_blob_shape`) and, for a conversation with no
//! vote, the empty contract (`delphi/polismath/empty_output.py`) applied by
//! `to_dict` and again by `empty_contract_payloads`. The result is a JSON
//! value whose objects keep the engine's key order ([`Json`], [`Object`]):
//! each key in the place the engine's dict gives it, a key assigned again
//! keeping its place, a new key at the end, as a Python dict does.
//!
//! - **The served axis.** The PCA centre, the comment projection, the base
//!   clusters' `x` and `y` and the group clusters' centres go through
//!   [`polis_pca_kmeans::axis::emit_axis`]; the components and the extremity are written
//!   as computed. The `group_clusters` alias (members unfolded to
//!   participants) and `proj` keep the engine's axis, as the engine leaves
//!   them.
//! - **Arrival order.** `tids`, the centre, the components' columns, the
//!   comment projection and the extremity are put in the comments' arrival
//!   order, together (the engine's permutation, and its rule that they are
//!   left as they are when the permutation does not cover the centre).
//!   Every other per-comment field keeps the matrix's column order.
//! - **The comment projection is transposed**: the first component's value
//!   for every comment, then the second's.
//! - **`repness-test`** is the float32 of the winning side's test
//!   ([`polis_pca_kmeans::repness::ServedEntry`]).
//! - **`repness_full`'s `group_id` is a float** (`0.0`) where the engine's
//!   pandas makes it one: a participant with a vote is in no group, and
//!   every group has a vote on every voted comment, the groups and the
//!   comments in ascending order (`group_id_written_as_float`). Everywhere
//!   else it is an integer, and `comment_repness`' `gid` always is.
//! - **`mod-in` and `mod-out` are null** until moderation has been applied
//!   to the conversation; the moderation lists are written in the order
//!   CPython iterates a set of ints ([`python_set_order`]), as the engine
//!   writes its sets: the order of a set made from the ids in ascending
//!   order and copied once, which is what the engine holds at an update
//!   whose moderation poll named the set (the poll makes it, the recompute
//!   copies the conversation). A set the poll did not replace (the engine
//!   keeps the previous one when the poll names none) has been copied more
//!   times, and where two of its ids share a slot its order can be the other
//!   one; the poll's own row order is also not known here (the query has no
//!   `ORDER BY`).
//! - **No vote**: the engine's complete empty structure. Its recompute
//!   returns before any step, so nothing computed is read; the fields the
//!   contract names are its values, from the contract's one statement
//!   (`delphi/scripts/schedules/pc-zerovote-01-empty.json`), in its order.
//!   The caller reads that statement and hands it in ([`EmptyContract`]);
//!   this crate includes no file from outside itself, so it builds from the
//!   Rust tree alone.
//! - **A recompute drops the last moderation timestamp** (`recompute` sets it
//!   to None before its steps), so a document of a conversation with votes
//!   writes `lastModTimestamp` null; with no vote it is the one given.
//! - **`math_tick` inside the document** is the engine's wall-clock number
//!   (`25000 + now % 10000`); this crate has no clock, so it is an input.
//! - **NaN or an infinity anywhere is refused** with the place it is at: the
//!   engine's encoder would write `NaN`, which Postgres refuses in `jsonb`,
//!   so the engine's whole write fails on one.
//!
//! - **`vote_stats`** is [`crate::vote_stats`] of the matrix before
//!   moderation once the engine has computed it (it does so in `update_votes`
//!   and `update_moderation` only): when the conversation has a vote or has
//!   had moderation applied; before either it is `{}`, as the engine holds
//!   it from its constructor.
//! - **`proj`** is [`crate::projection`] of the moderated matrix
//!   ([`RawMatrix::moderated`] with the moderated-out comments) and the PCA
//!   given, on the engine's axis.
//!
//! - **`participant_info`** is [`crate::participant_info`] of the moderated
//!   matrix and the update's clusters, written when it is not empty (the
//!   engine's `if self.participant_info`). Its correlations' dot products
//!   are added in one written order; the engine's are a BLAS product (see
//!   that module).
//!
//! Every field the engine writes is written: nothing is taken from the
//! engine, and nothing is left out.
//!
//! Pure: no database, no clock, no files; nothing calls it yet.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

use crate::comment_geometry::CommentGeometry;
use crate::participant_info::{participant_info, to_json as participant_info_json};
use crate::priorities::CommentPriorities;
use crate::projection::participant_projections;
use crate::raw::RawMatrix;
use crate::tallies::{Ads, Tallies};
use crate::vote_stats::vote_stats;
use polis_pca_kmeans::axis::emit_axis;
use polis_pca_kmeans::fold::Matrix;
use polis_pca_kmeans::kmeans::{
    BaseCluster, ClusterId, GroupCluster, IN_CONV_MIN_VOTES, KmeansOutput,
};
use polis_pca_kmeans::pca::Pca;
use polis_pca_kmeans::repness::{Consensus, ConsensusEntry, RepEntry, Repness, ServedEntry};
use polis_pca_kmeans::{Pid, Tid};

/// The engine's empty-output contract: the `empty_output` fields of its one
/// statement (`delphi/scripts/schedules/pc-zerovote-01-empty.json`; the
/// engine reads the same file and keeps no other table of empty values), in
/// the statement's order. The caller reads the statement and gives its text
/// to [`EmptyContract::from_statement`]: the writer reads no file.
#[derive(Clone, Debug, PartialEq)]
pub struct EmptyContract(Object);

impl EmptyContract {
    /// The contract in the statement's text.
    pub fn from_statement(text: &str) -> Result<Self, DocumentError> {
        let statement: Json =
            serde_json::from_str(text).map_err(|e| DocumentError::Contract(e.to_string()))?;
        match statement {
            Json::Object(o) => match o.get("empty_output") {
                Some(Json::Object(fields)) => Ok(Self(fields.clone())),
                _ => Err(DocumentError::Contract("no empty_output object".into())),
            },
            _ => Err(DocumentError::Contract("not an object".into())),
        }
    }

    /// The contract's fields, in the statement's order.
    pub fn fields(&self) -> &Object {
        &self.0
    }
}

/// A JSON value whose objects keep their key order.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// An integer, as the engine writes a Python `int`.
    Int(i64),
    /// A float, as the engine writes a Python `float` (also when whole).
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Object),
}

/// A JSON object in insertion order, with Python's dict assignment: setting
/// a key that is there replaces its value in its place; a new key goes at
/// the end.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object(Vec<(String, Json)>);

impl Object {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    /// Python's `d[key] = value`.
    pub fn set(&mut self, key: &str, value: Json) {
        match self.0.iter_mut().find(|(k, _)| k == key) {
            Some((_, v)) => *v = value,
            None => self.0.push((key.to_owned(), value)),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// The entries, in order.
    pub fn entries(&self) -> &[(String, Json)] {
        &self.0
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(k, _)| k.as_str())
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Python's `d.setdefault(key, {})` for an object value: the object at
    /// `key`, made (at the end) when the key is not there. A value there
    /// that is not an object is replaced by one.
    /// None when the value there is not an object (the engine would raise).
    fn object_at(&mut self, key: &str) -> Option<&mut Object> {
        let at = match self.0.iter().position(|(k, _)| k == key) {
            Some(i) => i,
            None => {
                self.0.push((key.to_owned(), Json::Object(Object::new())));
                self.0.len() - 1
            }
        };
        match &mut self.0[at].1 {
            Json::Object(o) => Some(o),
            _ => None,
        }
    }

    /// The place of the first NaN or infinite float, depth first in order
    /// (`.pca.center[3]`).
    pub fn first_non_finite(&self) -> Option<String> {
        let mut at = Vec::new();
        self.0
            .iter()
            .any(|(k, x)| in_place(&format!(".{k}"), x, &mut at))
            .then(|| at.concat())
    }

    /// Python's `d.setdefault(key, value)`.
    fn set_default(&mut self, key: &str, value: Json) {
        if self.get(key).is_none() {
            self.0.push((key.to_owned(), value));
        }
    }
}

impl FromIterator<(String, Json)> for Object {
    fn from_iter<I: IntoIterator<Item = (String, Json)>>(iter: I) -> Self {
        let mut o = Object::new();
        for (k, v) in iter {
            o.set(&k, v);
        }
        o
    }
}

impl Json {
    /// Python's truth value of the value (`bool(x)`).
    pub fn truthy(&self) -> bool {
        match self {
            Json::Null => false,
            Json::Bool(b) => *b,
            Json::Int(i) => *i != 0,
            Json::Float(f) => *f != 0.0,
            Json::Str(s) => !s.is_empty(),
            Json::Array(a) => !a.is_empty(),
            Json::Object(o) => !o.is_empty(),
        }
    }

    /// The value as a `serde_json::Value`. Its objects do not keep key
    /// order (this workspace's serde_json sorts them), which a `jsonb` column
    /// does not keep either. None when a float is NaN or infinite.
    pub fn to_value(&self) -> Option<serde_json::Value> {
        use serde_json::Value;
        Some(match self {
            Json::Null => Value::Null,
            Json::Bool(b) => Value::Bool(*b),
            Json::Int(i) => Value::from(*i),
            Json::Float(f) => Value::Number(serde_json::Number::from_f64(*f)?),
            Json::Str(s) => Value::String(s.clone()),
            Json::Array(a) => Value::Array(a.iter().map(Json::to_value).collect::<Option<_>>()?),
            Json::Object(o) => Value::Object(
                o.0.iter()
                    .map(|(k, v)| Some((k.clone(), v.to_value()?)))
                    .collect::<Option<_>>()?,
            ),
        })
    }

    /// The text Python's `json.dumps(value)` writes for this value with its
    /// defaults (separators `", "` and `": "`, ASCII only, a float by
    /// `repr`), keys in order: the bytes the engine's encoder
    /// (`encode_math_blob`) sends. None when a float is NaN or infinite
    /// (the engine would write `NaN`, which Postgres refuses).
    pub fn to_python_json(&self) -> Option<String> {
        let mut out = String::new();
        write_python(self, &mut out)?;
        Some(out)
    }

    /// The place of the first NaN or infinite float, depth first in order
    /// (empty when it is this value itself).
    pub fn first_non_finite(&self) -> Option<String> {
        let mut at = Vec::new();
        non_finite(self, &mut at).then(|| at.concat())
    }
}

fn non_finite(v: &Json, at: &mut Vec<String>) -> bool {
    match v {
        Json::Float(f) => !f.is_finite(),
        Json::Array(a) => a
            .iter()
            .enumerate()
            .any(|(i, x)| in_place(&format!("[{i}]"), x, at)),
        Json::Object(o) => o.0.iter().any(|(k, x)| in_place(&format!(".{k}"), x, at)),
        _ => false,
    }
}

/// [`non_finite`] of `x`, found at `place` under `at`; `at` keeps the path
/// when it is found there.
fn in_place(place: &str, x: &Json, at: &mut Vec<String>) -> bool {
    at.push(place.to_owned());
    let found = non_finite(x, at);
    if !found {
        at.pop();
    }
    found
}

/// Python's `repr` of a finite float, which `json.dumps` writes for every
/// float (CPython's `json.encoder` calls `float.__repr__`; `float_repr` is
/// `PyOS_double_to_string(x, 'r', 0, Py_DTSF_ADD_DOT_0)`, David Gay's
/// `_Py_dg_dtoa` in its mode 0): the fewest significant digits that read
/// back to the same bits; of the strings of that length that do, the one
/// nearest the float's exact value, and of two equally near, the one whose
/// last digit is even. Then the form: positional when the decimal point
/// falls from three places left of the first digit to sixteen right of it
/// (`1e-4 <= |x| < 1e16`, and zero), with `.0` when whole; else the
/// digits with a point after the first, `e`, the exponent's sign and at
/// least two of its digits. Negative zero is `-0.0`.
///
/// Worked from the float's exact decimal value (Rust prints any `f64`
/// exactly when asked for enough digits: at most 767 significant digits)
/// and Rust's correctly rounded reading of decimal text, the same reading
/// Python's `float()` makes. Rust's own shortest form (`{:?}`) is not used:
/// it can choose the other of two equally near strings (65,537 / 131,072,
/// exactly 0.50000762939453125, is `0.5000076293945313` there and
/// `0.5000076293945312` in Python).
pub fn python_float_repr(x: f64) -> String {
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x == 0.0 {
        return format!("{sign}0.0");
    }
    let (digits, point) = python_shortest_digits(x.abs());
    format!("{sign}{}", python_form(&digits, point))
}

/// The digits of [`python_float_repr`] for a positive finite `a`, and the
/// place of the decimal point: `a` reads as `0.<digits> × 10^point`.
///
/// The length is Rust's shortest form's (`{:e}`: the fewest digits that read
/// back, as Python's; that one fewer does not read back is checked). The two
/// strings of that length either side of `a` come from `a` to four more
/// digits, correctly rounded, which also tells which is nearer, except when
/// those four read as exactly half (a tie, or within a rounding of one) or
/// neither string reads back: then the float's exact value decides
/// ([`python_shortest_digits_exact`]).
fn python_shortest_digits(a: f64) -> (Vec<u8>, i32) {
    const MORE: usize = 4;
    let shortest = format!("{a:e}");
    let len = shortest
        .split('e')
        .next()
        .unwrap_or("")
        .bytes()
        .filter(u8::is_ascii_digit)
        .count();
    let (digits, point) = decimal_digits(&format!("{a:.*e}", len + MORE - 1));
    if len == 0 || digits.len() != len + MORE {
        return python_shortest_digits_exact(a);
    }
    let reads_back = |d: &[u8], p: i32| reads_back(d, p, a);
    if len > 1 {
        let fewer = &digits[..len - 1];
        let (up, up_point) = increment(fewer, point);
        if reads_back(fewer, point) || reads_back(&up, up_point) {
            return python_shortest_digits_exact(a);
        }
    }
    let mut rest = digits[len..].to_vec();
    while rest.last() == Some(&0) {
        rest.pop();
    }
    if rest == [5] {
        return python_shortest_digits_exact(a);
    }
    let down = trimmed(&digits[..len]);
    let (up, up_point) = increment(&digits[..len], point);
    // Four more digits all zero: `a` is within a rounding of `down`, the
    // nearer of the two whatever a carry did.
    let nearer_up = half_compare(&rest) == std::cmp::Ordering::Greater;
    match (reads_back(&down, point), reads_back(&up, up_point)) {
        (true, true) if nearer_up => (up, up_point),
        (true, _) => (down, point),
        // With four zeros a carry may have made `down` the upper string.
        (false, true) if !rest.is_empty() => (up, up_point),
        _ => python_shortest_digits_exact(a),
    }
}

/// The digits of a float's text in Rust's exponent form (`d.ddde-5`) and the
/// place of its point, as in [`python_shortest_digits`].
fn decimal_digits(text: &str) -> (Vec<u8>, i32) {
    let (mantissa, exp) = text.split_once('e').unwrap_or((text, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits = mantissa
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect();
    (digits, exp + 1)
}

/// `d` with its trailing zeros dropped (one digit kept).
fn trimmed(d: &[u8]) -> Vec<u8> {
    let mut d = d.to_vec();
    while d.len() > 1 && d.last() == Some(&0) {
        d.pop();
    }
    d
}

/// Whether `0.<d> × 10^p` reads back to `a` (Rust's reading, correctly
/// rounded, ties to even, as Python's `float()`).
fn reads_back(d: &[u8], p: i32, a: f64) -> bool {
    let text: String = d.iter().map(|x| char::from(b'0' + x)).collect();
    format!("0.{text}e{p}").parse::<f64>().ok() == Some(a)
}

/// [`python_shortest_digits`] from the float's exact decimal value (Rust
/// prints any `f64` exactly when asked for enough digits: at most 767
/// significant digits): for each length from one, the two strings either
/// side of the exact value; the first length where one reads back is the
/// shortest; of two that read back, the nearer, of a tie the even.
fn python_shortest_digits_exact(a: f64) -> (Vec<u8>, i32) {
    let (all, point) = decimal_digits(&format!("{a:.766e}"));
    let all = trimmed(&all);
    for len in 1..=all.len() {
        let down = all[..len].to_vec();
        if all.len() == len {
            return (down, point);
        }
        let (up, up_point) = increment(&down, point);
        let (down_ok, up_ok) = (reads_back(&down, point, a), reads_back(&up, up_point, a));
        let pick_up = match (down_ok, up_ok) {
            (false, false) => continue,
            (true, false) => false,
            (false, true) => true,
            (true, true) => match half_compare(&all[len..]) {
                std::cmp::Ordering::Less => false,
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => down.last().is_some_and(|d| d % 2 == 1),
            },
        };
        return if pick_up {
            (up, up_point)
        } else {
            (trimmed(&down), point)
        };
    }
    (all, point)
}

/// `d` plus one in its last place, and the point moved if it carried out
/// (`999` becomes `1` with the point one place right), trailing zeros
/// dropped.
fn increment(d: &[u8], point: i32) -> (Vec<u8>, i32) {
    let mut d = d.to_vec();
    let mut i = d.len();
    loop {
        if i == 0 {
            d.insert(0, 1);
            d.truncate(1);
            return (d, point + 1);
        }
        i -= 1;
        if d[i] == 9 {
            d[i] = 0;
        } else {
            d[i] += 1;
            break;
        }
    }
    while d.len() > 1 && d.last() == Some(&0) {
        d.pop();
    }
    (d, point)
}

/// How the digits after a cut compare with one half of the last place kept:
/// `rest` read as `0.<rest>` against 0.5 (`rest` has no trailing zero).
fn half_compare(rest: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match rest.first() {
        Some(d) if *d > 5 => Ordering::Greater,
        Some(5) if rest.len() > 1 => Ordering::Greater,
        Some(5) => Ordering::Equal,
        _ => Ordering::Less,
    }
}

/// Python's 'r' form of `0.<digits> × 10^point` (CPython's
/// `format_float_short`: an exponent when `point <= -4` or `point > 16`).
fn python_form(digits: &[u8], point: i32) -> String {
    let ds: String = digits.iter().map(|x| char::from(b'0' + x)).collect();
    let n = i32::try_from(ds.len()).unwrap_or(i32::MAX);
    if point <= -4 || point > 16 {
        let (first, rest) = ds.split_at(1);
        let e = point - 1;
        let mantissa = if rest.is_empty() {
            first.to_owned()
        } else {
            format!("{first}.{rest}")
        };
        let esign = if e < 0 { '-' } else { '+' };
        format!("{mantissa}e{esign}{:02}", e.unsigned_abs())
    } else if point <= 0 {
        format!("0.{}{ds}", "0".repeat(point.unsigned_abs() as usize))
    } else if point >= n {
        format!("{ds}{}.0", "0".repeat((point - n) as usize))
    } else {
        let (whole, frac) = ds.split_at(point as usize);
        format!("{whole}.{frac}")
    }
}

fn write_python_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0_u16; 2];
                for u in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    out.push('"');
}

fn write_python(v: &Json, out: &mut String) -> Option<()> {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(i) => out.push_str(&i.to_string()),
        Json::Float(f) => {
            if !f.is_finite() {
                return None;
            }
            out.push_str(&python_float_repr(*f));
        }
        Json::Str(s) => write_python_str(s, out),
        Json::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_python(x, out)?;
            }
            out.push(']');
        }
        Json::Object(o) => write_python_object(o, out)?,
    }
    Some(())
}

fn write_python_object(o: &Object, out: &mut String) -> Option<()> {
    out.push('{');
    for (i, (k, x)) in o.0.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_python_str(k, out);
        out.push_str(": ");
        write_python(x, out)?;
    }
    out.push('}');
    Some(())
}

/// Reads JSON text into a [`Json`] with every object's keys in the text's
/// order (`serde_json::from_str::<Json>`). A number with a fraction or an
/// exponent is a float, any other an integer (one past `i64` is refused).
impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_bool<E>(self, b: bool) -> Result<Json, E> {
                Ok(Json::Bool(b))
            }
            fn visit_i64<E>(self, i: i64) -> Result<Json, E> {
                Ok(Json::Int(i))
            }
            fn visit_u64<E: de::Error>(self, u: u64) -> Result<Json, E> {
                i64::try_from(u)
                    .map(Json::Int)
                    .map_err(|_| E::custom(format!("integer {u} is past i64")))
            }
            fn visit_f64<E>(self, f: f64) -> Result<Json, E> {
                Ok(Json::Float(f))
            }
            fn visit_str<E>(self, s: &str) -> Result<Json, E> {
                Ok(Json::Str(s.to_owned()))
            }
            fn visit_string<E>(self, s: String) -> Result<Json, E> {
                Ok(Json::Str(s))
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_none<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Json, D2::Error> {
                Json::deserialize(d)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut out = Vec::new();
                while let Some(x) = seq.next_element::<Json>()? {
                    out.push(x);
                }
                Ok(Json::Array(out))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut out = Object::new();
                while let Some((k, v)) = map.next_entry::<String, Json>()? {
                    out.set(&k, v);
                }
                Ok(Json::Object(out))
            }
        }
        deserializer.deserialize_any(V)
    }
}

/// The order CPython 3.12 iterates a `set` of ints made by adding `ids` in
/// the order given (`set(ids)`; a repeat is ignored): its open-addressing
/// table (`Objects/setobject.c`: eight slots to start, ten linear probes,
/// then the perturbed step `i = (i * 5 + 1 + perturb) & mask` with
/// `perturb >>= 5`; grown to the smallest power of two above four times the
/// count, or two times past 50000, when the filled slots reach three fifths,
/// re-inserting in slot order), read slot by slot. An int's hash is the int
/// itself, except that -1 hashes to -2 (ids here are `i32`, far inside the
/// range where that holds). A copy of the set (`copy.deepcopy`, which the
/// engine makes of the whole conversation at each of its steps) is
/// `set(list(s))`, so its order is this function of the set's order, which
/// can differ: two ids that share a slot swap at each copy.
pub fn python_set_order(ids: &[i64]) -> Vec<i64> {
    const MIN_SIZE: usize = 8;
    const LINEAR_PROBES: usize = 9;
    const PERTURB_SHIFT: u32 = 5;
    fn hash(id: i64) -> u64 {
        // CPython's hash of an int as the table reads it, a size_t.
        let h = if id == -1 { -2 } else { id };
        h as u64
    }
    fn insert(table: &mut [Option<i64>], id: i64) {
        let mask = table.len() - 1;
        let h = hash(id);
        let mut perturb = h;
        let mut i = (h as usize) & mask;
        loop {
            let probes = if i + LINEAR_PROBES <= mask {
                LINEAR_PROBES
            } else {
                0
            };
            if let Some(slot) = table[i..=i + probes].iter_mut().find(|s| s.is_none()) {
                *slot = Some(id);
                return;
            }
            perturb >>= PERTURB_SHIFT;
            i = (i
                .wrapping_mul(5)
                .wrapping_add(1)
                .wrapping_add(perturb as usize))
                & mask;
        }
    }
    let mut table: Vec<Option<i64>> = vec![None; MIN_SIZE];
    let mut members: BTreeSet<i64> = BTreeSet::new();
    let mut used = 0_usize;
    for &id in ids {
        if !members.insert(id) {
            continue;
        }
        insert(&mut table, id);
        used += 1;
        let mask = table.len() - 1;
        if used * 5 >= mask * 3 {
            let min_used = if used > 50_000 { used * 2 } else { used * 4 };
            let mut size = MIN_SIZE;
            while size <= min_used {
                size <<= 1;
            }
            let old = std::mem::replace(&mut table, vec![None; size]);
            for id in old.into_iter().flatten() {
                insert(&mut table, id);
            }
        }
    }
    table.into_iter().flatten().collect()
}

/// The moderation state the document writes (Python's `mod_out_tids`,
/// `mod_in_tids`, `meta_tids`, `mod_out_ptpts`, `moderation_applied` and
/// `last_mod_timestamp`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moderation {
    pub mod_out: BTreeSet<Tid>,
    pub mod_in: BTreeSet<Tid>,
    pub meta: BTreeSet<Tid>,
    /// Participants moderated out (`participants.mod = -1`): read by the
    /// engine's poll and written in `moderation`, never applied.
    pub mod_out_ptpts: BTreeSet<Pid>,
    /// Whether moderation has been applied to the conversation; until it
    /// has, `mod-in` and `mod-out` are null.
    pub applied: bool,
    pub last_mod_timestamp: Option<i64>,
}

/// Everything one update's document is made of.
#[derive(Clone, Copy, Debug)]
pub struct DocumentInputs<'a> {
    /// The conversation (`zid`).
    pub zid: i64,
    /// The matrix before moderation (the engine's `raw_rating_mat`): its
    /// rows and columns are the moderated matrix's (the fold keeps a
    /// moderated-out column), and no vote at all is the empty conversation.
    pub raw: &'a RawMatrix,
    pub pca: &'a Pca,
    /// [`crate::comment_geometry::project_comments`] of [`Self::pca`].
    pub geometry: &'a CommentGeometry,
    pub kmeans: &'a KmeansOutput,
    /// None where the engine holds no representativeness.
    pub repness: Option<&'a Repness>,
    pub tallies: &'a Tallies,
    pub priorities: &'a CommentPriorities,
    pub moderation: &'a Moderation,
    /// The comments in the order of their first vote (the engine's
    /// `tid_arrival_order`).
    pub arrival_order: &'a [Tid],
    /// The newest vote's `created` (milliseconds), the engine's
    /// `last_updated`, written as `last_updated` and `lastVoteTimestamp`.
    pub last_updated: i64,
    /// The engine's wall-clock `math_tick` field (not the column's tick).
    pub math_tick: i64,
    /// The empty contract, applied when there is no vote.
    pub empty_contract: &'a EmptyContract,
}

/// One update's document.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// The document, an object in the engine's key order: every field the
    /// engine writes.
    pub value: Object,
}

impl Document {
    /// [`Json::to_python_json`] of the document: the engine's encoded bytes.
    /// (A document holds no NaN or infinity: [`document`] refuses one.)
    pub fn to_python_json(&self) -> String {
        let mut out = String::new();
        if write_python_object(&self.value, &mut out).is_none() {
            out.clear();
        }
        out
    }

    /// The document as a `serde_json::Value` (key order not kept).
    pub fn to_value(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        for (k, v) in self.value.entries() {
            map.insert(k.clone(), v.to_value().unwrap_or(serde_json::Value::Null));
        }
        serde_json::Value::Object(map)
    }
}

/// Why no document was made: never a partial one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocumentError {
    /// A NaN or infinite float, at this place (`.pca.center[3]`).
    NotFinite { at: String },
    /// The comment geometry or the components are not one entry per
    /// centre entry.
    Geometry {
        center: usize,
        components: Vec<usize>,
        projection: usize,
        extremity: usize,
    },
    /// A count past `i64`.
    Count { what: &'static str },
    /// The PCA's centre is not one entry per column of the matrix it is
    /// said to be computed from.
    Matrix { columns: usize, center: usize },
    /// The empty contract could not be read.
    Contract(String),
}

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFinite { at } => write!(
                f,
                "a NaN or infinite value at {at}: the engine's write would fail on it"
            ),
            Self::Geometry {
                center,
                components,
                projection,
                extremity,
            } => write!(
                f,
                "a centre of {center} with components of {components:?}, {projection} comment projections and {extremity} extremities"
            ),
            Self::Count { what } => write!(f, "{what} is past i64"),
            Self::Matrix { columns, center } => write!(
                f,
                "a PCA centre of {center} for a matrix of {columns} columns"
            ),
            Self::Contract(e) => write!(f, "the empty contract cannot be read: {e}"),
        }
    }
}

impl std::error::Error for DocumentError {}

fn int<T: TryInto<i64>>(x: T, what: &'static str) -> Result<Json, DocumentError> {
    x.try_into()
        .map(Json::Int)
        .map_err(|_| DocumentError::Count { what })
}

fn pid_json(p: Pid) -> Json {
    Json::Int(i64::from(p.0))
}

fn tid_json(t: Tid) -> Json {
    Json::Int(i64::from(t.0))
}

fn floats(xs: impl IntoIterator<Item = f64>) -> Json {
    Json::Array(xs.into_iter().map(Json::Float).collect())
}

fn object(entries: Vec<(&str, Json)>) -> Json {
    Json::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

/// A set of ids in the order the engine writes it (`list(s)`) at an update
/// whose poll made it: made from the ids in ascending order
/// (`update_moderation`'s `set(..)`), then copied once (`recompute`'s
/// `deepcopy`).
fn set_list<T: Copy + Ord>(ids: &BTreeSet<T>, id: impl Fn(T) -> i64) -> Json {
    let ascending: Vec<i64> = ids.iter().map(|x| id(*x)).collect();
    Json::Array(
        python_set_order(&python_set_order(&ascending))
            .into_iter()
            .map(Json::Int)
            .collect(),
    )
}

/// A set of ids sorted (the contract's and the empty view's `sorted(..)`).
fn sorted_list<T: Copy + Ord>(ids: &BTreeSet<T>, id: impl Fn(T) -> i64) -> Json {
    Json::Array(ids.iter().map(|x| Json::Int(id(*x))).collect())
}

fn tid_i64(t: Tid) -> i64 {
    i64::from(t.0)
}

fn pid_i64(p: Pid) -> i64 {
    i64::from(p.0)
}

/// `to_dict`'s `moderation`.
fn moderation_json(m: &Moderation) -> Json {
    object(vec![
        ("mod_out_tids", set_list(&m.mod_out, tid_i64)),
        ("mod_in_tids", set_list(&m.mod_in, tid_i64)),
        ("meta_tids", set_list(&m.meta, tid_i64)),
        ("mod_out_ptpts", set_list(&m.mod_out_ptpts, pid_i64)),
    ])
}

/// `_fold_base_clusters`, the centres on the served axis.
fn base_clusters_json(clusters: &[BaseCluster]) -> Result<Json, DocumentError> {
    let counts = clusters
        .iter()
        .map(|c| int(c.members.len(), "a base cluster's size"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(object(vec![
        (
            "id",
            Json::Array(clusters.iter().map(|c| Json::Int(c.id)).collect()),
        ),
        (
            "members",
            Json::Array(
                clusters
                    .iter()
                    .map(|c| Json::Array(c.members.iter().copied().map(pid_json).collect()))
                    .collect(),
            ),
        ),
        ("x", floats(clusters.iter().map(|c| emit_axis(c.center[0])))),
        ("y", floats(clusters.iter().map(|c| emit_axis(c.center[1])))),
        ("count", Json::Array(counts)),
    ]))
}

/// The served `group-clusters`: members as base cluster ids, the centre on
/// the served axis.
fn group_clusters_json(groups: &[GroupCluster]) -> Json {
    Json::Array(
        groups
            .iter()
            .map(|g| {
                object(vec![
                    ("id", Json::Int(g.id)),
                    (
                        "members",
                        Json::Array(g.members.iter().map(|m| Json::Int(*m)).collect()),
                    ),
                    ("center", floats(g.center.map(emit_axis))),
                ])
            })
            .collect(),
    )
}

/// `_unfolded_group_clusters` (the `group_clusters` alias): each group's
/// members unfolded to participants through the base clusters in the order
/// its members name them (a base cluster not given adds nobody), the centre
/// on the engine's axis.
fn unfolded_groups_json(groups: &[GroupCluster], base: &[BaseCluster]) -> Json {
    Json::Array(
        groups
            .iter()
            .map(|g| {
                let members: Vec<Json> = g
                    .members
                    .iter()
                    .filter_map(|b| base.iter().find(|c| c.id == *b))
                    .flat_map(|c| c.members.iter().copied().map(pid_json))
                    .collect();
                object(vec![
                    ("id", Json::Int(g.id)),
                    ("center", floats(g.center)),
                    ("members", Json::Array(members)),
                ])
            })
            .collect(),
    )
}

fn served_entry_json(e: &ServedEntry) -> Result<Json, DocumentError> {
    let mut o = vec![
        ("tid", tid_json(e.tid)),
        ("n-success", int(e.n_success, "n-success")?),
        ("n-trials", int(e.n_trials, "n-trials")?),
        ("p-success", Json::Float(e.p_success)),
        ("p-test", Json::Float(e.p_test)),
        ("repness", Json::Float(e.repness)),
        ("repness-test", Json::Float(e.repness_test)),
        ("repful-for", Json::Str(e.repful_for.as_str().to_owned())),
    ];
    if let Some(n) = e.n_agree {
        o.push(("best-agree", Json::Bool(true)));
        o.push(("n-agree", int(n, "n-agree")?));
    }
    Ok(object(o))
}

fn full_entry_json(e: &RepEntry, float_group_id: bool) -> Result<Json, DocumentError> {
    let s = &e.stats;
    // A group id is a small integer, so the float is exact (numpy's int64
    // to float64 rounds to nearest past 2^53, as this cast does).
    #[allow(clippy::cast_precision_loss)]
    let group_id = if float_group_id {
        Json::Float(s.group_id as f64)
    } else {
        Json::Int(s.group_id)
    };
    let mut o = vec![
        ("comment_id", tid_json(s.tid)),
        ("group_id", group_id),
        ("na", int(s.na, "na")?),
        ("nd", int(s.nd, "nd")?),
        ("ns", int(s.ns, "ns")?),
    ];
    for (k, v) in [
        ("pa", s.pa),
        ("pd", s.pd),
        ("pat", s.pat),
        ("pdt", s.pdt),
        ("ra", s.ra),
        ("rd", s.rd),
        ("rat", s.rat),
        ("rdt", s.rdt),
        ("agree_metric", s.agree_metric),
        ("disagree_metric", s.disagree_metric),
    ] {
        o.push((k, Json::Float(v)));
    }
    o.push(("repful", Json::Str(s.repful.as_str().to_owned())));
    if e.best_agree {
        o.push(("best_agree", Json::Bool(true)));
        o.push(("n_agree", int(s.na, "n_agree")?));
    }
    Ok(object(o))
}

/// Whether the engine writes `repness_full`'s `group_id` as a float (`0.0`)
/// rather than an integer: pandas' dtypes in `_group_comment_vote_counts`
/// (`delphi/polismath/pca_kmeans_rep/repness.py`), reproduced.
///
/// The engine maps each vote's participant to its group with
/// `.map(ptpt_to_group)` (line 254). A participant with a vote (any cell
/// that is not NaN in the moderated matrix: a moderated-out column's 0.0
/// counts) who is in no group maps to NaN, and pandas makes the whole column
/// float64. The counts grouped by (group, comment) then carry a float
/// `group_id` level, and `reindex(full_index)` (line 323) returns that
/// frame unchanged, float level and all, when its index already equals the
/// product of the groups (in the given order) and the comments (the
/// first-vote order, then the voted comments it does not name): every group
/// has a vote on every voted comment, and both orders are ascending, the
/// order `groupby` sorts into. Otherwise the reindexed frame takes the
/// product's integer level. `group_id` is written from that frame (line
/// 513); `comment_repness`' `gid` is cast back to an integer (line 930), so
/// it is an integer either way.
fn group_id_written_as_float(
    matrix: &Matrix,
    groups: &[GroupCluster],
    base: &[BaseCluster],
    arrival_order: &[Tid],
) -> bool {
    if groups.is_empty() {
        return false;
    }
    // `_unfolded_group_clusters` and `ptpt_to_group`: Python dicts, so a
    // later entry replaces an earlier one, and a base cluster not given
    // unfolds to no one.
    let mut by_id: BTreeMap<ClusterId, &BaseCluster> = BTreeMap::new();
    for b in base {
        by_id.insert(b.id, b);
    }
    let mut group_of: BTreeMap<Pid, ClusterId> = BTreeMap::new();
    for g in groups {
        for b in &g.members {
            if let Some(b) = by_id.get(b) {
                for p in &b.members {
                    group_of.insert(*p, g.id);
                }
            }
        }
    }
    let cols = matrix.cols();
    let mut voted = vec![false; cols.len()];
    let mut ungrouped_voter = false;
    let mut pairs: BTreeSet<(ClusterId, usize)> = BTreeSet::new();
    for (r, pid) in matrix.rows().iter().enumerate() {
        let group = group_of.get(pid);
        for (c, v) in matrix.row(r).unwrap_or(&[]).iter().enumerate() {
            if v.is_nan() {
                continue;
            }
            if let Some(slot) = voted.get_mut(c) {
                *slot = true;
            }
            match group {
                Some(g) => {
                    pairs.insert((*g, c));
                }
                None => ungrouped_voter = true,
            }
        }
    }
    if !ungrouped_voter {
        return false;
    }
    let is_voted = |c: &usize| voted.get(*c).copied().unwrap_or(false);
    // `all_comments`: the first-vote order kept to the voted comments (a
    // repeat kept, as the list comprehension keeps one), then the voted
    // comments it does not name, in column order.
    let mut comments: Vec<usize> = arrival_order
        .iter()
        .filter_map(|t| cols.iter().position(|c| c == t))
        .filter(is_voted)
        .collect();
    let named: BTreeSet<usize> = comments.iter().copied().collect();
    comments.extend((0..cols.len()).filter(|c| is_voted(c) && !named.contains(c)));
    let ascending_comments = comments.windows(2).all(|w| cols[w[0]] < cols[w[1]]);
    let ascending_groups = groups.windows(2).all(|w| w[0].id < w[1].id);
    ascending_comments
        && ascending_groups
        && groups
            .iter()
            .all(|g| comments.iter().all(|c| pairs.contains(&(g.id, *c))))
}

fn consensus_json(c: &Consensus) -> Result<Json, DocumentError> {
    let list = |entries: &[ConsensusEntry]| -> Result<Json, DocumentError> {
        Ok(Json::Array(
            entries
                .iter()
                .map(|e| {
                    Ok(object(vec![
                        ("tid", tid_json(e.tid)),
                        ("n-success", int(e.n_success, "n-success")?),
                        ("n-trials", int(e.n_trials, "n-trials")?),
                        ("p-success", Json::Float(e.p_success)),
                        ("p-test", Json::Float(e.p_test)),
                    ]))
                })
                .collect::<Result<_, DocumentError>>()?,
        ))
    };
    Ok(object(vec![
        ("agree", list(&c.agree)?),
        ("disagree", list(&c.disagree)?),
    ]))
}

fn empty_consensus() -> Json {
    object(vec![
        ("agree", Json::Array(Vec::new())),
        ("disagree", Json::Array(Vec::new())),
    ])
}

/// The served `repness`: `{gid: [entry]}`, groups in order.
fn served_repness_json(r: &Repness) -> Result<Json, DocumentError> {
    let mut o = Object::new();
    for (g, entries) in r.served_repness() {
        let list = entries
            .iter()
            .map(served_entry_json)
            .collect::<Result<Vec<_>, _>>()?;
        o.set(&g.to_string(), Json::Array(list));
    }
    Ok(Json::Object(o))
}

/// `repness_full`: the engine's internal dict. With no group (no
/// `comment_repness`) it is `_compute_repness`'s no-group dict. With
/// `float_group_id` ([`group_id_written_as_float`]) each entry's
/// `group_id` is written as a float, as the engine writes it then.
fn full_repness_json(r: &Repness, float_group_id: bool) -> Result<Json, DocumentError> {
    let mut groups = Object::new();
    for (g, entries) in &r.group_repness {
        let list = entries
            .iter()
            .map(|e| full_entry_json(e, float_group_id))
            .collect::<Result<Vec<_>, _>>()?;
        groups.set(&g.to_string(), Json::Array(list));
    }
    let mut o = vec![
        (
            "comment_ids",
            Json::Array(r.comment_ids.iter().copied().map(tid_json).collect()),
        ),
        ("group_repness", Json::Object(groups)),
    ];
    if let Some(rows) = &r.comment_repness {
        o.push((
            "comment_repness",
            Json::Array(
                rows.iter()
                    .map(|c| {
                        object(vec![
                            ("tid", tid_json(c.tid)),
                            ("gid", Json::Int(c.gid)),
                            ("repness", Json::Float(c.repness)),
                            ("pa", Json::Float(c.pa)),
                            ("pd", Json::Float(c.pd)),
                        ])
                    })
                    .collect(),
            ),
        ));
    }
    o.push(("consensus_comments", consensus_json(&r.consensus)?));
    Ok(object(o))
}

fn ads_json(a: &Ads) -> Result<Json, DocumentError> {
    Ok(object(vec![
        ("A", int(a.agree, "an agree count")?),
        ("D", int(a.disagree, "a disagree count")?),
        ("S", int(a.seen, "a seen count")?),
    ]))
}

fn counts_json(xs: &[u64]) -> Result<Json, DocumentError> {
    Ok(Json::Array(
        xs.iter()
            .map(|x| int(*x, "a base cluster's count"))
            .collect::<Result<_, _>>()?,
    ))
}

/// `apply_empty_contract`: the contract's fields (a `pca.` path into the
/// `pca` object, made at the end when absent), `mod-in` and `mod-out`
/// sorted, `pca.comps` `[[], []]` when absent.
fn apply_empty_contract(
    doc: &mut Object,
    m: &Moderation,
    contract: &EmptyContract,
) -> Result<(), DocumentError> {
    let not_object = || DocumentError::Contract("pca is not an object".into());
    for (path, value) in contract.fields().entries() {
        match path.strip_prefix("pca.") {
            Some(leaf) => doc
                .object_at("pca")
                .ok_or_else(not_object)?
                .set(leaf, value.clone()),
            None => doc.set(path, value.clone()),
        }
    }
    doc.set("mod-in", sorted_list(&m.mod_in, tid_i64));
    doc.set("mod-out", sorted_list(&m.mod_out, tid_i64));
    doc.object_at("pca").ok_or_else(not_object)?.set_default(
        "comps",
        Json::Array(vec![Json::Array(Vec::new()), Json::Array(Vec::new())]),
    );
    Ok(())
}

/// The empty folded base clusters.
fn no_base_clusters() -> Json {
    object(
        ["id", "members", "x", "y", "count"]
            .into_iter()
            .map(|k| (k, Json::Array(Vec::new())))
            .collect(),
    )
}

/// The document of one update.
pub fn document(inputs: &DocumentInputs<'_>) -> Result<Document, DocumentError> {
    let raw = inputs.raw.matrix();
    let doc = if raw.n_rows() == 0 || raw.n_cols() == 0 {
        empty_document(inputs)?
    } else {
        voted_document(inputs)?
    };
    if let Some(at) = doc.first_non_finite() {
        return Err(DocumentError::NotFinite { at });
    }
    Ok(Document { value: doc })
}

/// The head `to_dict` starts with: `last_updated`, the counts, `vote_stats`
/// and `moderation`.
fn head(inputs: &DocumentInputs<'_>) -> Result<Object, DocumentError> {
    let raw = inputs.raw.matrix();
    let mut doc = Object::new();
    doc.set("last_updated", Json::Int(inputs.last_updated));
    doc.set(
        "participant_count",
        int(raw.n_rows(), "the participant count")?,
    );
    doc.set("comment_count", int(raw.n_cols(), "the comment count")?);
    // The engine computes the counts in update_votes and update_moderation
    // only; before either its constructor's {} stands.
    if raw.n_rows() > 0 || inputs.moderation.applied {
        doc.set("vote_stats", vote_stats(inputs.raw).to_json());
    } else {
        doc.set("vote_stats", Json::Object(Object::new()));
    }
    doc.set("moderation", moderation_json(inputs.moderation));
    Ok(doc)
}

/// The fields `to_dict` writes after the clusters, from `zid` to
/// `math_tick`.
fn tail(doc: &mut Object, inputs: &DocumentInputs<'_>, consensus: Json) {
    let m = inputs.moderation;
    doc.set("mod-out", set_list(&m.mod_out, tid_i64));
    doc.set("mod-in", set_list(&m.mod_in, tid_i64));
    doc.set("meta-tids", set_list(&m.meta, tid_i64));
    doc.set("consensus", consensus);
    doc.set("math_tick", Json::Int(inputs.math_tick));
}

/// A conversation with no vote: the engine's recompute returned before any
/// step, so the document is `to_dict` of a conversation nothing was computed
/// for, then the empty contract (`to_dict`), then the writer's empty view
/// (`empty_contract_payloads`) and the contract again.
fn empty_document(inputs: &DocumentInputs<'_>) -> Result<Object, DocumentError> {
    let m = inputs.moderation;
    let mut doc = head(inputs)?;
    doc.set("base-clusters", no_base_clusters());
    doc.set("group-clusters", Json::Array(Vec::new()));
    doc.set("group_clusters", Json::Array(Vec::new()));
    doc.set("zid", Json::Int(inputs.zid));
    doc.set("lastVoteTimestamp", Json::Int(inputs.last_updated));
    doc.set("lastModTimestamp", Json::Int(inputs.last_updated));
    doc.set("tids", Json::Array(Vec::new()));
    doc.set("n", Json::Int(0));
    doc.set("n-cmts", Json::Int(0));
    doc.set("user-vote-counts", Json::Object(Object::new()));
    doc.set("votes-base", Json::Object(Object::new()));
    doc.set("group-votes", Json::Object(Object::new()));
    doc.set("subgroup-votes", Json::Object(Object::new()));
    doc.set("subgroup-repness", Json::Object(Object::new()));
    doc.set("group-aware-consensus", Json::Object(Object::new()));
    doc.set("in-conv", Json::Array(Vec::new()));
    tail(&mut doc, inputs, empty_consensus());
    // _apply_legacy_blob_shape, with no PCA and no clusters.
    if !m.applied {
        doc.set("mod-in", Json::Null);
        doc.set("mod-out", Json::Null);
    }
    let last_mod = m.last_mod_timestamp.map_or(Json::Null, Json::Int);
    doc.set("lastModTimestamp", last_mod.clone());
    apply_empty_contract(&mut doc, m, inputs.empty_contract)?;
    // empty_contract_payloads.
    doc.set("zid", Json::Int(inputs.zid));
    doc.set("base-clusters", no_base_clusters());
    doc.set("comment-priorities", Json::Object(Object::new()));
    doc.set("repness", Json::Object(Object::new()));
    doc.set("meta-tids", sorted_list(&m.meta, tid_i64));
    doc.set("lastModTimestamp", last_mod);
    apply_empty_contract(&mut doc, m, inputs.empty_contract)?;
    Ok(doc)
}

/// A conversation with votes: `to_dict` after a recompute, then the legacy
/// blob shaping.
fn voted_document(inputs: &DocumentInputs<'_>) -> Result<Object, DocumentError> {
    let raw = inputs.raw.matrix();
    let cols = raw.cols();
    let rows = raw.rows();
    let pca = inputs.pca;
    let g = inputs.geometry;
    let m = inputs.moderation;
    let k = inputs.kmeans;
    let t = inputs.tallies;
    let width = pca.center.len();
    if g.projection.len() != width
        || g.extremity.len() != width
        || pca.comps.iter().any(|c| c.len() != width)
    {
        return Err(DocumentError::Geometry {
            center: width,
            components: pca.comps.iter().map(Vec::len).collect(),
            projection: g.projection.len(),
            extremity: g.extremity.len(),
        });
    }

    let mut doc = head(inputs)?;

    // The arrival order, and the permutation that puts the PCA's columns in
    // it (_apply_legacy_blob_shape).
    // The arrival order kept to the matrix's comments (a repeat kept, as
    // the engine's list comprehension keeps one), then the matrix's comments
    // it does not name, in column order.
    let mut arrival: Vec<Tid> = inputs
        .arrival_order
        .iter()
        .copied()
        .filter(|t| cols.contains(t))
        .collect();
    let named: BTreeSet<Tid> = arrival.iter().copied().collect();
    arrival.extend(cols.iter().copied().filter(|t| !named.contains(t)));
    let perm: Vec<usize> = arrival
        .iter()
        .filter_map(|t| cols.iter().position(|c| c == t))
        .collect();
    let permuted = perm.len() == width;
    let order: Vec<usize> = if permuted { perm } else { (0..width).collect() };
    doc.set(
        "pca",
        object(vec![
            (
                "center",
                floats(order.iter().map(|&i| emit_axis(pca.center[i]))),
            ),
            (
                "comps",
                Json::Array(
                    pca.comps
                        .iter()
                        .map(|c| floats(order.iter().map(|&i| c[i])))
                        .collect(),
                ),
            ),
            (
                "comment-projection",
                Json::Array(
                    (0..2)
                        .map(|d| floats(order.iter().map(|&i| emit_axis(g.projection[i][d]))))
                        .collect(),
                ),
            ),
            (
                "comment-extremity",
                floats(order.iter().map(|&i| g.extremity[i])),
            ),
        ]),
    );

    // proj: the moderated matrix's participants on the engine's axis,
    // written when there is one (the engine's `if self.proj`).
    let moderated = inputs.raw.moderated(&m.mod_out);
    if moderated.n_cols() != width {
        return Err(DocumentError::Matrix {
            columns: moderated.n_cols(),
            center: width,
        });
    }
    let proj = participant_projections(&moderated, pca);
    if !proj.is_empty() {
        let mut o = Object::new();
        for (p, xy) in &proj {
            o.set(&p.0.to_string(), floats(*xy));
        }
        doc.set("proj", Json::Object(o));
    }

    doc.set("base-clusters", base_clusters_json(&k.state.base_clusters)?);
    doc.set("group-clusters", group_clusters_json(&k.group_clusters));
    doc.set(
        "group_clusters",
        unfolded_groups_json(&k.group_clusters, &k.state.base_clusters),
    );
    if let Some(r) = inputs.repness {
        doc.set("repness", served_repness_json(r)?);
    }
    if let Some(info) = participant_info(&moderated, &k.group_clusters, &k.state.base_clusters) {
        let info = participant_info_json(&info);
        if info.truthy() {
            doc.set("participant_info", info);
        }
    }
    if let Some(values) = inputs.priorities.written() {
        let mut o = Object::new();
        for tid in cols {
            if let Some(v) = values.get(tid) {
                o.set(&tid.0.to_string(), Json::Float(*v));
            }
        }
        doc.set("comment-priorities", Json::Object(o));
    }

    doc.set("zid", Json::Int(inputs.zid));
    doc.set("lastVoteTimestamp", Json::Int(inputs.last_updated));
    doc.set("lastModTimestamp", Json::Int(inputs.last_updated));
    let tids: Vec<Tid> = if permuted { arrival } else { cols.to_vec() };
    doc.set(
        "tids",
        Json::Array(tids.into_iter().map(tid_json).collect()),
    );
    doc.set("n", int(rows.len(), "the participant count")?);
    doc.set("n-cmts", int(cols.len(), "the comment count")?);

    let mut uvc = Object::new();
    for (p, n) in &t.user_vote_counts {
        uvc.set(&p.0.to_string(), int(*n, "a vote count")?);
    }
    doc.set("user-vote-counts", Json::Object(uvc));

    let mut votes_base = Object::new();
    for tid in cols {
        if let Some(b) = t.votes_base.get(tid) {
            votes_base.set(
                &tid.0.to_string(),
                object(vec![
                    ("A", counts_json(&b.agree)?),
                    ("D", counts_json(&b.disagree)?),
                    ("S", counts_json(&b.seen)?),
                ]),
            );
        }
    }
    doc.set("votes-base", Json::Object(votes_base));

    let mut group_votes = Object::new();
    for gc in &k.group_clusters {
        if let Some(gv) = t.group_votes.get(&gc.id) {
            let mut votes = Object::new();
            for tid in cols {
                if let Some(a) = gv.votes.get(tid) {
                    votes.set(&tid.0.to_string(), ads_json(a)?);
                }
            }
            group_votes.set(
                &gc.id.to_string(),
                object(vec![
                    ("n-members", int(gv.n_members, "a group's size")?),
                    ("votes", Json::Object(votes)),
                ]),
            );
        }
    }
    doc.set("group-votes", Json::Object(group_votes));
    doc.set("subgroup-votes", Json::Object(Object::new()));
    doc.set("subgroup-repness", Json::Object(Object::new()));

    let mut gac = Object::new();
    for tid in cols {
        if let Some(v) = t.gac.get(tid) {
            gac.set(&tid.0.to_string(), Json::Float(*v));
        }
    }
    doc.set("group-aware-consensus", Json::Object(gac));

    // The carried in-conversation set in row order; with none carried, the
    // vote threshold alone.
    let in_conv: Vec<Json> = if k.state.in_conv.is_empty() {
        let min_votes = IN_CONV_MIN_VOTES.min(cols.len());
        t.user_vote_counts
            .iter()
            .filter(|(_, n)| usize::try_from(*n).is_ok_and(|n| n >= min_votes))
            .map(|(p, _)| pid_json(*p))
            .collect()
    } else {
        t.user_vote_counts
            .iter()
            .filter(|(p, _)| k.state.in_conv.contains(p))
            .map(|(p, _)| pid_json(*p))
            .collect()
    };
    doc.set("in-conv", Json::Array(in_conv));

    let consensus = match inputs.repness {
        Some(r) => consensus_json(&r.consensus)?,
        None => empty_consensus(),
    };
    tail(&mut doc, inputs, consensus);

    // _apply_legacy_blob_shape: the PCA, tids, base and group clusters were
    // written shaped above, in their places; what it adds or replaces:
    if let Some(r) = inputs.repness {
        let float_group_id = group_id_written_as_float(
            &moderated,
            &k.group_clusters,
            &k.state.base_clusters,
            inputs.arrival_order,
        );
        doc.set("repness_full", full_repness_json(r, float_group_id)?);
    }
    if !m.applied {
        doc.set("mod-in", Json::Null);
        doc.set("mod-out", Json::Null);
    }
    // The recompute set the last moderation timestamp to None.
    doc.set("lastModTimestamp", Json::Null);
    Ok(doc)
}

#[cfg(test)]
mod tests;
