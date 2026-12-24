//! JSON read so that no object anywhere in it names a key twice.
//!
//! `serde_json` keeps the last of two equal keys and says nothing, so a
//! value read that way may not be the value that was written. Everything this
//! reader parses (the run record, the sealed manifest, every step line, every
//! line of every stored family it writes out, every embedding set receipt)
//! goes through [`parse`], which refuses a repeated key at any depth.

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

/// The message a repeated key raises inside the parser, to tell it apart.
const REPEATED: &str = "polis-topic-probe-reader: an object names a key twice";

/// Why a text is not one JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bad {
    /// Some object in it names one key twice.
    DuplicateKey,
    /// It is not JSON, or something follows the value.
    Invalid,
}

/// A value whose objects, at every depth, name each key once.
struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(UniqueVisitor).map(Unique)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(Value::Number(v.into()))
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Value, E> {
        Number::from_f64(v)
            .map(Value::Number)
            .ok_or_else(|| E::custom("a number that is not finite"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }
    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        Unique::deserialize(d).map(|u| u.0)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.contains_key(&key) {
                return Err(de::Error::custom(REPEATED));
            }
            let Unique(v) = map.next_value()?;
            out.insert(key, v);
        }
        Ok(Value::Object(out))
    }
}

/// One JSON value from `text`, refusing a key named twice in any object at
/// any depth, and anything after the value but white space.
pub fn parse(text: &str) -> Result<Value, Bad> {
    let mut de = serde_json::Deserializer::from_str(text);
    let value = match Unique::deserialize(&mut de) {
        Ok(Unique(v)) => v,
        Err(e) if e.to_string().contains(REPEATED) => return Err(Bad::DuplicateKey),
        Err(_) => return Err(Bad::Invalid),
    };
    de.end().map_err(|_| Bad::Invalid)?;
    Ok(value)
}

/// Whether a value holds a number that is not a whole number: such a value
/// cannot be written again as Python wrote it (Python and `serde_json` print
/// some floats differently), so no digest of its bytes can be rebuilt.
pub fn has_fraction(v: &Value) -> bool {
    match v {
        Value::Number(n) => !(n.is_i64() || n.is_u64()),
        Value::Array(a) => a.iter().any(has_fraction),
        Value::Object(o) => o.values().any(has_fraction),
        _ => false,
    }
}

/// The bytes Python's `canonical_bytes` writes for a value
/// (`json.dumps(value, sort_keys=True, separators=(",", ":"),
/// ensure_ascii=False)` and one newline): keys in code point order, no white
/// space, text as UTF-8 with only the quote, the backslash and the control
/// characters escaped. For a value of whole numbers, text, booleans and nulls
/// that is what `serde_json` writes. None for a value with a fraction
/// ([`has_fraction`]).
pub fn python_canonical(v: &Value) -> Option<Vec<u8>> {
    if has_fraction(v) {
        return None;
    }
    let mut text = serde_json::to_string(v).ok()?;
    text.push('\n');
    Some(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_key_named_twice_is_refused_at_any_depth() {
        assert_eq!(parse(r#"{"a":1,"a":1}"#), Err(Bad::DuplicateKey));
        assert_eq!(
            parse(r#"{"a":{"b":[{"c":1,"c":2}]}}"#),
            Err(Bad::DuplicateKey)
        );
        assert_eq!(
            parse(r#"[1,{"x":null,"y":0,"x":0}]"#),
            Err(Bad::DuplicateKey)
        );
        // The same key in two objects is two keys.
        assert!(parse(r#"[{"a":1},{"a":2}]"#).is_ok());
        assert!(parse(r#"{"a":{"a":1}}"#).is_ok());
        // An escaped spelling of the same key is the same key.
        let escaped = concat!(r#"{"a":1,"\"#, "u0061", r#"":2}"#);
        assert_eq!(parse(escaped), Err(Bad::DuplicateKey));
    }

    #[test]
    fn anything_but_one_value_is_invalid() {
        assert_eq!(parse("{"), Err(Bad::Invalid));
        assert_eq!(parse("{} {}"), Err(Bad::Invalid));
        assert_eq!(parse(""), Err(Bad::Invalid));
        assert_eq!(
            parse(" {\"a\":[1,2.5,\"x\",true,null]} \n").map(|v| v["a"][1].clone()),
            Ok(json!(2.5))
        );
    }

    #[test]
    fn python_s_canonical_bytes_for_whole_numbers_and_text() {
        let v = json!({"b": "\u{e9}\u{1}\n\"\\/", "a": [1, -2, u64::MAX], "c": null, "d": true});
        let expected = concat!(
            r#"{"a":[1,-2,18446744073709551615],"b":""#,
            "\u{e9}",
            "\\",
            "u0001",
            r#"\n\"\\/","c":null,"d":true}"#,
            "\n"
        );
        assert_eq!(python_canonical(&v), Some(expected.as_bytes().to_vec()));
        assert_eq!(python_canonical(&json!({"a": 0.5})), None);
    }
}
