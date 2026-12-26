//! JSON read so that no object anywhere in it names a key twice.
//!
//! `serde_json` keeps the last of two equal keys and says nothing, so a
//! value read that way may not be the value that was written. Everything this
//! reader parses (the run record, the sealed manifest, every step line, every
//! line of every stored family it writes out, every embedding set receipt)
//! goes through [`parse`], which refuses a repeated key at any depth.
//!
//! The parser itself is the one the probe's runner uses
//! ([`crate::shared::strict`]); this module names its two outcomes as the
//! reader always has, and adds what only the reader needs: Python's
//! canonical bytes for a manifest.

use crate::shared::strict::{self as shared, JsonError};
use serde_json::Value;

/// Why a text is not one JSON value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bad {
    /// Some object in it names one key twice.
    DuplicateKey,
    /// It is not JSON, or something follows the value.
    Invalid,
}

/// One JSON value from `text`, refusing a key named twice in any object at
/// any depth, and anything after the value but white space.
pub fn parse(text: &str) -> Result<Value, Bad> {
    shared::parse(text.as_bytes()).map_err(|e| match e {
        JsonError::Duplicate => Bad::DuplicateKey,
        JsonError::Invalid => Bad::Invalid,
    })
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
