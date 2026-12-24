//! The verdict on one update's whole math document: the Python engine's
//! stored document and the Rust's document of the same update in, one of
//! four answers out, with the fixed facts and the largest differences beside
//! it ([`judge`]). A pure function of two JSON values: no database, no file,
//! no clock.
//!
//! **The four answers ([`Verdict`]).**
//! - `identical`: the same keys, the same JSON types, the same array order
//!   and the same values, a float by its binary64 bits (so `-0.0` is not
//!   `0.0`); the order of an object's keys is not read.
//! - `within_bounds`: not identical, and every rule below holds.
//! - `differs`: a rule fails; the verdict names the first failing rule and
//!   its field. A tie (two comments of equal rank in another order, two
//!   clusters with exchanged ids) has no exemption.
//! - `not_compared`: there is no valid pair: a document that cannot be read,
//!   a bounded number that cannot be compared without loss, or a reason the
//!   caller states ([`Pairing::Refused`]: the inputs, the
//!   moderation, the size).
//!
//! **The rules.** Participants, comments, base clusters and groups are
//! matched by their ids.
//! - Groups: every participant of `user-vote-counts` has the same group, or
//!   is unassigned on both sides, in each copy: the groups of
//!   `group-clusters` expanded through the base clusters' members, the groups
//!   of `group_clusters`, and `participant_info` where both documents have it.
//! - Representative comments: each group's `repness` list holds the same
//!   comments in the same order, each with the same direction (`repful-for`)
//!   and the same best-agree marker. The group-informed consensus lists
//!   `consensus.agree` and `consensus.disagree` hold the same comments in the
//!   same order, each list on its own.
//! - Exact: the base clusters' id order, member sets, counts, the groups'
//!   references to them and the vote columns (`votes-base`); every field the
//!   rules below do not name.
//! - Bounds, with P Python's value and R the Rust's, in the document's own
//!   units: `|R - P| <= 1e-6 + 0.01 |P|` ([`AXIS`]) for each axis of `proj`,
//!   of the comment projection, of the base clusters' and both group copies'
//!   centres, each component and each extremity; `1e-6 + 0.0001 |P|`
//!   ([`STATISTIC`]) for the PCA's centre and the floating statistics of the
//!   lists (`repness`, `consensus`, `repness_full`); `1e-9` absolute
//!   ([`CORRELATION`]) for `participant_info`'s group correlations. A
//!   bounded value is read as a number, written as an integer or a float,
//!   and one lossless difference ([`Difference`]) is both what the bound
//!   reads and what its family's largest difference reports. A bounded
//!   number that cannot be held without loss (an integer that is no
//!   binary64 value, such as 2^53 + 1), or that its family cannot hold (a
//!   group correlation outside [-1, 1] by more than the family's own
//!   `1e-9`, or not finite), makes the pair `not_compared`
//!   (`out_of_range`, with its field), never a comparison. Only
//!   these carry a bound: a float of a list that is not one of its named
//!   statistics ([`STATISTICS`]) is exact, as is every other number.
//! - Ids and counts (comment, participant, group and base cluster ids, every
//!   count and tally, the moments) are exact and never bounded: two integers
//!   of one value, or the same integral float on both sides (Python writes
//!   `repness_full`'s `group_id` so at times, and the Rust's writer copies
//!   it). A float against an integer is a difference.
//! - Sets: every list of members and the moderation lists (`in-conv`,
//!   `mod-out`, `mod-in`, `meta-tids`, `moderation`'s three lists of
//!   comments).
//!
//! **Not compared** ([`EXCLUDED`]): `math_tick` and
//! `moderation.mod_out_ptpts`, which the Rust's document is given from
//! Python's; and whether moderation has been applied (`mod-out` null or not),
//! which is given too: a pair whose two documents disagree on it was built
//! from other inputs and is `not_compared` (`moderation_applied`).
//! `comment-priorities` is not judged by the four answers: it has its own
//! result ([`Priorities`]), `not_compared` until the inputs of its formula
//! are proven to both engines.
//!
//! **The facts** ([`Facts`]) are given with every compared answer, each true
//! or false. A `not_compared` carries its reason and nothing else: every
//! fact, every largest difference and the count of failures is null. **The largest absolute
//! difference** of each numeric family ([`Maxima`]) is given at round-trip
//! precision, and is null where the two documents' ids do not align
//! completely in that family. A largest difference of zero does not say the
//! bits are equal: `identical` does.
//!
//! **The field names.** A failure's field is a path written only in the
//! fixed list of the document's own names ([`FIELD_NAMES`]: the top-level
//! names, and the names under `vote_stats`, `moderation`, `pca`,
//! `base-clusters`, each group, each representative comment, each
//! participant of `participant_info`, each vote column, `group-votes`,
//! `consensus` and `repness_full`), and `*` for every other key: an id (of
//! a participant, a comment, a group or a base cluster), a position, or any
//! key the list does not name at that place. No key or text of either
//! document is ever written.
//!
//! **Vote signs.** The documents' tallies are compared as they are written,
//! number for number; no sign is converted or read.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Number, Value};

/// How far the Rust's number may be from Python's: `abs + rel * |python|`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bound {
    pub abs: f64,
    pub rel: f64,
}

impl Bound {
    /// Whether `|rust - python| <= abs + rel * |python|`, the difference
    /// taken exactly ([`Difference`]); never for a number, or a difference,
    /// that is not finite.
    pub fn holds(self, rust: f64, python: f64) -> bool {
        Difference::of(rust, python).is_some_and(|d| d.within(self, python))
    }
}

/// The difference of two finite binary64 values, held without loss: the
/// binary64 nearest to it (`rounded`) and what rounding left out
/// (`error`), so that `a - b == rounded + error` exactly (Knuth's
/// two-sum). One computation gives both the largest difference a
/// family reports (`|rounded|`) and the bound's answer ([`Difference::within`]),
/// which reads the exact difference.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Difference {
    pub rounded: f64,
    pub error: f64,
}

impl Difference {
    /// `a - b`; none when either is not finite or the difference is past
    /// what binary64 holds.
    pub fn of(a: f64, b: f64) -> Option<Self> {
        if !a.is_finite() || !b.is_finite() {
            return None;
        }
        let nb = -b;
        let rounded = a + nb;
        let bv = rounded - a;
        let error = (a - (rounded - bv)) + (nb - bv);
        (rounded.is_finite() && error.is_finite()).then_some(Self { rounded, error })
    }

    /// The largest difference as reported: the binary64 nearest to
    /// `|a - b|`.
    pub fn magnitude(self) -> f64 {
        self.rounded.abs()
    }

    /// Whether the exact `|a - b|` is at most `abs + rel * |python|` (the
    /// bound's own value, as binary64). Rounding to nearest is monotone, so
    /// the exact difference is under the bound when its rounded value is,
    /// over it when its rounded value is, and at the bound's value only when
    /// what rounding left out does not lie past it.
    pub fn within(self, bound: Bound, python: f64) -> bool {
        let limit = bound.abs + bound.rel * python.abs();
        let m = self.magnitude();
        m < limit
            || (m == limit && (self.error == 0.0 || (self.error < 0.0) != (self.rounded < 0.0)))
    }
}

/// Axes, components and extremities.
pub const AXIS: Bound = Bound {
    abs: 1e-6,
    rel: 1e-2,
};
/// The PCA's centre and the lists' floating statistics.
pub const STATISTIC: Bound = Bound {
    abs: 1e-6,
    rel: 1e-4,
};
/// The group correlations.
pub const CORRELATION: Bound = Bound {
    abs: 1e-9,
    rel: 0.0,
};

/// The fields given to the Rust's document from Python's, never compared.
pub const EXCLUDED: [&str; 2] = ["math_tick", "moderation.mod_out_ptpts"];

/// The field with its own result.
pub const PRIORITIES: &str = "comment-priorities";

/// Why two documents are not compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotCompared {
    /// Python's document is not an object, or a part of it the rules align
    /// on cannot be read (the field says which).
    PythonRead,
    /// The Rust's document is not an object.
    RustRead,
    /// The two documents disagree on whether moderation was applied.
    ModerationApplied,
    /// Stated by the caller: Python had not yet read the moderation the
    /// database holds.
    Moderation,
    /// Stated by the caller: the inputs of the two documents are not proven
    /// the same.
    Inputs,
    /// Stated by the caller: a document or its inputs are past a size limit.
    Size,
    /// A number of a bounded family that cannot be compared without loss,
    /// or that the family cannot hold: an integer that is no binary64 value
    /// (2^53 + 1), a difference past what binary64 holds, or a value outside
    /// the family's range ([`Family::range`]: a group correlation outside
    /// [-1, 1] by more than [`CORRELATION`]'s absolute tolerance, or not
    /// finite). The field is where (its path in the fixed names).
    OutOfRange,
}

impl NotCompared {
    pub fn name(self) -> &'static str {
        match self {
            Self::PythonRead => "python_read",
            Self::RustRead => "rust_read",
            Self::ModerationApplied => "moderation_applied",
            Self::Moderation => "moderation",
            Self::Inputs => "inputs",
            Self::Size => "size",
            Self::OutOfRange => "out_of_range",
        }
    }
}

/// What the caller knows of the pair before the documents are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pairing {
    /// The two documents are of the same update, from proven inputs.
    Formed,
    /// There is no valid pair, for this reason: nothing is read or judged,
    /// and every fact, every largest difference and the failures are null.
    Refused(NotCompared),
}

/// The rule a difference fails, in the order they are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// A key one document has and the other has not.
    Keys,
    /// A part of the Rust's document the rules align on cannot be read.
    Shape,
    Groups,
    Repness,
    ConsensusAgree,
    ConsensusDisagree,
    BaseIds,
    BaseMembers,
    BaseCounts,
    BaseReferences,
    VoteColumns,
    Sets,
    AxisBound,
    StatisticBound,
    CorrelationBound,
    Exact,
}

impl Rule {
    pub fn name(self) -> &'static str {
        match self {
            Self::Keys => "keys",
            Self::Shape => "shape",
            Self::Groups => "groups",
            Self::Repness => "repness",
            Self::ConsensusAgree => "consensus_agree",
            Self::ConsensusDisagree => "consensus_disagree",
            Self::BaseIds => "base_ids",
            Self::BaseMembers => "base_members",
            Self::BaseCounts => "base_counts",
            Self::BaseReferences => "base_references",
            Self::VoteColumns => "vote_columns",
            Self::Sets => "sets",
            Self::AxisBound => "axis_bound",
            Self::StatisticBound => "statistic_bound",
            Self::CorrelationBound => "correlation_bound",
            Self::Exact => "exact",
        }
    }
}

/// A failed rule and where. The field is a path of the document's key names;
/// every id and position in it is written `*`, so it carries nothing of the
/// conversation's data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub rule: Rule,
    pub field: String,
}

/// The answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Identical,
    WithinBounds,
    Differs {
        first: Failure,
    },
    NotCompared {
        reason: NotCompared,
        field: Option<String>,
    },
}

impl Verdict {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Identical => "identical",
            Self::WithinBounds => "within_bounds",
            Self::Differs { .. } => "differs",
            Self::NotCompared { .. } => "not_compared",
        }
    }
}

/// The fixed facts: true or false, all null when the pair is not compared.
/// Each is read from the failures found (`Facts::held`): false exactly when
/// a failure of its rule is listed, so no fact can say a comparison held
/// that failed. A failed fact's own comparison is a failure whose field is
/// the fact's own, and for
/// `groups` the field of the copy that failed first (`user-vote-counts`,
/// `group-clusters.members`, `group_clusters.members` or
/// `participant_info.*.group`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// Every participant's group or unassigned status, in each copy.
    pub groups: Option<bool>,
    /// Each group's ordered representative comments, direction and
    /// best-agree marker.
    pub repness: Option<bool>,
    /// `consensus.agree`, in order.
    pub consensus_agree: Option<bool>,
    /// `consensus.disagree`, in order.
    pub consensus_disagree: Option<bool>,
    /// `base-clusters.id`, in order.
    pub base_ids: Option<bool>,
    /// Each base cluster's members, as a set, by id.
    pub base_members: Option<bool>,
    /// Each base cluster's count, by id.
    pub base_counts: Option<bool>,
    /// Each group's base clusters in `group-clusters`, as a set, by id.
    pub base_references: Option<bool>,
    /// `votes-base`, every column exactly.
    pub vote_columns: Option<bool>,
}

impl Facts {
    /// The facts the failures found say: each true exactly when no failure
    /// of its rule is listed, whether the facts' own comparisons or the walk
    /// of the fields found it.
    fn held(failures: &[Failure]) -> Self {
        let holds = |rule: Rule| Some(!failures.iter().any(|f| f.rule == rule));
        Self {
            groups: holds(Rule::Groups),
            repness: holds(Rule::Repness),
            consensus_agree: holds(Rule::ConsensusAgree),
            consensus_disagree: holds(Rule::ConsensusDisagree),
            base_ids: holds(Rule::BaseIds),
            base_members: holds(Rule::BaseMembers),
            base_counts: holds(Rule::BaseCounts),
            base_references: holds(Rule::BaseReferences),
            vote_columns: holds(Rule::VoteColumns),
        }
    }

    /// Each fact with its name, in the order the rules check them.
    pub fn named(&self) -> [(&'static str, Option<bool>, Rule); 9] {
        [
            ("groups", self.groups, Rule::Groups),
            ("repness", self.repness, Rule::Repness),
            (
                "consensus_agree",
                self.consensus_agree,
                Rule::ConsensusAgree,
            ),
            (
                "consensus_disagree",
                self.consensus_disagree,
                Rule::ConsensusDisagree,
            ),
            ("base_ids", self.base_ids, Rule::BaseIds),
            ("base_members", self.base_members, Rule::BaseMembers),
            ("base_counts", self.base_counts, Rule::BaseCounts),
            (
                "base_references",
                self.base_references,
                Rule::BaseReferences,
            ),
            ("vote_columns", self.vote_columns, Rule::VoteColumns),
        ]
    }
}

/// A numeric family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    Proj,
    CommentProjection,
    CommentExtremity,
    Components,
    BaseXy,
    GroupCenters,
    PcaCenter,
    ListStatistics,
    Correlations,
    GroupAwareConsensus,
}

impl Family {
    pub const ALL: [Family; 10] = [
        Family::Proj,
        Family::CommentProjection,
        Family::CommentExtremity,
        Family::Components,
        Family::BaseXy,
        Family::GroupCenters,
        Family::PcaCenter,
        Family::ListStatistics,
        Family::Correlations,
        Family::GroupAwareConsensus,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Proj => "proj",
            Self::CommentProjection => "comment_projection",
            Self::CommentExtremity => "comment_extremity",
            Self::Components => "components",
            Self::BaseXy => "base_xy",
            Self::GroupCenters => "group_centers",
            Self::PcaCenter => "pca_center",
            Self::ListStatistics => "list_statistics",
            Self::Correlations => "correlations",
            Self::GroupAwareConsensus => "group_aware_consensus",
        }
    }

    /// The values a family can hold, where it has a range: a correlation is
    /// in [-1, 1], widened at each end by the family's own absolute
    /// tolerance ([`CORRELATION`]), since a correlation computed in floating
    /// point may pass one by rounding (both engines write
    /// 1.0000000000000002). A value outside it is not compared
    /// ([`NotCompared::OutOfRange`]).
    pub fn range(self) -> Option<(f64, f64)> {
        match self {
            Self::Correlations => Some((-1.0 - CORRELATION.abs, 1.0 + CORRELATION.abs)),
            _ => None,
        }
    }

    /// Whether the family can hold the value: finite, and inside its range
    /// where it has one.
    pub fn can_hold(self, x: f64) -> bool {
        x.is_finite() && self.range().is_none_or(|(lo, hi)| (lo..=hi).contains(&x))
    }
}

/// The largest absolute difference of each family over the numbers the two
/// documents' ids align, integers and floats alike: none where the
/// alignment is not complete (another set of ids, another length, another
/// type, a key on one side only, an integer against a float outside a
/// bounded family), zero where it is complete and holds no number.
#[derive(Clone, Debug, PartialEq)]
pub struct Maxima(pub BTreeMap<Family, Option<f64>>);

impl Maxima {
    fn complete() -> Self {
        Self(Family::ALL.iter().map(|f| (*f, Some(0.0))).collect())
    }

    fn unknown() -> Self {
        Self(Family::ALL.iter().map(|f| (*f, None)).collect())
    }

    pub fn get(&self, family: Family) -> Option<f64> {
        self.0.get(&family).copied().flatten()
    }

    fn lose(&mut self, family: Option<Family>) {
        if let Some(f) = family {
            self.0.insert(f, None);
        }
    }

    fn record(&mut self, family: Option<Family>, error: f64) {
        if let Some(Some(max)) = family.and_then(|f| self.0.get_mut(&f))
            && error > *max
        {
            *max = error;
        }
    }
}

/// The priorities' own result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priorities {
    /// The inputs of the priorities' formula (the group votes of the update
    /// before) are not proven to both engines, so the two are not compared.
    NotCompared,
}

impl Priorities {
    pub fn name(self) -> &'static str {
        "not_compared"
    }

    pub fn reason(self) -> &'static str {
        "formula_inputs_not_proven"
    }
}

/// Everything judged of one pair.
#[derive(Clone, Debug, PartialEq)]
pub struct Judged {
    pub verdict: Verdict,
    pub facts: Facts,
    pub maxima: Maxima,
    pub priorities: Priorities,
    /// Every failure found, in the order the rules are checked; the first is
    /// the verdict's.
    pub failures: Vec<Failure>,
}

impl Judged {
    /// The result as JSON: fixed names, the facts, the largest differences
    /// (each as a JSON number, which serde_json writes at round-trip
    /// precision, or null) and the number of failures. Nothing of the
    /// conversation's data.
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("verdict".into(), self.verdict.name().into());
        match &self.verdict {
            Verdict::Differs { first } => {
                out.insert("rule".into(), first.rule.name().into());
                out.insert("field".into(), first.field.clone().into());
            }
            Verdict::NotCompared { reason, field } => {
                out.insert("reason".into(), reason.name().into());
                if let Some(field) = field {
                    out.insert("field".into(), field.clone().into());
                }
            }
            _ => {}
        }
        let facts: Map<String, Value> = self
            .facts
            .named()
            .iter()
            .map(|(n, v, _)| ((*n).to_owned(), v.map_or(Value::Null, Value::Bool)))
            .collect();
        out.insert("facts".into(), Value::Object(facts));
        let maxima: Map<String, Value> = self
            .maxima
            .0
            .iter()
            .map(|(f, v)| {
                let v = v
                    .and_then(Number::from_f64)
                    .map_or(Value::Null, Value::Number);
                (f.name().to_owned(), v)
            })
            .collect();
        out.insert("max_abs_error".into(), Value::Object(maxima));
        out.insert("priorities".into(), self.priorities.name().into());
        out.insert("priorities_reason".into(), self.priorities.reason().into());
        // A pair not compared has no count of failures.
        let failures = match self.verdict {
            Verdict::NotCompared { .. } => Value::Null,
            _ => self.failures.len().into(),
        };
        out.insert("failures".into(), failures);
        Value::Object(out)
    }
}

/// The top-level keys in the order the Python engine writes them, which is
/// the order the fields are checked in; any other key comes after, by name.
const ORDER: [&str; 30] = [
    "last_updated",
    "participant_count",
    "comment_count",
    "vote_stats",
    "moderation",
    "pca",
    "proj",
    "base-clusters",
    "group-clusters",
    "group_clusters",
    "repness",
    "participant_info",
    "zid",
    "lastVoteTimestamp",
    "lastModTimestamp",
    "tids",
    "n",
    "n-cmts",
    "user-vote-counts",
    "votes-base",
    "group-votes",
    "subgroup-votes",
    "subgroup-repness",
    "group-aware-consensus",
    "in-conv",
    "mod-out",
    "mod-in",
    "meta-tids",
    "consensus",
    "repness_full",
];

/// The top-level lists compared as sets.
const SETS: [&str; 4] = ["in-conv", "mod-out", "mod-in", "meta-tids"];

/// Python's stored document and the Rust's document of the same update.
pub fn judge(python: &Value, rust: &Value, pairing: Pairing) -> Judged {
    // Not compared: the reason, and null for every fact, every largest
    // difference and the failures.
    let unread = |reason, field: Option<&str>| Judged {
        verdict: Verdict::NotCompared {
            reason,
            field: field.map(str::to_owned),
        },
        facts: Facts::default(),
        maxima: Maxima::unknown(),
        priorities: Priorities::NotCompared,
        failures: Vec::new(),
    };
    // A reason the caller states comes before any reading: nothing is read.
    if let Pairing::Refused(reason) = pairing {
        return unread(reason, None);
    }
    let Value::Object(p) = python else {
        return unread(NotCompared::PythonRead, None);
    };
    let Value::Object(r) = rust else {
        return unread(NotCompared::RustRead, None);
    };
    let pr = Parts::read(p);
    if let Some(field) = pr.unreadable().or_else(|| pr.inconsistent()) {
        return unread(NotCompared::PythonRead, Some(field));
    }
    if applied(p) != applied(r) {
        return unread(NotCompared::ModerationApplied, Some("mod-out"));
    }
    let rr = Parts::read(r);
    let (checks, groups_field) = facts(p, r, &pr, &rr);
    let mut walk = Walk {
        failures: Vec::new(),
        maxima: Maxima::complete(),
        refused: None,
    };
    walk.document(r, p, &rr, &pr);
    if let Some(field) = &walk.refused {
        return unread(NotCompared::OutOfRange, Some(field));
    }
    let mut failures = walk.failures;
    // The facts' failures come before the fields', after the keys'.
    let keys = failures.iter().take_while(|f| f.rule == Rule::Keys).count();
    let mut found: Vec<Failure> = Vec::new();
    if let Some(field) = rr.unreadable() {
        found.push(Failure {
            rule: Rule::Shape,
            field: field.to_owned(),
        });
    }
    for (name, holds, rule) in checks.named() {
        if holds == Some(false) {
            // A failed groups fact names the copy that failed.
            let field = if rule == Rule::Groups {
                groups_field
            } else {
                fact_field(name)
            };
            found.push(Failure {
                rule,
                field: field.to_owned(),
            });
        }
    }
    failures.splice(keys..keys, found);
    // Each fact is read from the failures found, whichever comparison found
    // them: false exactly when a failure of its rule is listed.
    let facts = Facts::held(&failures);
    let verdict = match failures.first() {
        Some(first) => Verdict::Differs {
            first: first.clone(),
        },
        None if identical_document(r, p) => Verdict::Identical,
        None => Verdict::WithinBounds,
    };
    Judged {
        verdict,
        facts,
        maxima: walk.maxima,
        priorities: Priorities::NotCompared,
        failures,
    }
}

/// Whether moderation was applied to the update: `mod-out` is there and not
/// null.
fn applied(doc: &Map<String, Value>) -> bool {
    doc.get("mod-out").is_some_and(|v| !v.is_null())
}

fn fact_field(name: &str) -> &'static str {
    match name {
        "repness" => "repness",
        "consensus_agree" => "consensus.agree",
        "consensus_disagree" => "consensus.disagree",
        "base_ids" => "base-clusters.id",
        "base_members" => "base-clusters.members",
        "base_counts" => "base-clusters.count",
        "base_references" => "group-clusters.members",
        _ => "votes-base",
    }
}

// ---- identical ----

/// The same keys, types, array order and values, a float by its bits; the
/// excluded fields and the priorities are not read.
fn identical_document(r: &Map<String, Value>, p: &Map<String, Value>) -> bool {
    let skip = |k: &str| k == "math_tick" || k == PRIORITIES;
    let rk: BTreeSet<&String> = r.keys().filter(|k| !skip(k)).collect();
    let pk: BTreeSet<&String> = p.keys().filter(|k| !skip(k)).collect();
    rk == pk
        && pk.into_iter().all(|k| match (r.get(k), p.get(k)) {
            (Some(Value::Object(a)), Some(Value::Object(b))) if k == "moderation" => {
                let a: Map<String, Value> = a
                    .iter()
                    .filter(|(k, _)| *k != "mod_out_ptpts")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let b: Map<String, Value> = b
                    .iter()
                    .filter(|(k, _)| *k != "mod_out_ptpts")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                identical(&Value::Object(a), &Value::Object(b))
            }
            (Some(a), Some(b)) => identical(a, b),
            _ => false,
        })
}

/// Two values the same in their keys, types, order and values; two floats by
/// their bits.
pub fn identical(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.is_f64(), y.is_f64()) {
            (true, true) => match (x.as_f64(), y.as_f64()) {
                (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
                _ => false,
            },
            (false, false) => integer(x) == integer(y) && integer(x).is_some(),
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| identical(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, x)| y.get(k).is_some_and(|y| identical(x, y)))
        }
        _ => a == b,
    }
}

fn integer(n: &Number) -> Option<i128> {
    n.as_i64()
        .map(i128::from)
        .or_else(|| n.as_u64().map(i128::from))
}

/// Equal in JSON type and value: an integer only an integer of the same
/// value, a float only a float of the same value (as binary64, so `-0.0` is
/// `0.0`), everything else part by part. No value outside a bounded family
/// is compared any other way.
fn exactly(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (integer(x), integer(y)) {
            (Some(x), Some(y)) => x == y,
            (None, None) => matches!((x.as_f64(), y.as_f64()), (Some(x), Some(y)) if x == y),
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| exactly(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, x)| y.get(k).is_some_and(|y| exactly(x, y)))
        }
        _ => a == b,
    }
}

// ---- reading the parts the rules align on ----

/// A part of a document: absent (`Ok(None)`), read, or there and unreadable.
type Part<T> = Result<Option<T>, ()>;

fn part<T>(doc: &Map<String, Value>, key: &str, read: impl Fn(&Value) -> Option<T>) -> Part<T> {
    match doc.get(key) {
        None => Ok(None),
        Some(v) => read(v).map(Some).ok_or(()),
    }
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64()
}

fn ints(v: &Value) -> Option<Vec<i64>> {
    v.as_array()?.iter().map(int).collect()
}

/// A list of integers with no repeat, as a set.
fn id_set(v: &Value) -> Option<BTreeSet<i64>> {
    let list = ints(v)?;
    let set: BTreeSet<i64> = list.iter().copied().collect();
    (set.len() == list.len()).then_some(set)
}

/// The keys of an object as integers, all of them.
fn id_keys(v: &Value) -> Option<BTreeSet<i64>> {
    v.as_object()?.keys().map(|k| k.parse().ok()).collect()
}

/// The base clusters: the document's parallel lists, by position.
#[derive(Clone, Debug, PartialEq)]
struct Base {
    ids: Vec<i64>,
    members: BTreeMap<i64, BTreeSet<i64>>,
    count: BTreeMap<i64, i64>,
}

fn read_base(v: &Value) -> Option<Base> {
    let ids = ints(v.get("id")?)?;
    let members: Vec<BTreeSet<i64>> = v
        .get("members")?
        .as_array()?
        .iter()
        .map(id_set)
        .collect::<Option<_>>()?;
    let count = ints(v.get("count")?)?;
    let n = ids.len();
    let x = v.get("x")?.as_array()?;
    let y = v.get("y")?.as_array()?;
    let numbers = x.iter().chain(y).all(Value::is_number);
    let distinct: BTreeSet<i64> = ids.iter().copied().collect();
    let pids: usize = members.iter().map(BTreeSet::len).sum();
    let union: BTreeSet<i64> = members.iter().flatten().copied().collect();
    (members.len() == n
        && count.len() == n
        && x.len() == n
        && y.len() == n
        && numbers
        && distinct.len() == n
        && union.len() == pids)
        .then(|| Base {
            members: ids.iter().copied().zip(members).collect(),
            count: ids.iter().copied().zip(count).collect(),
            ids,
        })
}

/// A list of groups as id to members; no id twice.
fn read_groups(v: &Value) -> Option<BTreeMap<i64, BTreeSet<i64>>> {
    let list = v.as_array()?;
    let groups: BTreeMap<i64, BTreeSet<i64>> = list
        .iter()
        .map(|g| Some((int(g.get("id")?)?, id_set(g.get("members")?)?)))
        .collect::<Option<_>>()?;
    let centres = list.iter().all(|g| {
        g.get("center")
            .is_none_or(|c| c.as_array().is_some_and(|c| c.iter().all(Value::is_number)))
    });
    (groups.len() == list.len() && centres).then_some(groups)
}

/// `participant_info`: each participant's group, null when unassigned.
fn read_info(v: &Value) -> Option<BTreeMap<i64, Option<i64>>> {
    v.as_object()?
        .iter()
        .map(|(k, i)| {
            let group = match i.as_object()?.get("group") {
                None | Some(Value::Null) => None,
                Some(g) => Some(int(g)?),
            };
            Some((k.parse().ok()?, group))
        })
        .collect()
}

/// One representative comment as the fact reads it.
type Represents = (i64, Value, bool);

fn read_repness(v: &Value) -> Option<BTreeMap<String, Vec<Represents>>> {
    v.as_object()?
        .iter()
        .map(|(g, list)| {
            let list = list
                .as_array()?
                .iter()
                .map(|e| {
                    Some((
                        int(e.get("tid")?)?,
                        e.get("repful-for").cloned().unwrap_or(Value::Null),
                        e.get("best-agree") == Some(&Value::Bool(true)),
                    ))
                })
                .collect::<Option<_>>()?;
            Some((g.clone(), list))
        })
        .collect()
}

/// One of the two group-informed consensus lists (`consensus.agree` or
/// `consensus.disagree`), on its own: absent from `consensus` (`None`),
/// or its comments in order. Each list is read and judged apart, so one
/// list that cannot be read leaves the other's reading as it is.
fn read_consensus_list(v: &Value, list: &str) -> Option<Option<Vec<i64>>> {
    match v.as_object()?.get(list) {
        None => Some(None),
        Some(l) => Some(Some(
            l.as_array()?
                .iter()
                .map(|e| int(e.get("tid")?))
                .collect::<Option<_>>()?,
        )),
    }
}

/// The parts of one document the facts and the aligned rules read.
struct Parts {
    tids: Part<Vec<i64>>,
    roster: Part<BTreeSet<i64>>,
    base: Part<Base>,
    references: Part<BTreeMap<i64, BTreeSet<i64>>>,
    direct: Part<BTreeMap<i64, BTreeSet<i64>>>,
    info: Part<BTreeMap<i64, Option<i64>>>,
    repness: Part<BTreeMap<String, Vec<Represents>>>,
    consensus_agree: Part<Option<Vec<i64>>>,
    consensus_disagree: Part<Option<Vec<i64>>>,
    pca: Part<()>,
}

impl Parts {
    fn read(doc: &Map<String, Value>) -> Self {
        let tids = part(doc, "tids", |v| {
            let t = ints(v)?;
            (t.iter().collect::<BTreeSet<_>>().len() == t.len()).then_some(t)
        });
        let n = tids.as_ref().ok().cloned().flatten().map(|t| t.len());
        Self {
            pca: part(doc, "pca", |v| read_pca(v, n)),
            tids,
            roster: part(doc, "user-vote-counts", id_keys),
            base: part(doc, "base-clusters", read_base),
            references: part(doc, "group-clusters", read_groups),
            direct: part(doc, "group_clusters", read_groups),
            info: part(doc, "participant_info", read_info),
            repness: part(doc, "repness", read_repness),
            consensus_agree: part(doc, "consensus", |v| read_consensus_list(v, "agree")),
            consensus_disagree: part(doc, "consensus", |v| read_consensus_list(v, "disagree")),
        }
    }

    /// The first part that is there and cannot be read.
    fn unreadable(&self) -> Option<&'static str> {
        [
            ("tids", self.tids.is_err()),
            ("pca", self.pca.is_err()),
            ("user-vote-counts", self.roster.is_err()),
            ("base-clusters", self.base.is_err()),
            ("group-clusters", self.references.is_err()),
            ("group_clusters", self.direct.is_err()),
            ("participant_info", self.info.is_err()),
            ("repness", self.repness.is_err()),
            (
                "consensus",
                self.consensus_agree.is_err() || self.consensus_disagree.is_err(),
            ),
        ]
        .into_iter()
        .find_map(|(name, bad)| bad.then_some(name))
    }

    /// Each copy of the groups as participant to group (a participant in no
    /// group is not listed); none when a part it needs cannot be read or a
    /// participant is in two groups.
    fn copies(&self) -> Option<Copies> {
        self.copies_or().ok()
    }

    /// [`Parts::copies`], or the field of the copy that cannot be read.
    fn copies_or(&self) -> Result<Copies, &'static str> {
        let assign = |groups: &BTreeMap<i64, BTreeSet<i64>>,
                      members: &dyn Fn(i64) -> Option<Vec<i64>>| {
            let mut out: BTreeMap<i64, i64> = BTreeMap::new();
            for (g, ids) in groups {
                for id in ids {
                    for pid in members(*id)? {
                        if out.insert(pid, *g).is_some() {
                            return None;
                        }
                    }
                }
            }
            Some(out)
        };
        let base = self.base.as_ref().map_err(|_| "base-clusters.members")?;
        let expanded = match self
            .references
            .as_ref()
            .map_err(|_| "group-clusters.members")?
        {
            None => None,
            Some(groups) => Some(
                assign(groups, &|id| {
                    Some(base.as_ref()?.members.get(&id)?.iter().copied().collect())
                })
                .ok_or("group-clusters.members")?,
            ),
        };
        let direct = match self.direct.as_ref().map_err(|_| "group_clusters.members")? {
            None => None,
            Some(groups) => {
                Some(assign(groups, &|pid| Some(vec![pid])).ok_or("group_clusters.members")?)
            }
        };
        Ok(Copies {
            roster: self
                .roster
                .as_ref()
                .map_err(|_| "user-vote-counts")?
                .clone()
                .unwrap_or_default(),
            expanded,
            direct,
            info: self
                .info
                .as_ref()
                .map_err(|_| "participant_info.*.group")?
                .clone(),
        })
    }

    /// The copy that disagrees with another, or names a participant the
    /// roster does not: Python's document must not.
    fn inconsistent(&self) -> Option<&'static str> {
        let Some(c) = self.copies() else {
            return Some("group-clusters");
        };
        let claimed = c.expanded.iter().chain(&c.direct).flat_map(|m| m.keys());
        if claimed
            .chain(c.info.iter().flat_map(|m| m.keys()))
            .any(|p| !c.roster.contains(p))
        {
            return Some("user-vote-counts");
        }
        if let (Some(e), Some(d)) = (&c.expanded, &c.direct)
            && e != d
        {
            return Some("group_clusters");
        }
        let groups = c.expanded.as_ref().or(c.direct.as_ref());
        if let (Some(info), Some(groups)) = (&c.info, groups)
            && info.iter().any(|(pid, g)| groups.get(pid).copied() != *g)
        {
            return Some("participant_info");
        }
        None
    }
}

/// The copies of the groups in one document.
#[derive(PartialEq)]
struct Copies {
    roster: BTreeSet<i64>,
    expanded: Option<BTreeMap<i64, i64>>,
    direct: Option<BTreeMap<i64, i64>>,
    info: Option<BTreeMap<i64, Option<i64>>>,
}

fn read_pca(v: &Value, n: Option<usize>) -> Option<()> {
    let row = |r: &Value| -> bool {
        r.as_array()
            .is_some_and(|r| r.iter().all(Value::is_number) && n.is_none_or(|n| r.len() == n))
    };
    let rows = |k: &str| -> bool {
        v.get(k)
            .is_none_or(|rows| rows.as_array().is_some_and(|rows| rows.iter().all(row)))
    };
    let flat = |k: &str| v.get(k).is_none_or(row);
    (v.is_object()
        && flat("center")
        && flat("comment-extremity")
        && rows("comps")
        && rows("comment-projection"))
    .then_some(())
}

// ---- the facts ----

/// The facts, and the field of the copy of the groups that failed first
/// (the roster, then the groups of `group-clusters` through the base
/// clusters, then `group_clusters`, then `participant_info`).
fn facts(
    pd: &Map<String, Value>,
    rd: &Map<String, Value>,
    p: &Parts,
    r: &Parts,
) -> (Facts, &'static str) {
    /// Python's part and the Rust's, seen through `f`: equal, or both absent.
    fn by<T, U: PartialEq>(p: &Part<T>, r: &Part<T>, f: impl Fn(&T) -> U) -> Option<bool> {
        Some(match (p, r) {
            (Ok(p), Ok(r)) => p.as_ref().map(&f) == r.as_ref().map(&f),
            _ => false,
        })
    }
    let (groups, groups_field) = match (p.copies(), r.copies_or()) {
        (Some(p), Ok(r)) => {
            let failed = if p.roster != r.roster {
                Some("user-vote-counts")
            } else if p.expanded != r.expanded {
                Some("group-clusters.members")
            } else if p.direct != r.direct {
                Some("group_clusters.members")
            } else if p.info.is_some() && r.info.is_some() && p.info != r.info {
                Some("participant_info.*.group")
            } else {
                None
            };
            (
                Some(failed.is_none()),
                failed.unwrap_or("group_clusters.members"),
            )
        }
        (_, Err(field)) => (Some(false), field),
        // Python's copies are read before this (`Parts::inconsistent`).
        (None, Ok(_)) => (Some(false), "user-vote-counts"),
    };
    // The columns' presence; their values are compared once, by the walk of
    // the fields (`votes-base`, every number an integer, rule
    // `vote_columns`), and the fact is read from what it found.
    let columns = pd.contains_key("votes-base") == rd.contains_key("votes-base");
    let facts = Facts {
        groups,
        repness: by(&p.repness, &r.repness, Clone::clone),
        consensus_agree: by(&p.consensus_agree, &r.consensus_agree, Clone::clone),
        consensus_disagree: by(&p.consensus_disagree, &r.consensus_disagree, Clone::clone),
        base_ids: by(&p.base, &r.base, |b| b.ids.clone()),
        base_members: by(&p.base, &r.base, |b| b.members.clone()),
        base_counts: by(&p.base, &r.base, |b| b.count.clone()),
        base_references: by(&p.references, &r.references, Clone::clone),
        vote_columns: Some(columns),
    };
    (facts, groups_field)
}

// ---- the fields ----

/// How a number is judged.
#[derive(Clone, Copy)]
enum Kind {
    /// An id or a count: two integers of one value. Any other pair, a float
    /// against an integer or a float on both sides among them, is a
    /// difference; the one exception is [`FLOAT_FORM_ID`], where
    /// `float_form` is set and the same integral float on both sides is the
    /// same id. No bound, ever.
    Integer { float_form: bool },
    /// A floating value of a family the design bounds: any two numbers,
    /// integer-valued ones included, by the bound, with the rule it fails;
    /// the difference is recorded in the family.
    Bounded(Bound, Rule),
    /// Any other number: exactly, in JSON type and value (an integer equals
    /// only an integer, a float only a float).
    Exact,
}

/// How the numbers and the other values under a path are judged.
#[derive(Clone, Copy)]
struct Class {
    /// The rule a value fails (a bounded number fails its bound's).
    rule: Rule,
    kind: Kind,
    family: Option<Family>,
}

const EXACT: Class = Class {
    rule: Rule::Exact,
    kind: Kind::Exact,
    family: None,
};

/// The floating statistics of the lists (`repness`, `consensus` and
/// `repness_full`): the only numbers of a list given a bound.
pub const STATISTICS: [&str; 14] = [
    "p-success",
    "p-test",
    "repness",
    "repness-test",
    "pa",
    "pd",
    "pat",
    "pdt",
    "ra",
    "rat",
    "rd",
    "rdt",
    "agree_metric",
    "disagree_metric",
];

/// The ids and counts of the lists' entries.
const LIST_INTEGERS: [&str; 11] = [
    "tid",
    "gid",
    "comment_id",
    "group_id",
    "n-agree",
    "n-success",
    "n-trials",
    "n_agree",
    "na",
    "nd",
    "ns",
];

/// The top-level ids, counts and moments.
const TOP_INTEGERS: [&str; 10] = [
    "last_updated",
    "participant_count",
    "comment_count",
    "zid",
    "lastVoteTimestamp",
    "lastModTimestamp",
    "tids",
    "n",
    "n-cmts",
    "user-vote-counts",
];

/// The one place an id is read in a float's form, and the one exception to
/// "an integer equals only an integer" outside the bounded families: Python
/// itself stores `repness_full.group_repness.*.*.group_id` as an integral
/// float (`0.0`) and the Rust's writer copies it, so the same integral float
/// on both sides is the same id here. A float against an integer is a
/// difference here too, and so is any float of any other id or count.
pub const FLOAT_FORM_ID: [&str; 5] = ["repness_full", "group_repness", "*", "*", "group_id"];

fn classify(path: &[&'static str]) -> Class {
    let at = |i: usize| path.get(i).copied().unwrap_or("");
    let last = path.last().copied().unwrap_or("");
    let integer = |rule| Class {
        rule,
        kind: Kind::Integer { float_form: false },
        family: None,
    };
    let bounded = |bound, rule, family| Class {
        rule: Rule::Exact,
        kind: Kind::Bounded(bound, rule),
        family: Some(family),
    };
    match at(0) {
        "proj" => bounded(AXIS, Rule::AxisBound, Family::Proj),
        "participant_info" if at(2) == "group_correlations" => {
            bounded(CORRELATION, Rule::CorrelationBound, Family::Correlations)
        }
        "participant_info" if at(2) == "group" => integer(Rule::Groups),
        // A participant on one side only: the correlations no longer align.
        "participant_info" if path.len() <= 2 => Class {
            family: Some(Family::Correlations),
            ..EXACT
        },
        "participant_info" if at(2).starts_with("n_") => integer(Rule::Exact),
        list @ ("repness" | "consensus" | "repness_full") => {
            let rule = match (list, at(1), last) {
                ("repness", _, "tid" | "repful-for" | "best-agree") => Rule::Repness,
                ("consensus", "agree", "tid") => Rule::ConsensusAgree,
                ("consensus", "disagree", "tid") => Rule::ConsensusDisagree,
                _ => Rule::Exact,
            };
            let kind = if path.len() > 2 && STATISTICS.contains(&last) {
                Kind::Bounded(STATISTIC, Rule::StatisticBound)
            } else if LIST_INTEGERS.contains(&last)
                || (list, at(1)) == ("repness_full", "comment_ids")
            {
                Kind::Integer {
                    float_form: path == FLOAT_FORM_ID,
                }
            } else {
                Kind::Exact
            };
            Class {
                rule,
                kind,
                family: Some(Family::ListStatistics),
            }
        }
        "votes-base" => integer(Rule::VoteColumns),
        "group-votes" => integer(Rule::Exact),
        "vote_stats" if last.starts_with("n_") => integer(Rule::Exact),
        "group-aware-consensus" => Class {
            family: Some(Family::GroupAwareConsensus),
            ..EXACT
        },
        top if TOP_INTEGERS.contains(&top) => integer(Rule::Exact),
        _ => EXACT,
    }
}

// ---- the field names: the fixed list ----

/// The top-level names of the document.
const TOP_NAMES: [&str; 32] = [
    "last_updated",
    "participant_count",
    "comment_count",
    "vote_stats",
    "moderation",
    "pca",
    "proj",
    "base-clusters",
    "group-clusters",
    "group_clusters",
    "repness",
    "participant_info",
    "zid",
    "lastVoteTimestamp",
    "lastModTimestamp",
    "tids",
    "n",
    "n-cmts",
    "user-vote-counts",
    "votes-base",
    "group-votes",
    "subgroup-votes",
    "subgroup-repness",
    "group-aware-consensus",
    "in-conv",
    "mod-out",
    "mod-in",
    "meta-tids",
    "consensus",
    "repness_full",
    "math_tick",
    "comment-priorities",
];
const VOTE_STATS_NAMES: [&str; 6] = [
    "n_votes",
    "n_agree",
    "n_disagree",
    "n_pass",
    "comment_stats",
    "participant_stats",
];
const VOTE_STATS_ENTRY_NAMES: [&str; 4] = ["n_votes", "n_agree", "n_disagree", "agree_ratio"];
const MODERATION_NAMES: [&str; 4] = ["mod_out_tids", "mod_in_tids", "meta_tids", "mod_out_ptpts"];
const PCA_NAMES: [&str; 4] = ["center", "comps", "comment-projection", "comment-extremity"];
const BASE_NAMES: [&str; 5] = ["id", "members", "x", "y", "count"];
const GROUP_NAMES: [&str; 3] = ["id", "center", "members"];
const REPNESS_ENTRY_NAMES: [&str; 10] = [
    "tid",
    "n-agree",
    "n-success",
    "n-trials",
    "p-success",
    "p-test",
    "repness",
    "repness-test",
    "repful-for",
    "best-agree",
];
const PARTICIPANT_NAMES: [&str; 6] = [
    "group",
    "group_correlations",
    "n_agree",
    "n_disagree",
    "n_pass",
    "n_votes",
];
const COLUMN_NAMES: [&str; 3] = ["A", "D", "S"];
const GROUP_VOTES_NAMES: [&str; 2] = ["n-members", "votes"];
const CONSENSUS_NAMES: [&str; 2] = ["agree", "disagree"];
const CONSENSUS_ENTRY_NAMES: [&str; 5] = ["tid", "n-success", "n-trials", "p-success", "p-test"];
const REPNESS_FULL_NAMES: [&str; 4] = [
    "comment_ids",
    "comment_repness",
    "consensus_comments",
    "group_repness",
];
const COMMENT_REPNESS_NAMES: [&str; 5] = ["tid", "gid", "repness", "pa", "pd"];
const FULL_ENTRY_NAMES: [&str; 18] = [
    "comment_id",
    "group_id",
    "repful",
    "best_agree",
    "n_agree",
    "na",
    "nd",
    "ns",
    "pa",
    "pd",
    "pat",
    "pdt",
    "ra",
    "rd",
    "rat",
    "rdt",
    "agree_metric",
    "disagree_metric",
];

/// The fixed list: every name a field may be written in, besides `*`. A
/// field is a path of these names and `*`; the names come from this list,
/// never from either document, so nothing of a document's own keys or text
/// can reach a field.
pub const FIELD_NAMES: [&[&str]; 16] = [
    &TOP_NAMES,
    &VOTE_STATS_NAMES,
    &VOTE_STATS_ENTRY_NAMES,
    &MODERATION_NAMES,
    &PCA_NAMES,
    &BASE_NAMES,
    &GROUP_NAMES,
    &REPNESS_ENTRY_NAMES,
    &PARTICIPANT_NAMES,
    &COLUMN_NAMES,
    &GROUP_VOTES_NAMES,
    &CONSENSUS_NAMES,
    &CONSENSUS_ENTRY_NAMES,
    &REPNESS_FULL_NAMES,
    &COMMENT_REPNESS_NAMES,
    &FULL_ENTRY_NAMES,
];

/// The names a key may have under `parent` (a path of fixed names and
/// `*`): the document's own names at that place, or none where its keys are
/// ids (participants, comments, groups, base clusters) or anything else.
fn names_under(parent: &[&str]) -> &'static [&'static str] {
    match parent {
        [] => &TOP_NAMES,
        ["vote_stats"] => &VOTE_STATS_NAMES,
        ["vote_stats", "comment_stats" | "participant_stats", "*"] => &VOTE_STATS_ENTRY_NAMES,
        ["moderation"] => &MODERATION_NAMES,
        ["pca"] => &PCA_NAMES,
        ["base-clusters"] => &BASE_NAMES,
        ["group-clusters" | "group_clusters"] | ["group-clusters" | "group_clusters", "*"] => {
            &GROUP_NAMES
        }
        ["repness", "*", "*"] => &REPNESS_ENTRY_NAMES,
        ["participant_info", "*"] => &PARTICIPANT_NAMES,
        ["votes-base", "*"] | ["group-votes", "*", "votes", "*"] => &COLUMN_NAMES,
        ["group-votes", "*"] => &GROUP_VOTES_NAMES,
        ["consensus"] | ["repness_full", "consensus_comments"] => &CONSENSUS_NAMES,
        ["consensus", _, "*"] | ["repness_full", "consensus_comments", _, "*"] => {
            &CONSENSUS_ENTRY_NAMES
        }
        ["repness_full"] => &REPNESS_FULL_NAMES,
        ["repness_full", "comment_repness", "*"] => &COMMENT_REPNESS_NAMES,
        ["repness_full", "group_repness", "*", "*"] => &FULL_ENTRY_NAMES,
        _ => &[],
    }
}

/// A key as a field writes it: the fixed name it is at this place, taken
/// from the fixed list, or `*` for an id, a position or any other key.
fn segment(parent: &[&'static str], key: &str) -> &'static str {
    names_under(parent)
        .iter()
        .copied()
        .find(|name| *name == key)
        .unwrap_or("*")
}

struct Walk {
    failures: Vec<Failure>,
    maxima: Maxima,
    /// The first bounded number that cannot be compared without loss or
    /// that its family cannot hold: the pair is not compared.
    refused: Option<String>,
}

/// A number as binary64 without loss: a finite float as it is, an integer
/// only when it is itself a binary64 value (every integer up to 2^53 in
/// magnitude, and 10^16, but not 2^53 + 1).
fn lossless(n: &Number) -> Option<f64> {
    match integer(n) {
        Some(i) => {
            let f = i as f64;
            (f as i128 == i).then_some(f)
        }
        None => n.as_f64().filter(|x| x.is_finite()),
    }
}

impl Walk {
    fn refuse(&mut self, path: &[&'static str]) {
        if self.refused.is_none() {
            self.refused = Some(path.join("."));
        }
    }

    fn fail(&mut self, rule: Rule, path: &[&'static str]) {
        self.failures.push(Failure {
            rule,
            field: path.join("."),
        });
    }

    fn document(&mut self, r: &Map<String, Value>, p: &Map<String, Value>, rr: &Parts, pr: &Parts) {
        let skip = |k: &str| k == "math_tick" || k == PRIORITIES;
        let mut keys: Vec<&str> = ORDER.to_vec();
        let others: BTreeSet<&str> = r
            .keys()
            .chain(p.keys())
            .map(String::as_str)
            .filter(|k| !ORDER.contains(k))
            .collect();
        keys.extend(others);
        let keys: Vec<&str> = keys.into_iter().filter(|k| !skip(k)).collect();
        // The keys first: a key one side has and the other has not.
        for key in &keys {
            if r.contains_key(*key) != p.contains_key(*key) {
                let path = [segment(&[], key)];
                self.fail(Rule::Keys, &path);
                self.maxima.lose(classify(&path).family);
                match *key {
                    "pca" => {
                        for f in [
                            Family::PcaCenter,
                            Family::Components,
                            Family::CommentProjection,
                            Family::CommentExtremity,
                        ] {
                            self.maxima.lose(Some(f));
                        }
                    }
                    "base-clusters" => self.maxima.lose(Some(Family::BaseXy)),
                    "group-clusters" | "group_clusters" => {
                        self.maxima.lose(Some(Family::GroupCenters))
                    }
                    "consensus" | "repness_full" => self.maxima.lose(Some(Family::ListStatistics)),
                    _ => {}
                }
            }
        }
        for key in keys {
            let (Some(rv), Some(pv)) = (r.get(key), p.get(key)) else {
                continue;
            };
            let mut path = vec![segment(&[], key)];
            match key {
                "pca" => self.pca(rv, pv, rr, pr),
                "base-clusters" => self.base(rv, pv),
                "group-clusters" => self.groups("group-clusters", rv, pv, Rule::BaseReferences),
                "group_clusters" => self.groups("group_clusters", rv, pv, Rule::Groups),
                "moderation" => self.moderation(rv, pv),
                k if SETS.contains(&k) => self.set(&path, rv, pv),
                _ => self.value(&mut path, rv, pv),
            }
        }
    }

    /// Two values under `path`, by the class of each part.
    fn value(&mut self, path: &mut Vec<&'static str>, r: &Value, p: &Value) {
        let class = classify(path);
        match (r, p) {
            (Value::Object(r), Value::Object(p)) => {
                if class.family == Some(Family::ListStatistics)
                    && ["tid", "comment_id", "gid", "group_id"]
                        .iter()
                        .any(|k| r.get(*k) != p.get(*k))
                {
                    // Another comment at this place: the statistics no
                    // longer align by comment.
                    self.maxima.lose(class.family);
                }
                let keys: BTreeSet<&String> = r.keys().chain(p.keys()).collect();
                for key in keys {
                    let name = segment(path, key);
                    path.push(name);
                    match (r.get(key), p.get(key)) {
                        (Some(r), Some(p)) => self.value(path, r, p),
                        _ => {
                            let class = classify(path);
                            self.fail(class.rule, path);
                            self.maxima.lose(class.family);
                        }
                    }
                    path.pop();
                }
            }
            (Value::Array(r), Value::Array(p)) => {
                if r.len() != p.len() {
                    self.fail(class.rule, path);
                    self.maxima.lose(class.family);
                    return;
                }
                path.push("*");
                for (r, p) in r.iter().zip(p) {
                    self.value(path, r, p);
                }
                path.pop();
            }
            (Value::Number(r), Value::Number(p)) => self.number(path, class, r, p),
            _ => {
                if r != p {
                    self.fail(class.rule, path);
                    if std::mem::discriminant(r) != std::mem::discriminant(p) {
                        self.maxima.lose(class.family);
                    }
                }
            }
        }
    }

    fn number(&mut self, path: &[&'static str], class: Class, r: &Number, p: &Number) {
        match class.kind {
            Kind::Integer { float_form } => {
                let holds = match (integer(r), integer(p)) {
                    (Some(a), Some(b)) => a == b,
                    (None, None) if float_form => matches!(
                        (r.as_f64(), p.as_f64()),
                        (Some(a), Some(b)) if a == b && a.fract() == 0.0
                    ),
                    _ => false,
                };
                if !holds {
                    self.fail(class.rule, path);
                }
            }
            Kind::Bounded(bound, rule) => {
                // One lossless difference gives both the family's largest
                // difference and the bound's answer; a number that cannot
                // be held so, or that the family cannot hold, is not
                // compared at all.
                let outside = |x: f64| class.family.is_some_and(|f| !f.can_hold(x));
                let read = match (lossless(r), lossless(p)) {
                    (Some(a), Some(b)) if !outside(a) && !outside(b) => {
                        Difference::of(a, b).map(|d| (d, b))
                    }
                    _ => None,
                };
                let Some((difference, python)) = read else {
                    self.refuse(path);
                    return;
                };
                self.maxima.record(class.family, difference.magnitude());
                if !difference.within(bound, python) {
                    self.fail(rule, path);
                }
            }
            Kind::Exact => {
                // The difference is recorded for integers as for floats; an
                // integer against a float is a difference of type, and the
                // family's largest difference is then unknown.
                let (error, holds) = match (integer(r), integer(p)) {
                    (Some(a), Some(b)) => (Some((a - b).unsigned_abs() as f64), a == b),
                    (None, None) => match (r.as_f64(), p.as_f64()) {
                        (Some(a), Some(b)) => (Some((a - b).abs()), a == b),
                        _ => (None, false),
                    },
                    _ => (None, false),
                };
                match error {
                    Some(error) => self.maxima.record(class.family, error),
                    None => self.maxima.lose(class.family),
                }
                if !holds {
                    self.fail(class.rule, path);
                }
            }
        }
    }

    /// Two numbers by a bound, recorded in a family.
    fn bounded(
        &mut self,
        path: &[&'static str],
        family: Family,
        bound: Bound,
        rule: Rule,
        r: &Value,
        p: &Value,
    ) {
        let class = Class {
            rule: Rule::Exact,
            kind: Kind::Bounded(bound, rule),
            family: Some(family),
        };
        match (r.as_number(), p.as_number()) {
            (Some(r), Some(p)) => self.number(path, class, r, p),
            _ => {
                self.fail(rule, path);
                self.maxima.lose(Some(family));
            }
        }
    }

    /// The PCA: its lists are by comment, matched through each document's own
    /// `tids`.
    fn pca(&mut self, r: &Value, p: &Value, rr: &Parts, pr: &Parts) {
        let families = [
            ("center", Family::PcaCenter, STATISTIC, Rule::StatisticBound),
            (
                "comment-extremity",
                Family::CommentExtremity,
                AXIS,
                Rule::AxisBound,
            ),
            ("comps", Family::Components, AXIS, Rule::AxisBound),
            (
                "comment-projection",
                Family::CommentProjection,
                AXIS,
                Rule::AxisBound,
            ),
        ];
        let lose_all = |w: &mut Self| {
            for (_, f, _, _) in families {
                w.maxima.lose(Some(f));
            }
        };
        let (Some(ro), Some(po)) = (r.as_object(), p.as_object()) else {
            self.fail(Rule::Shape, &["pca"]);
            lose_all(self);
            return;
        };
        if rr.pca.is_err() {
            self.fail(Rule::Shape, &["pca"]);
            lose_all(self);
            return;
        }
        // Comment at position in Python's -> position in the Rust's.
        let empty = Vec::new();
        let rt = rr
            .tids
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .unwrap_or(&empty);
        let pt = pr
            .tids
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .unwrap_or(&empty);
        let at: BTreeMap<i64, usize> = rt.iter().enumerate().map(|(i, t)| (*t, i)).collect();
        let aligned: Option<Vec<usize>> = pt.iter().map(|t| at.get(t).copied()).collect();
        let aligned = aligned.filter(|a| a.len() == rt.len());
        // Python's order of the PCA's keys, then any other by name.
        let named = ["center", "comps", "comment-projection", "comment-extremity"];
        let others: BTreeSet<&str> = ro
            .keys()
            .chain(po.keys())
            .map(String::as_str)
            .filter(|k| !named.contains(k))
            .collect();
        for key in named.into_iter().chain(others) {
            if !ro.contains_key(key) && !po.contains_key(key) {
                continue;
            }
            let path = vec!["pca", segment(&["pca"], key)];
            let (Some(rv), Some(pv)) = (ro.get(key), po.get(key)) else {
                self.fail(Rule::Keys, &path);
                if let Some((_, f, _, _)) = families.iter().find(|(k, ..)| *k == key) {
                    self.maxima.lose(Some(*f));
                }
                continue;
            };
            let Some((_, family, bound, rule)) = families.iter().find(|(k, ..)| *k == key).copied()
            else {
                let mut path = path;
                self.value(&mut path, rv, pv);
                continue;
            };
            let Some(aligned) = &aligned else {
                self.fail(Rule::Exact, &path);
                self.maxima.lose(Some(family));
                continue;
            };
            let rows = |v: &Value| -> Vec<Value> {
                match key {
                    "comps" | "comment-projection" => v.as_array().cloned().unwrap_or_default(),
                    _ => vec![v.clone()],
                }
            };
            let (rrows, prows) = (rows(rv), rows(pv));
            if rrows.len() != prows.len() {
                self.fail(rule, &path);
                self.maxima.lose(Some(family));
                continue;
            }
            for (rrow, prow) in rrows.iter().zip(&prows) {
                let (Some(rrow), Some(prow)) = (rrow.as_array(), prow.as_array()) else {
                    continue;
                };
                for (j, pvalue) in prow.iter().enumerate() {
                    match aligned.get(j).and_then(|i| rrow.get(*i)) {
                        Some(rvalue) => self.bounded(&path, family, bound, rule, rvalue, pvalue),
                        None => {
                            self.fail(rule, &path);
                            self.maxima.lose(Some(family));
                        }
                    }
                }
            }
        }
    }

    /// The base clusters: ids in order, then each cluster by id.
    fn base(&mut self, r: &Value, p: &Value) {
        let path = |k: &'static str| vec!["base-clusters", k];
        let (Some(rb), Some(pb)) = (read_base(r), read_base(p)) else {
            self.fail(Rule::Shape, &path("*"));
            self.maxima.lose(Some(Family::BaseXy));
            return;
        };
        if rb.ids != pb.ids {
            self.fail(Rule::BaseIds, &path("id"));
        }
        let ids: BTreeSet<i64> = pb.ids.iter().copied().collect();
        if rb.ids.iter().copied().collect::<BTreeSet<i64>>() != ids {
            self.fail(Rule::BaseMembers, &path("members"));
            self.maxima.lose(Some(Family::BaseXy));
        }
        if rb.members != pb.members {
            self.fail(Rule::BaseMembers, &path("members"));
        }
        if rb.count != pb.count {
            self.fail(Rule::BaseCounts, &path("count"));
        }
        let position = |b: &Base, id: i64| b.ids.iter().position(|i| *i == id);
        for axis in ["x", "y"] {
            let field = path(axis);
            for (j, id) in pb.ids.iter().enumerate() {
                if let (Some(i), Some(rv), Some(pv)) =
                    (position(&rb, *id), r.get(axis), p.get(axis))
                    && let (Some(rv), Some(pv)) = (rv.get(i), pv.get(j))
                {
                    self.bounded(&field, Family::BaseXy, AXIS, Rule::AxisBound, rv, pv);
                }
            }
        }
        let named = ["id", "members", "x", "y", "count"];
        if let (Some(ro), Some(po)) = (r.as_object(), p.as_object()) {
            let keys: BTreeSet<&String> = ro
                .keys()
                .chain(po.keys())
                .filter(|k| !named.contains(&k.as_str()))
                .collect();
            for key in keys {
                let mut kp = path(segment(&["base-clusters"], key));
                match (ro.get(key), po.get(key)) {
                    (Some(rv), Some(pv)) => self.value(&mut kp, rv, pv),
                    _ => self.fail(Rule::Keys, &kp),
                }
            }
        }
    }

    /// One copy of the groups, by id: members as a set, the centre within
    /// the axis bound, anything else exactly.
    fn groups(&mut self, key: &'static str, r: &Value, p: &Value, members: Rule) {
        let path = |k: &'static str| vec![key, k];
        let by_id = |v: &Value| -> Option<BTreeMap<i64, Map<String, Value>>> {
            v.as_array()?
                .iter()
                .map(|g| Some((int(g.get("id")?)?, g.as_object()?.clone())))
                .collect()
        };
        let (Some(rg), Some(pg), Some(_), Some(_)) =
            (by_id(r), by_id(p), read_groups(r), read_groups(p))
        else {
            self.fail(Rule::Shape, &path("*"));
            self.maxima.lose(Some(Family::GroupCenters));
            return;
        };
        if rg.keys().ne(pg.keys()) {
            self.fail(members, &path("id"));
            self.maxima.lose(Some(Family::GroupCenters));
        }
        for (id, pgroup) in &pg {
            let Some(rgroup) = rg.get(id) else { continue };
            let keys: BTreeSet<&String> = rgroup.keys().chain(pgroup.keys()).collect();
            for k in keys {
                let field = path(segment(&[key], k));
                match (rgroup.get(k), pgroup.get(k)) {
                    (Some(rv), Some(pv)) => match k.as_str() {
                        "id" => {}
                        "members" => {
                            if id_set(rv) != id_set(pv) {
                                self.fail(members, &field);
                            }
                        }
                        "center" => {
                            let (rc, pc) = (rv.as_array(), pv.as_array());
                            match (rc, pc) {
                                (Some(rc), Some(pc)) if rc.len() == pc.len() => {
                                    for (rv, pv) in rc.iter().zip(pc) {
                                        self.bounded(
                                            &field,
                                            Family::GroupCenters,
                                            AXIS,
                                            Rule::AxisBound,
                                            rv,
                                            pv,
                                        );
                                    }
                                }
                                _ => {
                                    self.fail(Rule::AxisBound, &field);
                                    self.maxima.lose(Some(Family::GroupCenters));
                                }
                            }
                        }
                        _ => {
                            let mut field = field;
                            self.value(&mut field, rv, pv);
                        }
                    },
                    _ => {
                        self.fail(Rule::Keys, &field);
                        if k == "center" {
                            self.maxima.lose(Some(Family::GroupCenters));
                        }
                    }
                }
            }
        }
    }

    /// `moderation`: its three lists of comments as sets; the participants'
    /// list is not compared.
    fn moderation(&mut self, r: &Value, p: &Value) {
        let (Some(ro), Some(po)) = (r.as_object(), p.as_object()) else {
            let mut path = vec!["moderation"];
            self.value(&mut path, r, p);
            return;
        };
        let keys: BTreeSet<&String> = ro
            .keys()
            .chain(po.keys())
            .filter(|k| *k != "mod_out_ptpts")
            .collect();
        for key in keys {
            let mut path = vec!["moderation", segment(&["moderation"], key)];
            match (ro.get(key), po.get(key)) {
                (Some(rv), Some(pv)) if key.ends_with("_tids") => self.set(&path, rv, pv),
                (Some(rv), Some(pv)) => self.value(&mut path, rv, pv),
                _ => self.fail(Rule::Keys, &path),
            }
        }
    }

    /// Two lists as sets (with their repeats); anything else exactly.
    fn set(&mut self, path: &[&'static str], r: &Value, p: &Value) {
        let sorted = |v: &Value| -> Option<Vec<i64>> {
            let mut list = ints(v)?;
            list.sort_unstable();
            Some(list)
        };
        let holds = match (sorted(r), sorted(p)) {
            (Some(a), Some(b)) => a == b,
            // A list of ids holds integers only: any other list differs.
            _ if r.is_array() || p.is_array() => false,
            _ => exactly(r, p),
        };
        if !holds {
            self.fail(Rule::Sets, path);
        }
    }
}
