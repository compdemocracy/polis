//! The one line the runner writes to its standard output, for every run:
//! the request's identity, the verdict, the fixed reason when the program's
//! line is not relayed, and the program's line itself, byte for byte, under
//! `observation` when it is.

use crate::line::Identity;
use serde_json::{Map, Value, json};
use std::borrow::Cow;

/// The schema of the runner's line.
pub const SCHEMA: &str = "polis-topic-probe-runner.line/2";

/// Every reason the runner writes beside `not_compared` when the program's
/// line is not relayed.
pub const REASONS: [&str; 10] = [
    // The runtime refused a setting, warned it dropped one, made another, or
    // its inspection gave no evidence of one: the program did not run.
    // `detail` names the setting.
    "isolation_unavailable",
    // The container's name is taken by a container this run did not make:
    // nothing was made, and nothing was touched.
    "name_in_use",
    // The image is not on this host (nothing is pulled).
    "image_unavailable",
    // The runtime's command line failed for another reason, or the
    // container's removal was not confirmed (`detail` `remove`).
    "runtime_failed",
    // The hard time limit passed: the container was removed.
    "time_limit",
    // The container's memory limit ended the program.
    "memory_limit",
    // More than one line's bytes on standard output, or more than the bound
    // on standard error, counted over the whole of each stream: `detail`
    // says which stream.
    "output_over_bound",
    // The program exited with another status than 0.
    "program_failed",
    // The line failed a check. `detail` names the first check.
    "line_inconsistent",
    // A hang-up, interrupt or terminate signal arrived: the container, if
    // one was made, was removed.
    "interrupted",
];

/// One run's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub identity: Identity,
    pub container: String,
    /// The program's line's verdict when it is relayed; otherwise
    /// `not_compared`.
    pub verdict: String,
    /// One of [`REASONS`] when the line is not relayed.
    pub reason: Option<&'static str>,
    /// A fixed word: the setting, the stream or the check; for a field of
    /// the runtime's inspection the runner does not know, `unknown:` and
    /// the field's path.
    pub detail: Option<Cow<'static, str>>,
    pub exit_code: Option<i64>,
    pub oom_killed: Option<bool>,
    /// What the program wrote, in bytes (counted past the bound, never kept).
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    /// The container this run created is gone: removed by its id, and the
    /// runtime then said it has no such container. False when no container
    /// was made.
    pub removed: bool,
    /// The isolation properties proven before the program started
    /// ([`crate::isolation::PROVEN`]); empty when it did not start.
    pub isolation: Vec<&'static str>,
    /// The request directory, and the scratch once it held nothing else,
    /// were removed after the run.
    pub request_cleared: bool,
    pub dur_ms: u64,
    /// The program's line, without its newline, when it is relayed.
    pub observation: Option<Vec<u8>>,
}

impl Report {
    /// A run whose line is not relayed.
    pub fn not_compared(
        identity: &Identity,
        container: &str,
        reason: &'static str,
        detail: Option<&'static str>,
    ) -> Report {
        Report {
            identity: identity.clone(),
            container: container.to_owned(),
            verdict: "not_compared".to_owned(),
            reason: Some(reason),
            detail: detail.map(Cow::Borrowed),
            exit_code: None,
            oom_killed: None,
            stdout_bytes: 0,
            stderr_bytes: 0,
            removed: false,
            isolation: Vec::new(),
            request_cleared: false,
            dur_ms: 0,
            observation: None,
        }
    }

    /// The line, without its newline: one JSON object, its keys in order,
    /// `observation` last and the program's bytes as they were printed.
    pub fn render(&self) -> String {
        let mut fields = Map::new();
        fields.insert("schema".to_owned(), json!(SCHEMA));
        for (key, value) in self.identity.fields() {
            fields.insert(key.to_owned(), json!(value));
        }
        fields.insert("container".to_owned(), json!(self.container));
        fields.insert("verdict".to_owned(), json!(self.verdict));
        fields.insert("reason".to_owned(), json!(self.reason));
        fields.insert("detail".to_owned(), json!(self.detail));
        fields.insert("exit_code".to_owned(), json!(self.exit_code));
        fields.insert("oom_killed".to_owned(), json!(self.oom_killed));
        fields.insert("stdout_bytes".to_owned(), json!(self.stdout_bytes));
        fields.insert("stderr_bytes".to_owned(), json!(self.stderr_bytes));
        fields.insert("removed".to_owned(), json!(self.removed));
        fields.insert("isolation".to_owned(), json!(self.isolation));
        fields.insert("request_cleared".to_owned(), json!(self.request_cleared));
        fields.insert("dur_ms".to_owned(), json!(self.dur_ms));
        let head = Value::Object(fields).to_string();
        let observation = match &self.observation {
            // Checked as one strict JSON object before it is put here.
            Some(bytes) => String::from_utf8_lossy(bytes).into_owned(),
            None => "null".to_owned(),
        };
        format!(
            "{},\"observation\":{observation}}}",
            head.strip_suffix('}').unwrap_or(&head)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        Identity {
            env: "test".to_owned(),
            job_id: "j".to_owned(),
            run_id: "r".to_owned(),
            attempt_id: "a".to_owned(),
        }
    }

    #[test]
    fn the_line_holds_the_program_s_bytes_as_printed() {
        let line = br#"{"b":1,"a":[2.50,3]}"#;
        let report = Report {
            verdict: "equal".to_owned(),
            reason: None,
            detail: None,
            observation: Some(line.to_vec()),
            ..Report::not_compared(&identity(), "c-1", "time_limit", None)
        };
        let text = report.render();
        assert!(
            text.ends_with(r#","observation":{"b":1,"a":[2.50,3]}}"#),
            "{text}"
        );
        let v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => panic!("{e}: {text}"),
        };
        assert_eq!(v["schema"], SCHEMA);
        assert_eq!(v["reason"], Value::Null);
        assert_eq!(v["attempt_id"], "a");
    }

    #[test]
    fn a_line_not_relayed_says_its_fixed_reason() {
        let text = Report::not_compared(
            &identity(),
            "c-1",
            "isolation_unavailable",
            Some("pids-limit"),
        )
        .render();
        let v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => panic!("{e}: {text}"),
        };
        assert_eq!(v["verdict"], "not_compared");
        assert_eq!(v["reason"], "isolation_unavailable");
        assert_eq!(v["detail"], "pids-limit");
        assert_eq!(v["observation"], Value::Null);
        assert!(REASONS.contains(&"isolation_unavailable"));
    }
}
