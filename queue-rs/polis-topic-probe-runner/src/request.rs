//! The one file of the request directory the runner reads itself: the
//! request's identity (`env`, `job_id`, `run_id`, `attempt_id`), which the
//! program's line must repeat. Everything else in the directory is the
//! program's to read and check, inside its container.
//!
//! Shared with the probe's reader, which writes the request: the reader
//! compiles this file and `strict.rs` into itself from here
//! (`polis-topic-probe-reader/src/shared.rs`), so the request's name, its
//! schema and its four ids are written and read by one definition. Both
//! files use only `serde`, `serde_json` and `std`, and name their sibling
//! as `super::`, so they compile the same in either package.

use super::strict::{self, JsonError};
use serde_json::Value;
use std::path::Path;

/// The request's name in the directory, as the jobs daemon and the reader
/// write it.
pub const REQUEST_FILE: &str = "topic-compare-request.json";
/// The request's schema.
pub const REQUEST_SCHEMA: &str = "polis-jobs.topic-compare-request/2";
/// The largest request read.
pub const MAX_REQUEST_BYTES: u64 = 1 << 20;
/// The longest id taken: the program relays each cut to 128 bytes, so a
/// longer one could never be repeated exactly.
pub const MAX_ID_BYTES: usize = 128;

/// Which run a request names, and a line must be about: the request's ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub env: String,
    pub job_id: String,
    pub run_id: String,
    pub attempt_id: String,
}

impl Identity {
    /// The four ids under the keys the request and the line name them by.
    pub fn fields(&self) -> [(&'static str, &str); 4] {
        [
            ("env", &self.env),
            ("job_id", &self.job_id),
            ("run_id", &self.run_id),
            ("attempt_id", &self.attempt_id),
        ]
    }
}

/// The request's identity, from the directory's request file: a regular
/// file (not a link), at most [`MAX_REQUEST_BYTES`], strict JSON.
pub fn read_identity(dir: &Path) -> Result<Identity, &'static str> {
    let path = dir.join(REQUEST_FILE);
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "request_missing")?;
    if !meta.is_file() {
        return Err("request_missing");
    }
    if meta.len() > MAX_REQUEST_BYTES {
        return Err("request_over_bound");
    }
    let bytes = std::fs::read(&path).map_err(|_| "request_missing")?;
    identity_of(&bytes)
}

/// The identity a request's bytes name.
pub fn identity_of(bytes: &[u8]) -> Result<Identity, &'static str> {
    let v = strict::parse(bytes).map_err(|e| match e {
        JsonError::Duplicate => "request_duplicate_key",
        JsonError::Invalid => "request_unreadable",
    })?;
    if v.get("schema").and_then(Value::as_str) != Some(REQUEST_SCHEMA) {
        return Err("request_schema");
    }
    let id = |key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= MAX_ID_BYTES)
            .map(str::to_owned)
            .ok_or("request_identity")
    };
    Ok(Identity {
        env: id("env")?,
        job_id: id("job_id")?,
        run_id: id("run_id")?,
        attempt_id: id("attempt_id")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &[u8] = include_bytes!("../tests/fixtures/contract/request.json");

    #[test]
    fn the_contract_request_names_its_run() {
        assert_eq!(
            identity_of(REQUEST),
            Ok(Identity {
                env: "test".to_owned(),
                job_id: "00000000-0000-4000-8000-000000000001".to_owned(),
                run_id: "00000000-0000-4000-8000-000000000002".to_owned(),
                attempt_id: "00000000-0000-4000-8000-000000000003".to_owned(),
            })
        );
    }

    #[test]
    fn a_request_of_another_shape_is_refused_by_name() {
        let text = String::from_utf8_lossy(REQUEST).into_owned();
        let dup = text.replacen('{', r#"{"attempt_id":"x","#, 1);
        assert_eq!(identity_of(dup.as_bytes()), Err("request_duplicate_key"));
        assert_eq!(identity_of(b"{"), Err("request_unreadable"));
        assert_eq!(identity_of(b"[]"), Err("request_schema"));
        let old = text.replace("request/2", "request/1");
        assert_eq!(identity_of(old.as_bytes()), Err("request_schema"));
        let empty = text.replace(r#""env":"test""#, r#""env":"""#);
        assert_eq!(identity_of(empty.as_bytes()), Err("request_identity"));
        let long = text.replace(
            r#""env":"test""#,
            &format!(r#""env":"{}""#, "e".repeat(129)),
        );
        assert_eq!(identity_of(long.as_bytes()), Err("request_identity"));
    }
}
