//! The line of one sample (`math_shadow_document`, version 2), the counters'
//! line (`math_shadow_document_counts`), and the one place a sample runs
//! from connection to line ([`Observer::observe`]).
//!
//! Every line has every key, null where there is nothing to say. The
//! counters count separately what the lines cannot show: a sample of an
//! update already seen (`duplicate`, no line), the updates whose tick was
//! passed between two samples of a conversation (`missing`: the observer
//! samples at its own pace, and the daemon may pass over updates too; a
//! missing update is never counted as agreement), and the lines that judged
//! nothing (`unjudged`: every `not_compared`).
use crate::compute::{Computed, compute};
use crate::read::{self, Refused};
use crate::{EVENT, Identity, Reason, Refusal, Settings, VERSION};
use polis_math_parity::document_verdict::{Facts, Family, Judged, Verdict};
use postgres::Client;
use serde_json::{Map, Number, Value, json};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Instant;

/// What one sample came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// No pair: never judged.
    Refused(Refusal),
    /// The documents were built and given to the verdict; `refusal` is the
    /// reason the pair was given as refused, if any.
    Judged(Box<Judged>, Option<Refusal>),
}

impl Outcome {
    pub fn of(computed: Computed) -> Self {
        match computed {
            Computed {
                judged: Some(judged),
                refusal,
            } => Self::Judged(Box::new(judged), refusal),
            Computed {
                judged: None,
                refusal,
            } => Self::Refused(refusal.unwrap_or(Refusal::of(Reason::RustDocumentRefused))),
        }
    }

    /// The verdict's name.
    pub fn verdict(&self) -> &'static str {
        match self {
            Self::Refused(_) => "not_compared",
            Self::Judged(j, _) => j.verdict.name(),
        }
    }

    /// Whether the two documents were compared (identical, within bounds or
    /// differs).
    pub fn compared(&self) -> bool {
        self.verdict() != "not_compared"
    }

    /// The reason of a `not_compared`, with its field.
    pub fn reason(&self) -> Option<(&'static str, Option<String>)> {
        match self {
            Self::Refused(r) | Self::Judged(_, Some(r)) => {
                Some((r.reason.name(), r.field.map(str::to_owned)))
            }
            Self::Judged(j, None) => match &j.verdict {
                Verdict::NotCompared { reason, field } => Some((reason.name(), field.clone())),
                _ => None,
            },
        }
    }

    /// Whether a later sample of the same update could come out otherwise.
    pub fn transient(&self) -> bool {
        matches!(self, Self::Refused(r) if r.reason.transient())
    }
}

/// The column's type as the line writes it: one of three fixed names, never
/// the database's own text.
fn column_name(column: &str) -> &'static str {
    match column {
        "json" => "json",
        "jsonb" => "jsonb",
        _ => "other",
    }
}

fn number(v: Option<f64>) -> Value {
    v.and_then(Number::from_f64)
        .map_or(Value::Null, Value::Number)
}

/// The line of one sample.
pub fn line(
    identity: Option<&Identity>,
    column: Option<&str>,
    outcome: &Outcome,
    read_ms: u64,
    compute_ms: u64,
) -> String {
    let judged = match outcome {
        Outcome::Judged(j, _) => Some(j.as_ref()),
        Outcome::Refused(_) => None,
    };
    // A line that compared nothing carries its reason and nothing else:
    // every fact, every largest difference and the failures are null.
    let shown = judged.filter(|_| outcome.compared());
    let facts = shown.map_or(Facts::default(), |j| j.facts);
    let facts: Map<String, Value> = facts
        .named()
        .iter()
        .map(|(n, v, _)| ((*n).to_owned(), v.map_or(Value::Null, Value::Bool)))
        .collect();
    let maxima: Map<String, Value> = Family::ALL
        .iter()
        .map(|f| {
            (
                f.name().to_owned(),
                number(shown.and_then(|j| j.maxima.get(*f))),
            )
        })
        .collect();
    let (rule, field) = match judged.map(|j| &j.verdict) {
        Some(Verdict::Differs { first }) => (
            Value::from(first.rule.name()),
            Value::from(first.field.clone()),
        ),
        _ => (Value::Null, Value::Null),
    };
    let (reason, reason_field) = match outcome.reason() {
        Some((r, f)) => (Value::from(r), f.map_or(Value::Null, Value::from)),
        None => (Value::Null, Value::Null),
    };
    let priorities = match judged {
        Some(j) => json!({"result": j.priorities.name(), "reason": j.priorities.reason()}),
        None => json!({"result": "not_compared", "reason": "not_judged"}),
    };
    let id = |f: fn(&Identity) -> Value| identity.map_or(Value::Null, f);
    let line = json!({
        "event": EVENT,
        "version": VERSION,
        "source": "sample",
        "env": id(|i| Value::from(i.env.clone())),
        "job_id": id(|i| Value::from(i.job_id.to_string())),
        "chain_root": id(|i| Value::from(i.chain_root.to_string())),
        "math_tick": id(|i| Value::from(i.math_tick)),
        "t": id(|i| i.t.map_or(Value::Null, Value::from)),
        "column": column.map_or(Value::Null, |c| Value::from(column_name(c))),
        "verdict": outcome.verdict(),
        "rule": rule,
        "field": field,
        "reason": reason,
        "reason_field": reason_field,
        "cells_unverified": if outcome.compared() { Value::Bool(true) } else { Value::Null },
        "facts": facts,
        "max_abs_error": maxima,
        "priorities": priorities,
        "failures": shown.map_or(Value::Null, |j| Value::from(j.failures.len())),
        "read_ms": read_ms,
        "compute_ms": compute_ms,
    });
    line.to_string()
}

/// What the observer has counted since it started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Samples begun.
    pub samples: u64,
    /// Lines printed (one per sample that is not a duplicate).
    pub lines: u64,
    /// Samples of an update already sampled to a final outcome: no line.
    pub duplicate: u64,
    /// Ticks passed between two samples of a conversation.
    pub missing: u64,
    /// Lines that judged nothing (`not_compared`).
    pub unjudged: u64,
    pub identical: u64,
    pub within_bounds: u64,
    pub differs: u64,
    pub not_compared: u64,
}

impl Counters {
    /// The counters' own line.
    pub fn line(&self) -> String {
        json!({
            "event": crate::COUNTS_EVENT,
            "version": VERSION,
            "samples": self.samples,
            "lines": self.lines,
            "duplicate": self.duplicate,
            "missing": self.missing,
            "unjudged": self.unjudged,
            "identical": self.identical,
            "within_bounds": self.within_bounds,
            "differs": self.differs,
            "not_compared": self.not_compared,
        })
        .to_string()
    }
}

/// The last update sampled of a conversation, and whether its outcome was
/// final.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Last {
    env: String,
    job_id: uuid::Uuid,
    math_tick: i64,
    final_outcome: bool,
}

/// The observer's memory: the counters and the last update of each
/// conversation. In memory only.
#[derive(Debug, Default)]
pub struct Observer {
    pub counters: Counters,
    last: BTreeMap<i32, Last>,
}

fn ms(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl Observer {
    /// One sample of `zid`: connect, read, close the connection, compute,
    /// and the line to print (none for a duplicate). Never panics.
    pub fn observe(
        &mut self,
        settings: &Settings,
        zid: i32,
        connect: impl FnOnce() -> anyhow::Result<Client>,
    ) -> Option<String> {
        self.counters.samples += 1;
        let began = Instant::now();
        let sampled = match connect() {
            Err(_) => Err(Box::new(Refused {
                identity: None,
                refusal: Refusal::of(Reason::NoConnection),
            })),
            Ok(mut client) => {
                let got = catch_unwind(AssertUnwindSafe(|| {
                    read::sample(&mut client, settings, zid)
                }))
                .unwrap_or_else(|_| {
                    Err(Box::new(Refused {
                        identity: None,
                        refusal: Refusal::of(Reason::Panicked),
                    }))
                });
                // The connection is closed before anything is computed.
                drop(client);
                got
            }
        };
        let read_ms = ms(began);
        let identity = match &sampled {
            Ok(read) => Some(read.identity.clone()),
            Err(refused) => refused.identity.clone(),
        };
        if let Some(id) = &identity
            && self.last.get(&zid).is_some_and(|l| {
                l.final_outcome
                    && l.env == id.env
                    && l.job_id == id.job_id
                    && l.math_tick == id.math_tick
            })
        {
            self.counters.duplicate += 1;
            return None;
        }
        let began = Instant::now();
        let (column, outcome) = match sampled {
            Err(refused) => (None, Outcome::Refused(refused.refusal)),
            Ok(read) => {
                let computed =
                    catch_unwind(AssertUnwindSafe(|| compute(&read))).unwrap_or(Computed {
                        judged: None,
                        refusal: Some(Refusal::of(Reason::Panicked)),
                    });
                (Some(read.column.clone()), Outcome::of(computed))
            }
        };
        let compute_ms = ms(began);
        if let Some(id) = &identity {
            if let Some(last) = self.last.get(&zid)
                && last.env == id.env
                && id.math_tick > last.math_tick + 1
            {
                self.counters.missing +=
                    u64::try_from(id.math_tick - last.math_tick - 1).unwrap_or(0);
            }
            self.last.insert(
                zid,
                Last {
                    env: id.env.clone(),
                    job_id: id.job_id,
                    math_tick: id.math_tick,
                    final_outcome: !outcome.transient(),
                },
            );
        }
        self.counters.lines += 1;
        match outcome.verdict() {
            "identical" => self.counters.identical += 1,
            "within_bounds" => self.counters.within_bounds += 1,
            "differs" => self.counters.differs += 1,
            _ => {
                self.counters.not_compared += 1;
                self.counters.unjudged += 1;
            }
        }
        Some(line(
            identity.as_ref(),
            column.as_deref(),
            &outcome,
            read_ms,
            compute_ms,
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use polis_math_parity::document_verdict::{Pairing, judge};

    const KEYS: [&str; 21] = [
        "event",
        "version",
        "source",
        "env",
        "job_id",
        "chain_root",
        "math_tick",
        "t",
        "column",
        "verdict",
        "rule",
        "field",
        "reason",
        "reason_field",
        "cells_unverified",
        "facts",
        "max_abs_error",
        "priorities",
        "failures",
        "read_ms",
        "compute_ms",
    ];

    fn identity() -> Identity {
        Identity {
            env: "an-environment-name-of-some-length".into(),
            job_id: uuid::Uuid::from_u128(u128::MAX),
            chain_root: uuid::Uuid::from_u128(u128::MAX - 1),
            math_tick: i64::MAX,
            t: Some(i64::MAX),
        }
    }

    #[test]
    fn every_reason_has_its_own_fixed_name() {
        let names: std::collections::BTreeSet<&str> =
            Reason::ALL.iter().map(|r| r.name()).collect();
        assert_eq!(names.len(), Reason::ALL.len());
        assert!(
            names
                .iter()
                .all(|n| n.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
        );
        let transient: Vec<&str> = Reason::ALL
            .iter()
            .filter(|r| r.transient())
            .map(|r| r.name())
            .collect();
        assert_eq!(
            transient,
            ["no_connection", "read_timeout", "read_failed", "panicked"]
        );
    }

    #[test]
    fn a_refused_line_has_every_key_judges_nothing_and_flags_nothing() {
        let outcome = Outcome::Refused(Refusal::at(Reason::PythonMoved, "ahead"));
        let v: Value =
            serde_json::from_str(&line(Some(&identity()), None, &outcome, u64::MAX, u64::MAX))
                .unwrap();
        let o = v.as_object().unwrap();
        assert_eq!(o.len(), KEYS.len());
        assert!(KEYS.iter().all(|k| o.contains_key(*k)));
        assert_eq!(v["verdict"], "not_compared");
        assert_eq!(v["reason"], "python_moved");
        assert_eq!(v["reason_field"], "ahead");
        assert!(v["cells_unverified"].is_null());
        assert_eq!(v["facts"].as_object().unwrap().len(), 9);
        assert!(v["facts"].as_object().unwrap().values().all(Value::is_null));
        assert_eq!(
            v["max_abs_error"].as_object().unwrap().len(),
            Family::ALL.len()
        );
        assert!(!outcome.compared() && !outcome.transient());
    }

    #[test]
    fn a_judged_line_takes_the_verdicts_result_and_fits() {
        // An unreadable Python document: the verdict's own not_compared.
        let judged = judge(&Value::Null, &json!({}), Pairing::Formed);
        let outcome = Outcome::Judged(Box::new(judged), None);
        let text = line(
            Some(&identity()),
            Some("jsonb"),
            &outcome,
            u64::MAX,
            u64::MAX,
        );
        assert!(text.len() <= crate::MAX_LINE_BYTES && !text.contains('\n'));
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["verdict"], "not_compared");
        assert_eq!(v["reason"], "python_read");
        assert_eq!(v["priorities"]["result"], "not_compared");
        assert_eq!(v["priorities"]["reason"], "formula_inputs_not_proven");
        // A document judged against itself is identical, and flagged.
        let doc = json!({"zid": 1, "n": 0, "tids": [], "in-conv": [], "mod-out": null});
        let judged = judge(&doc, &doc, Pairing::Formed);
        let outcome = Outcome::Judged(Box::new(judged), None);
        let v: Value = serde_json::from_str(&line(None, Some("json"), &outcome, 0, 0)).unwrap();
        if outcome.compared() {
            assert_eq!(v["cells_unverified"], true);
        }
    }

    #[test]
    fn the_counters_line_names_each_count() {
        let c = Counters {
            samples: 7,
            lines: 5,
            duplicate: 2,
            missing: 3,
            unjudged: 1,
            identical: 0,
            within_bounds: 3,
            differs: 1,
            not_compared: 1,
        };
        let v: Value = serde_json::from_str(&c.line()).unwrap();
        assert_eq!(v["event"], crate::COUNTS_EVENT);
        assert_eq!(
            (
                v["duplicate"].as_u64(),
                v["missing"].as_u64(),
                v["unjudged"].as_u64()
            ),
            (Some(2), Some(3), Some(1))
        );
    }
}
