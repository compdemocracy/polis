//! The capture facts of one stored blocs result: what the blocs numbers job
//! knew about its input when it ran, stored as the `capture` row of the
//! `Delphi_Blocs` family beside the document and its digest.
//!
//! The route that serves the blocs page reads these facts from the stored row
//! instead of computing them from the private input at read time. The job
//! writes exactly the fields below. None of them names, counts or times a
//! participant: the totals are the conversation's, the times are the
//! capture's and the source run's. No vote value is carried, so no sign
//! convention applies.
//!
//! This file depends on serde alone, so a crate can include it by path
//! (`#[path = ".../polis-contracts/src/blocs_capture.rs"]`) as the queue
//! crates include the other contracts.
use serde::{Deserialize, Serialize};

/// The schema string. It is the same as the one the earlier read-time
/// metadata carried: the fields and their meaning did not change, only where
/// the bytes live.
pub const SCHEMA: &str = "polis-blocs.metadata/1";
/// The family part the job writes these facts under.
pub const PART: &str = "capture";
/// The most bytes the encoded value may have. The worst-case encoding of a
/// value at the bounds below stays under it even with every character
/// escaped (`blocs_capture_largest_value_fits` in the tests).
pub const MAX_BYTES: usize = 8192;
/// The math environment's bound, in characters: `math_main.math_env` is
/// `VARCHAR(999)`, so every environment the system admits fits, and no job
/// computes only to be refused here.
pub const MAX_ENV_CHARS: usize = 999;
/// Whether `env` is a math environment the capture row holds: not empty,
/// and at most [`MAX_ENV_CHARS`] characters. Admission checks it before a
/// job is queued, so no job computes only to be refused at this row.
pub fn env_fits(env: &str) -> bool {
    !env.is_empty() && env.chars().count() <= MAX_ENV_CHARS
}
/// Bounds on the other string fields, in bytes.
pub const MAX_JOB_ID_BYTES: usize = 64;
pub const MAX_CREATED_AT_BYTES: usize = 48;

/// Why a value cannot be encoded or decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    Schema,
    Sha256,
    Env,
    SourceJobId,
    SourceCreatedAt,
    TooLarge,
    Json,
}

impl Invalid {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Schema => "blocs_capture_schema",
            Self::Sha256 => "blocs_capture_sha256",
            Self::Env => "blocs_capture_env",
            Self::SourceJobId => "blocs_capture_source_job_id",
            Self::SourceCreatedAt => "blocs_capture_source_created_at",
            Self::TooLarge => "blocs_capture_too_large",
            Self::Json => "blocs_capture_json",
        }
    }
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Conversation totals from the same snapshot as the captured input: every
/// stored vote row and every comment row of the conversation.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureFreshness {
    pub vote_count: u64,
    pub comment_count: u64,
}

/// The math result the captured groups are from: its environment and tick,
/// as `math_main` has them. The same wire as the topic report's
/// `MathResult`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CaptureMath {
    pub env: String,
    pub tick: u64,
}

/// One stored blocs result's capture facts. Field order is the encoded order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BlocsCapture {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// The SHA-256 of the job's stored input, lowercase hex: the digest the
    /// job's configuration names.
    pub sha256: String,
    /// When the input was read, Unix milliseconds.
    pub read_at_ms: u64,
    /// The conversation's totals at that moment. Null when the input did not
    /// record them.
    pub freshness: Option<CaptureFreshness>,
    pub math: CaptureMath,
    /// The topic run the input was captured from.
    pub source_job_id: String,
    /// When that run was created, as the run record writes it
    /// (`YYYY-MM-DDTHH:MI:SS.US+00:00`). Null when the record has none.
    pub source_created_at: Option<String>,
}

impl BlocsCapture {
    /// A checked value; [`BlocsCapture::encode`] cannot then fail.
    pub fn new(
        sha256: &str,
        read_at_ms: u64,
        freshness: Option<CaptureFreshness>,
        math: CaptureMath,
        source_job_id: &str,
        source_created_at: Option<&str>,
    ) -> Result<Self, Invalid> {
        let value = Self {
            schema: SCHEMA.to_owned(),
            sha256: sha256.to_owned(),
            read_at_ms,
            freshness,
            math,
            source_job_id: source_job_id.to_owned(),
            source_created_at: source_created_at.map(str::to_owned),
        };
        value.check()?;
        Ok(value)
    }

    /// The bounds every stored value meets.
    pub fn check(&self) -> Result<(), Invalid> {
        if self.schema != SCHEMA {
            return Err(Invalid::Schema);
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Invalid::Sha256);
        }
        if !env_fits(&self.math.env) {
            return Err(Invalid::Env);
        }
        if self.source_job_id.is_empty() || self.source_job_id.len() > MAX_JOB_ID_BYTES {
            return Err(Invalid::SourceJobId);
        }
        if self
            .source_created_at
            .as_ref()
            .is_some_and(|s| s.len() > MAX_CREATED_AT_BYTES)
        {
            return Err(Invalid::SourceCreatedAt);
        }
        Ok(())
    }

    /// The stored bytes: compact JSON in field order, at most [`MAX_BYTES`].
    pub fn encode(&self) -> Result<String, Invalid> {
        self.check()?;
        let text = serde_json::to_string(self).map_err(|_| Invalid::Json)?;
        if text.len() > MAX_BYTES {
            return Err(Invalid::TooLarge);
        }
        Ok(text)
    }

    /// Reads stored bytes. Unknown fields (`newest_vote_created_ms` among
    /// them) are refused, and so is any value [`BlocsCapture::check`] refuses.
    pub fn decode(text: &str) -> Result<Self, Invalid> {
        if text.len() > MAX_BYTES {
            return Err(Invalid::TooLarge);
        }
        let value: Self = serde_json::from_str(text).map_err(|_| Invalid::Json)?;
        value.check()?;
        Ok(value)
    }
}

#[cfg(test)]
mod blocs_capture_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::Value;

    fn example() -> BlocsCapture {
        BlocsCapture::new(
            &"0123456789abcdef".repeat(4),
            1_765_000_000_000,
            Some(CaptureFreshness {
                vote_count: 27_000,
                comment_count: 60,
            }),
            CaptureMath {
                env: "prod".into(),
                tick: 42,
            },
            "00000000-0000-4000-8000-000000000001",
            Some("2026-12-01T10:00:00.000000+00:00"),
        )
        .unwrap()
    }

    #[test]
    fn blocs_capture_round_trips_in_field_order() {
        let value = example();
        let text = value.encode().unwrap();
        assert_eq!(
            text,
            concat!(
                r#"{"schema":"polis-blocs.metadata/1","#,
                r#""sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","#,
                r#""read_at_ms":1765000000000,"#,
                r#""freshness":{"vote_count":27000,"comment_count":60},"#,
                r#""math":{"env":"prod","tick":42},"#,
                r#""source_job_id":"00000000-0000-4000-8000-000000000001","#,
                r#""source_created_at":"2026-12-01T10:00:00.000000+00:00"}"#
            )
        );
        assert_eq!(BlocsCapture::decode(&text).unwrap(), value);
        // The fixture readers' tests use: these exact bytes, one line.
        let fixture = include_str!("fixtures/blocs-capture.json");
        assert_eq!(fixture.strip_suffix('\n'), Some(text.as_str()));
        assert_eq!(BlocsCapture::decode(fixture.trim_end()).unwrap(), value);
    }

    #[test]
    fn blocs_capture_nulls_round_trip_and_missing_options_read_as_null() {
        let mut value = example();
        value.freshness = None;
        value.source_created_at = None;
        let text = value.encode().unwrap();
        assert!(text.contains(r#""freshness":null"#));
        assert!(text.contains(r#""source_created_at":null"#));
        assert_eq!(BlocsCapture::decode(&text).unwrap(), value);
        let mut v: Value = serde_json::from_str(&text).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("freshness");
        o.remove("source_created_at");
        assert_eq!(BlocsCapture::decode(&v.to_string()).unwrap(), value);
    }

    #[test]
    fn blocs_capture_largest_value_fits() {
        // Every string at its bound, every character one that JSON escapes
        // as six bytes, every number at its largest.
        let ctl = |n: usize| "\u{1}".repeat(n);
        let value = BlocsCapture::new(
            &"f".repeat(64),
            u64::MAX,
            Some(CaptureFreshness {
                vote_count: u64::MAX,
                comment_count: u64::MAX,
            }),
            CaptureMath {
                env: ctl(MAX_ENV_CHARS),
                tick: u64::MAX,
            },
            &ctl(MAX_JOB_ID_BYTES),
            Some(&ctl(MAX_CREATED_AT_BYTES)),
        )
        .unwrap();
        let text = value.encode().unwrap();
        assert!(text.len() <= MAX_BYTES, "{}", text.len());
        assert_eq!(BlocsCapture::decode(&text).unwrap(), value);
    }

    #[test]
    fn blocs_capture_holds_any_environment_the_column_holds() {
        // `math_main.math_env` holds 999 characters, of any width: four
        // bytes each, or one byte that JSON writes as six.
        for env in [
            "\u{1D11E}".repeat(MAX_ENV_CHARS),
            "\u{1}".repeat(MAX_ENV_CHARS),
            "e".repeat(MAX_ENV_CHARS),
        ] {
            let mut value = example();
            value.math.env = env.clone();
            let text = value.encode().unwrap();
            assert!(text.len() <= MAX_BYTES, "{}", text.len());
            assert_eq!(BlocsCapture::decode(&text).unwrap().math.env, env);
        }
        // One character more is refused, however narrow.
        for env in [
            "\u{1D11E}".repeat(MAX_ENV_CHARS + 1),
            "\u{1}".repeat(MAX_ENV_CHARS + 1),
            "e".repeat(MAX_ENV_CHARS + 1),
        ] {
            let mut value = example();
            value.math.env = env;
            assert_eq!(value.encode(), Err(Invalid::Env));
            let text = serde_json::to_string(&value).unwrap();
            assert_eq!(BlocsCapture::decode(&text), Err(Invalid::Env));
        }
    }

    #[test]
    fn blocs_capture_refuses_unknown_fields_and_the_vote_time() {
        let mut v: Value = serde_json::to_value(example()).unwrap();
        v["freshness"]["newest_vote_created_ms"] = serde_json::json!(1_765_000_000_000u64);
        assert_eq!(BlocsCapture::decode(&v.to_string()), Err(Invalid::Json));
        let mut v: Value = serde_json::to_value(example()).unwrap();
        v["newest_vote_created_ms"] = serde_json::json!(1);
        assert_eq!(BlocsCapture::decode(&v.to_string()), Err(Invalid::Json));
        let mut v: Value = serde_json::to_value(example()).unwrap();
        v["math"]["caching_tick"] = serde_json::json!(1);
        assert_eq!(BlocsCapture::decode(&v.to_string()), Err(Invalid::Json));
        let text = example().encode().unwrap();
        assert!(!text.contains("newest_vote_created_ms"));
    }

    #[test]
    fn blocs_capture_refuses_out_of_bounds_values() {
        let base = example();
        let cases: Vec<(BlocsCapture, Invalid)> = vec![
            (
                BlocsCapture {
                    schema: "polis-blocs.metadata/2".into(),
                    ..base.clone()
                },
                Invalid::Schema,
            ),
            (
                BlocsCapture {
                    sha256: "A".repeat(64),
                    ..base.clone()
                },
                Invalid::Sha256,
            ),
            (
                BlocsCapture {
                    sha256: "a".repeat(63),
                    ..base.clone()
                },
                Invalid::Sha256,
            ),
            (
                BlocsCapture {
                    math: CaptureMath {
                        env: String::new(),
                        tick: 1,
                    },
                    ..base.clone()
                },
                Invalid::Env,
            ),
            (
                BlocsCapture {
                    math: CaptureMath {
                        env: "e".repeat(MAX_ENV_CHARS + 1),
                        tick: 1,
                    },
                    ..base.clone()
                },
                Invalid::Env,
            ),
            (
                BlocsCapture {
                    source_job_id: "j".repeat(MAX_JOB_ID_BYTES + 1),
                    ..base.clone()
                },
                Invalid::SourceJobId,
            ),
            (
                BlocsCapture {
                    source_created_at: Some("t".repeat(MAX_CREATED_AT_BYTES + 1)),
                    ..base.clone()
                },
                Invalid::SourceCreatedAt,
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(value.encode(), Err(expected));
            let text = serde_json::to_string(&value).unwrap();
            assert_eq!(BlocsCapture::decode(&text), Err(expected));
        }
        assert_eq!(
            BlocsCapture::decode(&" ".repeat(MAX_BYTES + 1)),
            Err(Invalid::TooLarge)
        );
        assert_eq!(BlocsCapture::decode("{}"), Err(Invalid::Json));
    }
}
