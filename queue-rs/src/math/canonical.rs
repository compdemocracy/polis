//! Canonical JSON bytes, so a digest names content rather than formatting:
//! objects with their keys sorted by their UTF-8 bytes, no whitespace, arrays
//! in their order, numbers as `serde_json` writes them (integers in decimal,
//! floats as the shortest form that reads back to the same bits; the parse is
//! exact because the root package enables serde_json's `float_roundtrip`),
//! strings with only the escapes JSON requires. The same parsed value always
//! gives the same bytes, whatever key order it was read in. A document stored
//! in a `json` column and the same one stored in a `jsonb` column give the same
//! bytes except for two ways of writing a number, because `json` keeps the text
//! as written and `jsonb` stores a `numeric`: a negative zero (`-0.0`, which
//! `jsonb` stores as `0.0`) and a float written with an exponent and no
//! fraction left (`1e+16`, which `jsonb` stores as an integer). Each column's
//! own bytes are stable.
use serde_json::Value;

/// The canonical bytes of `value`.
pub fn canonical_json(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write(value, &mut out);
    out
}

fn write(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
        Value::String(s) => write_str(s, out),
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write(item, out);
            }
            out.push(b']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            out.push(b'{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_str(key, out);
                out.push(b':');
                if let Some(item) = map.get(key) {
                    write(item, out);
                }
            }
            out.push(b'}');
        }
    }
}

fn write_str(s: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            '\x08' => out.extend_from_slice(b"\\b"),
            '\x0c' => out.extend_from_slice(b"\\f"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap_or_default()
    }

    #[test]
    fn keys_are_sorted_and_nothing_else_moves() {
        let a = parse(r#"{"b": [3, 1, 2], "a": {"y": 1.5, "x": null}}"#);
        let b = parse(r#"{"a":{"x":null,"y":1.50},"b":[3,1,2]}"#);
        assert_eq!(
            canonical_json(&a),
            br#"{"a":{"x":null,"y":1.5},"b":[3,1,2]}"#
        );
        assert_eq!(canonical_json(&a), canonical_json(&b));
    }

    #[test]
    fn strings_take_only_the_escapes_json_requires() {
        let v = json!({"k": "q\"b\\n\n\x01é"});
        let expected = "{\"k\":\"q\\\"b\\\\n\\n\\u0001é\"}";
        assert_eq!(canonical_json(&v), expected.as_bytes());
        // Every canonical form is JSON that reads back to the same value.
        let back: Value = serde_json::from_slice(&canonical_json(&v)).unwrap_or_default();
        assert_eq!(back, v);
    }
}
