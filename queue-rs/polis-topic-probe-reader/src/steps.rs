//! What a run's own stored output says: the two counts its step lines
//! record, and the receipt Python printed for the manifest it wrote.
//!
//! The step lines are the `delphi_step/1` lines Python prints on its
//! standard output (`delphi/polismath/step_log.py`), as the job daemon stored
//! them for the attempt in `polis_queue_logs`. The counts are read the way
//! the comparison's request defines them: Python's count of the comments it
//! laid out is the `n_comments` of the `umap` step, EVoC's tree count the
//! `n_trees` of the `evoc` step; only a line whose `status` is `ok` counts,
//! and every such line of one step must agree. Every `umap` and `evoc` line,
//! of any status, must name this job and this attempt.
//!
//! The receipt is the one line Python writes to its standard error when it
//! has written the output manifest
//! (`delphi/polismath/job_child/__init__.py`, `write_manifest`):
//! `polis-jobs child: manifest written outcome=<outcome> bytes=<n>
//! sha256=<hex>`, the length and SHA-256 of the manifest's bytes as Python
//! wrote them, before the daemon replaced its two spool descriptors with the
//! sealed batch.

use crate::strict::{self, Bad};
use serde_json::{Map, Value};

/// The step lines' prefix, with its space.
pub const STEP_PREFIX: &str = "delphi_step/1 ";
/// The receipt's prefix.
pub const RECEIPT_PREFIX: &str = "polis-jobs child: manifest written ";
/// More step lines than this, or one longer than [`STEP_LINE_BYTES`], and the
/// counts are `unread` (the job daemon's own bounds for the same lines).
pub const STEP_LINES: usize = 1_024;
pub const STEP_LINE_BYTES: usize = 65_536;

/// A count the run records, or the word that says why the request has none:
/// `absent` (no such `ok` step line), `null` (its value is null),
/// `unrecorded` (the line has no such key), `unreadable` (a step line that
/// is not JSON, a value that is not a whole number in range, two `ok` lines
/// that disagree), `unread` (the step lines are past their bounds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact {
    Recorded(u64),
    Missing(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub python_comments: Fact,
    pub evoc_trees: Fact,
    /// The `fallback` of the `evoc` step's `ok` lines (`delphi/umap_narrative/
    /// numerical_stages.py`): `Some(true)` when Python's EVoC failed and it
    /// clustered with KMeans instead, `Some(false)` when it did not; none
    /// when no `ok` line records it as a boolean, or two disagree.
    pub fell_back: Option<bool>,
    /// Some `ok` line of the `evoc` step records `fallback: true`, whether
    /// or not the others agree: a claim that its layers may not have come
    /// from a forest. With [`Facts::fell_back`] not `Some(true)`, the
    /// fallback is disputed (the lines disagree, or another records no
    /// boolean), and the tree count with it.
    pub fallback_claimed: bool,
}

/// Why the step lines cannot be used at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepRefusal {
    /// A `umap` or `evoc` line names another job or attempt, or none.
    Identity,
    /// A step line names one key twice.
    DuplicateKey,
}

/// The two counts from the step lines (each line without its prefix is given
/// whole, in the order stored).
pub fn facts(lines: &[&str], job_id: &str, attempt_id: &str) -> Result<Facts, StepRefusal> {
    if lines.len() > STEP_LINES || lines.iter().any(|l| l.len() > STEP_LINE_BYTES) {
        return Ok(Facts {
            python_comments: Fact::Missing("unread"),
            evoc_trees: Fact::Missing("unread"),
            fell_back: None,
            fallback_claimed: false,
        });
    }
    let mut unparsed = false;
    let mut steps: Vec<Map<String, Value>> = Vec::new();
    for line in lines {
        match strict::parse(line) {
            Ok(Value::Object(object)) => steps.push(object),
            Ok(_) | Err(Bad::Invalid) => unparsed = true,
            Err(Bad::DuplicateKey) => return Err(StepRefusal::DuplicateKey),
        }
    }
    let counted = |o: &Map<String, Value>| {
        matches!(o.get("step").and_then(Value::as_str), Some("umap" | "evoc"))
    };
    let named = |o: &Map<String, Value>| {
        o.get("job_id").and_then(Value::as_str) == Some(job_id)
            && o.get("attempt_id").and_then(Value::as_str) == Some(attempt_id)
    };
    if steps.iter().any(|o| counted(o) && !named(o)) {
        return Err(StepRefusal::Identity);
    }
    let fact = |step: &str, key: &str, range: std::ops::RangeInclusive<u64>| {
        let value = |o: &Map<String, Value>| match o.get(key) {
            None => Fact::Missing("unrecorded"),
            Some(Value::Null) => Fact::Missing("null"),
            Some(v) => v
                .as_u64()
                .filter(|n| range.contains(n))
                .map_or(Fact::Missing("unreadable"), Fact::Recorded),
        };
        let mut found = steps
            .iter()
            .filter(|o| {
                o.get("step").and_then(Value::as_str) == Some(step)
                    && o.get("status").and_then(Value::as_str) == Some("ok")
            })
            .map(value);
        match found.next() {
            None if unparsed => Fact::Missing("unreadable"),
            None => Fact::Missing("absent"),
            Some(first) if found.all(|other| other == first) => first,
            Some(_) => Fact::Missing("unreadable"),
        }
    };
    let fallbacks: Vec<Option<bool>> = steps
        .iter()
        .filter(|o| {
            o.get("step").and_then(Value::as_str) == Some("evoc")
                && o.get("status").and_then(Value::as_str) == Some("ok")
        })
        .map(|o| o.get("fallback").and_then(Value::as_bool))
        .collect();
    let fell_back = match fallbacks.split_first() {
        Some((Some(first), rest)) if rest.iter().all(|other| *other == Some(*first)) => {
            Some(*first)
        }
        _ => None,
    };
    let fallback_claimed = fallbacks.contains(&Some(true));
    Ok(Facts {
        python_comments: fact("umap", "n_comments", 0..=u64::from(u32::MAX)),
        evoc_trees: fact("evoc", "n_trees", 1..=64),
        fell_back,
        fallback_claimed,
    })
}

/// A receipt: the length and the SHA-256 (lowercase hex) of the manifest
/// Python wrote, for a run that succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub bytes: u64,
    pub sha256: String,
}

/// One receipt line read: `Some(Ok)` a succeeded run's receipt, `Some(Err)`
/// another outcome's or a line of another shape after the prefix, `None`
/// not a receipt line.
fn receipt_of(line: &str) -> Option<Result<Receipt, ()>> {
    let rest = line.strip_prefix(RECEIPT_PREFIX)?;
    let parts: Vec<&str> = rest.split(' ').collect();
    let [outcome, bytes, sha] = parts.as_slice() else {
        return Some(Err(()));
    };
    let (Some("succeeded"), Some(bytes), Some(sha)) = (
        outcome.strip_prefix("outcome="),
        bytes.strip_prefix("bytes="),
        sha.strip_prefix("sha256="),
    ) else {
        return Some(Err(()));
    };
    let ok = !bytes.is_empty()
        && bytes.bytes().all(|b| b.is_ascii_digit())
        && sha.len() == 64
        && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    match (ok, bytes.parse::<u64>()) {
        (true, Ok(n)) => Some(Ok(Receipt {
            bytes: n,
            sha256: sha.to_owned(),
        })),
        _ => Some(Err(())),
    }
}

/// Why no single receipt can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptRefusal {
    /// No succeeded run's receipt on standard error.
    Missing,
    /// More than one receipt line, or one of another shape.
    Ambiguous,
}

/// The one receipt among the attempt's standard error lines.
pub fn receipt(stderr: &[&str]) -> Result<Receipt, ReceiptRefusal> {
    let mut found: Vec<Result<Receipt, ()>> = stderr.iter().filter_map(|l| receipt_of(l)).collect();
    match found.len() {
        0 => Err(ReceiptRefusal::Missing),
        1 => found
            .pop()
            .and_then(Result::ok)
            .ok_or(ReceiptRefusal::Ambiguous),
        _ => Err(ReceiptRefusal::Ambiguous),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOB: &str = "j";
    const ATTEMPT: &str = "a";

    fn line(step: &str, extra: &str) -> String {
        format!(r#"{{"attempt_id":"a","job_id":"j","status":"ok","step":"{step}"{extra}}}"#)
    }

    #[test]
    fn the_two_counts_are_read_from_their_own_steps() {
        let umap = line("umap", r#","n_comments":300"#);
        let evoc = line("evoc", r#","n_comments":300,"n_trees":8"#);
        let f = facts(&[&umap, &evoc], JOB, ATTEMPT);
        assert_eq!(
            f,
            Ok(Facts {
                python_comments: Fact::Recorded(300),
                evoc_trees: Fact::Recorded(8),
                fell_back: None,
                fallback_claimed: false,
            })
        );
    }

    #[test]
    fn the_run_s_own_record_of_a_fallback_is_read_from_its_evoc_lines() {
        let umap = line("umap", r#","n_comments":300"#);
        let of = |lines: &[&str]| facts(lines, JOB, ATTEMPT).map(|f| f.fell_back);
        let yes = line("evoc", r#","fallback":true,"n_trees":8"#);
        let no = line("evoc", r#","fallback":false,"n_trees":8"#);
        assert_eq!(of(&[&umap, &yes]), Ok(Some(true)));
        assert_eq!(of(&[&umap, &no]), Ok(Some(false)));
        // Not recorded, not a boolean, or two that disagree: not known.
        assert_eq!(of(&[&umap, &line("evoc", r#","n_trees":8"#)]), Ok(None));
        assert_eq!(
            of(&[&umap, &line("evoc", r#","fallback":"yes""#)]),
            Ok(None)
        );
        assert_eq!(of(&[&umap, &yes, &no]), Ok(None));
        // A failed line's record does not count.
        let failed = yes.replace(r#""status":"ok""#, r#""status":"failed""#);
        assert_eq!(of(&[&umap, &failed, &no]), Ok(Some(false)));
    }

    #[test]
    fn one_attempt_whose_lines_say_both_is_unknown_and_its_claim_is_kept() {
        let umap = line("umap", r#","n_comments":300"#);
        let facts_of =
            |lines: &[&str]| facts(lines, JOB, ATTEMPT).map(|f| (f.fell_back, f.fallback_claimed));
        let yes = line("evoc", r#","fallback":true,"n_trees":8"#);
        let no = line("evoc", r#","fallback":false,"n_trees":8"#);
        let unrecorded = line("evoc", r#","n_trees":8"#);
        // Both values in one attempt, in either order: not known, and the
        // claim of a fallback is kept.
        assert_eq!(facts_of(&[&umap, &no, &yes]), Ok((None, true)));
        assert_eq!(facts_of(&[&umap, &yes, &no]), Ok((None, true)));
        // A claim beside a line that records none: not known either.
        assert_eq!(facts_of(&[&umap, &yes, &unrecorded]), Ok((None, true)));
        // Agreement: known, and only a fallback is a claim.
        assert_eq!(facts_of(&[&umap, &yes, &yes]), Ok((Some(true), true)));
        assert_eq!(facts_of(&[&umap, &no, &no]), Ok((Some(false), false)));
        assert_eq!(facts_of(&[&umap, &no, &unrecorded]), Ok((None, false)));
    }

    #[test]
    fn a_count_that_is_not_there_says_why() {
        let umap = line("umap", r#","n_comments":300"#);
        let words = [
            (line("evoc", ""), "unrecorded"),
            (line("evoc", r#","n_trees":null"#), "null"),
            (line("evoc", r#","n_trees":0"#), "unreadable"),
            (line("evoc", r#","n_trees":"8""#), "unreadable"),
        ];
        for (evoc, word) in words {
            let f = facts(&[&umap, &evoc], JOB, ATTEMPT);
            assert_eq!(f.map(|f| f.evoc_trees), Ok(Fact::Missing(word)), "{evoc}");
        }
        assert_eq!(
            facts(&[&umap], JOB, ATTEMPT).map(|f| f.evoc_trees),
            Ok(Fact::Missing("absent"))
        );
        let two = [
            line("evoc", r#","n_trees":8"#),
            line("evoc", r#","n_trees":4"#),
        ];
        assert_eq!(
            facts(&[&umap, &two[0], &two[1]], JOB, ATTEMPT).map(|f| f.evoc_trees),
            Ok(Fact::Missing("unreadable"))
        );
        let many: Vec<String> = (0..=STEP_LINES).map(|_| umap.clone()).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(
            facts(&many, JOB, ATTEMPT).map(|f| f.python_comments),
            Ok(Fact::Missing("unread"))
        );
    }

    #[test]
    fn a_step_line_of_another_attempt_or_with_a_key_twice_refuses_the_run() {
        let umap = line("umap", r#","n_comments":300"#);
        let foreign =
            line("evoc", r#","n_trees":8"#).replace(r#""attempt_id":"a""#, r#""attempt_id":"b""#);
        assert_eq!(
            facts(&[&umap, &foreign], JOB, ATTEMPT),
            Err(StepRefusal::Identity)
        );
        let failed_foreign = foreign.replace(r#""status":"ok""#, r#""status":"failed""#);
        assert_eq!(
            facts(&[&umap, &failed_foreign], JOB, ATTEMPT),
            Err(StepRefusal::Identity)
        );
        let twice = line("evoc", r#","n_trees":8,"n_trees":4"#);
        assert_eq!(
            facts(&[&umap, &twice], JOB, ATTEMPT),
            Err(StepRefusal::DuplicateKey)
        );
        // Another step's line need not name the run.
        let other = r#"{"status":"ok","step":"topic_names_call"}"#;
        assert!(facts(&[&umap, other], JOB, ATTEMPT).is_ok());
    }

    #[test]
    fn exactly_one_succeeded_receipt_is_used() {
        let sha = "ab".repeat(32);
        let good = format!("{RECEIPT_PREFIX}outcome=succeeded bytes=812 sha256={sha}");
        assert_eq!(
            receipt(&["other", &good]),
            Ok(Receipt {
                bytes: 812,
                sha256: sha.clone()
            })
        );
        assert_eq!(receipt(&["other"]), Err(ReceiptRefusal::Missing));
        assert_eq!(receipt(&[&good, &good]), Err(ReceiptRefusal::Ambiguous));
        let parked = good.replace("succeeded", "parked");
        assert_eq!(receipt(&[&parked]), Err(ReceiptRefusal::Ambiguous));
        let upper = good.replace("ab", "AB");
        assert_eq!(receipt(&[&upper]), Err(ReceiptRefusal::Ambiguous));
    }
}
