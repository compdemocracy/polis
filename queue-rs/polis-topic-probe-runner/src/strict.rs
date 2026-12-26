//! JSON read so that a duplicate key anywhere is an error. `serde_json`'s own
//! `Value` keeps the last of two equal keys, so a line or a request with
//! `"verdict":"differs"` and then `"verdict":"equal"` in one object would
//! read as `equal`. Here every object, at every depth, is read key by key
//! and a key seen twice in one object refuses the whole text.
//!
//! Shared with the probe's reader, which compiles this file into itself from
//! here (`polis-topic-probe-reader/src/shared.rs`).

use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::fmt;

/// Why a text is not one strict JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonError {
    /// Some object holds one key twice.
    Duplicate,
    /// Not JSON, not UTF-8, or more than one value.
    Invalid,
}

/// The message the visitor fails with on a duplicate key, told apart from
/// `serde_json`'s own errors by this prefix.
const DUPLICATE: &str = "duplicate key";

/// One JSON value whose objects, at every depth, hold each key once.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor).map(Strict)
    }
}

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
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

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Strict::deserialize(deserializer).map(|Strict(v)| v)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(Strict(v)) = seq.next_element()? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if out.contains_key(&key) {
                return Err(de::Error::custom(DUPLICATE));
            }
            let Strict(v) = map.next_value()?;
            out.insert(key, v);
        }
        Ok(Value::Object(out))
    }
}

/// The one JSON value `bytes` hold (whitespace around it allowed, nothing
/// else), refusing a duplicate key in any object at any depth.
pub fn parse(bytes: &[u8]) -> Result<Value, JsonError> {
    match serde_json::from_slice::<Strict>(bytes) {
        Ok(Strict(v)) => Ok(v),
        Err(e) if e.to_string().starts_with(DUPLICATE) => Err(JsonError::Duplicate),
        Err(_) => Err(JsonError::Invalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_value_reads_as_serde_json_reads_it() {
        let text = br#"{"a":[1,-2,3.5,"x",null,true,{"b":{}}],"c":"\u00e9"}"#;
        let expected: Value = json!({"a":[1,-2,3.5,"x",null,true,{"b":{}}],"c":"\u{e9}"});
        assert_eq!(parse(text), Ok(expected));
    }

    #[test]
    fn a_duplicate_key_at_any_depth_is_refused() {
        assert_eq!(parse(br#"{"a":1,"a":1}"#), Err(JsonError::Duplicate));
        assert_eq!(
            parse(br#"{"a":{"b":1,"c":2,"b":3}}"#),
            Err(JsonError::Duplicate)
        );
        assert_eq!(
            parse(br#"[{"x":[{"y":1,"y":2}]}]"#),
            Err(JsonError::Duplicate)
        );
        // The same key in two different objects is not a duplicate.
        assert!(parse(br#"{"a":{"k":1},"b":{"k":1}}"#).is_ok());
    }

    #[test]
    fn a_key_written_with_an_escape_is_the_same_key() {
        assert_eq!(parse(br#"{"ab":1,"a\u0062":2}"#), Err(JsonError::Duplicate));
    }

    #[test]
    fn anything_but_one_json_value_is_invalid() {
        for text in [&b""[..], b"{", b"{} {}", b"{\"a\":1}x", b"\xff", b"NaN"] {
            assert_eq!(parse(text), Err(JsonError::Invalid), "{text:?}");
        }
    }
}
