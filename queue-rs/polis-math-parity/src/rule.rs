//! What "equal" means, part by part: a rule table for one output, each rule
//! addressed by a path into the output's JSON value. Format
//! `polis-parity-rules/1`:
//!
//! ```json
//! {"format": "polis-parity-rules/1",
//!  "output": "kmeans",
//!  "default": {"rule": "exact"},
//!  "rules": [
//!    {"path": "/proj/*/*", "rule": "float", "abs": 1e-6, "rel": 1e-4, "relative_to": "larger"},
//!    {"path": "/base_clusters", "rule": "set_of_sets", "members": "members"}]}
//! ```
//!
//! A path is a JSON Pointer (RFC 6901: `/`-separated keys and array
//! indices, `~1` for a `/` in a key, `~0` for a `~`) in which a segment
//! `*` stands for any one key or index. The empty path is the value itself.
//!
//! Which rule judges a part: of the entries whose path has as many segments
//! as the part's and matches it, the most specific (a literal segment beats
//! `*`, the earlier segment first); if none does, the rule that judged the
//! part's parent; at the top, `default`. Two entries with the same path are
//! refused.
//!
//! The rules:
//!
//! Under every rule an array or an object opposite a value of another kind
//! (another container kind or a leaf) is a type difference, before any
//! rule's leaf policy is asked.
//!
//! - `exact`: the same value. Objects have the same keys, arrays the same
//!   length, and every leaf has the same type (null, bool, integer, decimal,
//!   string: `3` and `3.0` differ) and the same value; decimals by their
//!   bits, so `-0.0` and `0.0` differ.
//! - `float`: the same structure and leaf types as `exact`; numbers within
//!   `abs + rel * scale` of each other, where the scale is the larger
//!   magnitude of the two (`larger`, the replay witnesses' rule) or the
//!   Python value's magnitude (`python`, the production comparison's). A
//!   non-finite float is never within.
//! - `set_of_sets`: an array judged as a set of sets: each element is an
//!   array of members (or, with `members`, an object whose `members` key
//!   holds that array); the two sides must hold the same sets, in any order.
//!   Only membership is judged here: ids and anything else the elements
//!   carry are not, so give those their own entry where order is settled.
//! - `tie_aware_order`: an array ordered by a number in each element (`key`,
//!   a pointer into the element; `""` for the element itself). Python's
//!   order is split into runs of exactly equal key; the elements of each run
//!   must be the same on both sides, in any order within the run (a
//!   reordering is reported as a tie, never as a difference), and the order
//!   between runs is exact. Keys are equal as `exact` reads them: integers
//!   by their exact value (never through binary64, where adjacent large
//!   integers become one number), decimals by value, and an integer never
//!   equals a decimal. Elements are matched by their exact value.
//! - `same_leaf_type`: the same structure, and every leaf of the same type;
//!   values are not compared.
//! - `no_non_finite`: the same structure, and no leaf on either side is a
//!   non-finite float; values are not compared.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::recording::{OutputName, RecordingError};

/// The rule table format this crate reads and writes.
pub const RULES_FORMAT: &str = "polis-parity-rules/1";

/// What a float tolerance is relative to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelativeTo {
    /// The larger magnitude of the two values.
    Larger,
    /// The Python value's magnitude.
    Python,
}

/// `|rust - python| <= abs + rel * scale`.
// No deny_unknown_fields: serde does not support it inside a flattened
// entry (`Entry`); the rule table's own keys are still closed.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tolerance {
    pub abs: f64,
    pub rel: f64,
    pub relative_to: RelativeTo,
}

impl Tolerance {
    /// The replay witnesses' tolerance (`chain_witness.rs` in
    /// polis-pca-kmeans): `1e-6 + 1e-4 * max(|rust|, |python|)`.
    pub const REPLAY: Self = Self {
        abs: 1e-6,
        rel: 1e-4,
        relative_to: RelativeTo::Larger,
    };
    /// Production's comparison for iterated geometry (components, centres):
    /// `1e-6 + 1e-2 * |python|`.
    pub const GEOMETRY: Self = Self {
        abs: 1e-6,
        rel: 1e-2,
        relative_to: RelativeTo::Python,
    };
    /// Production's comparison for functions of counts (the PCA centre,
    /// representativeness and consensus statistics): `1e-6 + 1e-4 * |python|`.
    pub const COUNTED: Self = Self {
        abs: 1e-6,
        rel: 1e-4,
        relative_to: RelativeTo::Python,
    };

    /// The largest difference allowed between `rust` and `python`.
    pub fn allowed(&self, rust: f64, python: f64) -> f64 {
        let scale = match self.relative_to {
            RelativeTo::Larger => rust.abs().max(python.abs()),
            RelativeTo::Python => python.abs(),
        };
        self.abs + self.rel * scale
    }

    /// Whether the two are within the tolerance. A value that is not
    /// finite (NaN, either infinity, on either side) is never within: with
    /// `Larger` an infinity would otherwise make the allowance infinite too.
    pub fn within(&self, rust: f64, python: f64) -> bool {
        rust.is_finite()
            && python.is_finite()
            && (rust - python).abs() <= self.allowed(rust, python)
    }

    fn check(&self) -> Result<(), RuleError> {
        let ok = |x: f64| x.is_finite() && x >= 0.0;
        if ok(self.abs) && ok(self.rel) {
            Ok(())
        } else {
            Err(RuleError::Tolerance(format!(
                "abs {} and rel {} must be finite and not negative",
                self.abs, self.rel
            )))
        }
    }
}

/// One rule (module documentation).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum Rule {
    Exact,
    Float(Tolerance),
    SetOfSets {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        members: Option<String>,
    },
    TieAwareOrder {
        key: String,
    },
    SameLeafType,
    NoNonFinite,
}

impl Rule {
    fn check(&self) -> Result<(), RuleError> {
        match self {
            Self::Float(t) => t.check(),
            Self::TieAwareOrder { key } if !(key.is_empty() || key.starts_with('/')) => {
                Err(RuleError::Path(format!(
                    "key {key:?} is not a JSON Pointer into the element"
                )))
            }
            Self::SetOfSets { members: Some(m) } if m.is_empty() => {
                Err(RuleError::Path("members names no key".to_owned()))
            }
            _ => Ok(()),
        }
    }
}

/// One segment of a path pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternSegment {
    /// This key, or this array index written in decimal.
    Literal(String),
    /// Any one key or index.
    Any,
}

/// A path with `*` segments (module documentation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathPattern {
    text: String,
    segments: Vec<PatternSegment>,
}

impl PathPattern {
    pub fn parse(text: &str) -> Result<Self, RuleError> {
        if text.is_empty() {
            return Ok(Self {
                text: String::new(),
                segments: Vec::new(),
            });
        }
        let Some(rest) = text.strip_prefix('/') else {
            return Err(RuleError::Path(format!("{text:?} does not start with '/'")));
        };
        let segments = rest
            .split('/')
            .map(|s| {
                if s == "*" {
                    PatternSegment::Any
                } else {
                    PatternSegment::Literal(s.replace("~1", "/").replace("~0", "~"))
                }
            })
            .collect();
        Ok(Self {
            text: text.to_owned(),
            segments,
        })
    }

    /// The pattern as written.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn segments(&self) -> &[PatternSegment] {
        &self.segments
    }

    /// Whether the pattern matches a path of the same length.
    pub fn matches(&self, path: &[PathSegment]) -> bool {
        self.segments.len() == path.len()
            && self.segments.iter().zip(path).all(|(p, s)| match (p, s) {
                (PatternSegment::Any, _) => true,
                (PatternSegment::Literal(l), PathSegment::Key(k)) => l == k,
                (PatternSegment::Literal(l), PathSegment::Index(i)) => *l == i.to_string(),
            })
    }

    /// Literal segments first: the larger is the more specific.
    fn specificity(&self) -> Vec<bool> {
        self.segments
            .iter()
            .map(|s| matches!(s, PatternSegment::Literal(_)))
            .collect()
    }
}

impl Serialize for PathPattern {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for PathPattern {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// One segment of a concrete path into a JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathSegment {
    Key(String),
    Index(usize),
}

/// A concrete path as a JSON Pointer.
pub fn pointer(path: &[PathSegment]) -> String {
    let mut out = String::new();
    for s in path {
        out.push('/');
        match s {
            PathSegment::Key(k) => out.push_str(&k.replace('~', "~0").replace('/', "~1")),
            PathSegment::Index(i) => out.push_str(&i.to_string()),
        }
    }
    out
}

/// One entry of a rule table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathPattern,
    #[serde(flatten)]
    pub rule: Rule,
}

/// One output's rules.
#[derive(Clone, Debug, PartialEq)]
pub struct RuleTable {
    output: OutputName,
    default: Rule,
    entries: Vec<Entry>,
}

/// Why a rule table was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuleError {
    Json(String),
    Format(String),
    Output(RecordingError),
    Path(String),
    Tolerance(String),
    Duplicate(String),
}

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "the rule table is not JSON of its format: {e}"),
            Self::Format(s) => write!(f, "format {s:?} is not {RULES_FORMAT}"),
            Self::Output(e) => write!(f, "{e}"),
            Self::Path(s) => write!(f, "path: {s}"),
            Self::Tolerance(s) => write!(f, "tolerance: {s}"),
            Self::Duplicate(p) => write!(f, "two entries for the path {p:?}"),
        }
    }
}

impl std::error::Error for RuleError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    format: String,
    output: OutputName,
    default: Rule,
    rules: Vec<Entry>,
}

/// The rule that judges a part, and the field it is reported under: the
/// path of the entry that chose it (`""` for the table's default).
#[derive(Clone, Copy, Debug)]
pub struct Governing<'a> {
    pub rule: &'a Rule,
    pub field: &'a str,
}

impl RuleTable {
    /// An empty table for `output`: every part judged by `default`.
    pub fn new(output: &str, default: Rule) -> Result<Self, RuleError> {
        default.check()?;
        Ok(Self {
            output: OutputName::new(output).map_err(RuleError::Output)?,
            default,
            entries: Vec::new(),
        })
    }

    /// The table with one more entry.
    pub fn with(mut self, path: &str, rule: Rule) -> Result<Self, RuleError> {
        let path = PathPattern::parse(path)?;
        rule.check()?;
        if self.entries.iter().any(|e| e.path == path) {
            return Err(RuleError::Duplicate(path.text));
        }
        self.entries.push(Entry { path, rule });
        Ok(self)
    }

    pub fn output(&self) -> &OutputName {
        &self.output
    }

    pub fn default_rule(&self) -> &Rule {
        &self.default
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Reads a rule table file and checks it.
    pub fn from_json(bytes: &[u8]) -> Result<Self, RuleError> {
        let file: RuleFile =
            serde_json::from_slice(bytes).map_err(|e| RuleError::Json(e.to_string()))?;
        if file.format != RULES_FORMAT {
            return Err(RuleError::Format(file.format));
        }
        let mut table = Self::new(file.output.as_str(), file.default)?;
        for e in file.rules {
            table = table.with(e.path.as_str(), e.rule)?;
        }
        Ok(table)
    }

    /// The rule table file's bytes: one JSON document and a newline.
    pub fn to_json(&self) -> Result<String, RuleError> {
        let file = RuleFile {
            format: RULES_FORMAT.to_owned(),
            output: self.output.clone(),
            default: self.default.clone(),
            rules: self.entries.clone(),
        };
        let mut text = serde_json::to_string(&file).map_err(|e| RuleError::Json(e.to_string()))?;
        text.push('\n');
        Ok(text)
    }

    /// The entry whose path matches `path` most specifically, if any.
    pub fn entry_for(&self, path: &[PathSegment]) -> Option<Governing<'_>> {
        self.entries
            .iter()
            .filter(|e| e.path.matches(path))
            .max_by(|a, b| a.path.specificity().cmp(&b.path.specificity()))
            .map(|e| Governing {
                rule: &e.rule,
                field: e.path.as_str(),
            })
    }

    /// The rule at the top of a value.
    pub fn top(&self) -> Governing<'_> {
        self.entry_for(&[]).unwrap_or(Governing {
            rule: &self.default,
            field: "",
        })
    }
}
