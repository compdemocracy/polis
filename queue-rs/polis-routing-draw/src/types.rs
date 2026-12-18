//! The inputs and outputs every rule shares: identifiers, counts, frames,
//! extremity, weights, explanations and the refusals.
//!
//! Every public type keeps its fields private and is built only through a
//! constructor that validates it; where a type is read from JSON, the reading
//! goes through the same constructor.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::params::CountPolicy;

/// The largest weight any rule may produce. It keeps a sum of up to
/// `MAX_CANDIDATES` weights finite (2^24 x 1e150 < 1.8e308).
pub const WEIGHT_CEILING: f64 = 1e150;

/// The most candidates one draw accepts (2^24).
pub const MAX_CANDIDATES: usize = 1 << 24;

/// A comment's `tid`. Built from the selectors' `i32` with `try_from`, which
/// refuses a negative id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "i64", into = "u32")]
pub struct CommentId(u32);

impl CommentId {
    pub const fn new(tid: u32) -> Self {
        Self(tid)
    }
    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<i32> for CommentId {
    type Error = Refusal;
    fn try_from(tid: i32) -> Result<Self, Refusal> {
        u32::try_from(tid)
            .map(Self)
            .map_err(|_| Refusal::CommentIdOutOfRange(i64::from(tid)))
    }
}

impl TryFrom<i64> for CommentId {
    type Error = Refusal;
    fn try_from(tid: i64) -> Result<Self, Refusal> {
        u32::try_from(tid)
            .map(Self)
            .map_err(|_| Refusal::CommentIdOutOfRange(tid))
    }
}

impl From<CommentId> for u32 {
    fn from(id: CommentId) -> u32 {
        id.0
    }
}

impl fmt::Display for CommentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An opinion group's id as the math writes it. Ids may be sparse (0, 2, 7):
/// groups are kept in ordered maps, so iteration follows the id and never a
/// position, and every sum over groups is order-independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GroupId(u32);

impl GroupId {
    pub fn new(id: u32) -> Self {
        Self(id)
    }
    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// An opaque identity, supplied by the caller, for where an input came from (a
/// math generation, a tick, a run): 1 to 128 printable ASCII bytes. The crate
/// never interprets it; it carries it into results and receipts so that a
/// replay can say what fed what.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SourceId(String);

impl SourceId {
    pub fn new(id: impl Into<String>) -> Result<Self, Refusal> {
        let id = id.into();
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
            return Err(Refusal::InvalidSourceId);
        }
        Ok(Self(id))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SourceId {
    type Error = Refusal;
    fn try_from(id: String) -> Result<Self, Refusal> {
        Self::new(id)
    }
}

impl From<SourceId> for String {
    fn from(id: SourceId) -> String {
        id.0
    }
}

/// Why a parameter was refused: its name, the value given and the range it
/// must lie in.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamError {
    pub name: &'static str,
    pub value: String,
    pub allowed: &'static str,
}

impl fmt::Display for ParamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "parameter {} = {} is outside {}",
            self.name, self.value, self.allowed
        )
    }
}

impl std::error::Error for ParamError {}

/// Why an input, a parameter set or a rule was refused. Every public function
/// of the crate returns one of these instead of panicking.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    CommentIdOutOfRange(i64),
    InvalidSourceId,
    SeenBelowVotes {
        agreed: u32,
        disagreed: u32,
        seen: u64,
    },
    CountOverflow,
    DuplicateComment(CommentId),
    InvalidExtremity,
    WeightOutOfRange {
        comment: CommentId,
        term: &'static str,
    },
    /// The stored weights are not an object of comment ids, or hold a value
    /// that is not a number, `null` or `false` (the legacy array shape is one).
    UnsupportedLegacyShape(&'static str),
    Param(ParamError),
    UnknownRule {
        asked: String,
        known: Vec<&'static str>,
    },
    /// Malformed JSON, or a canonical parameter form with an unknown, missing
    /// or duplicate key, or a term this version does not know.
    Plain(String),
    /// A group is given twice in a group frame's members.
    DuplicateGroup(GroupId),
    /// A group with no members. A group frame lists only groups that exist.
    EmptyGroup(GroupId),
    /// A cell or a mark names a group that is not among the frame's members.
    UnknownGroup {
        group: GroupId,
        comment: CommentId,
    },
    /// The same (group, comment) cell is given twice.
    DuplicateCell {
        group: GroupId,
        comment: CommentId,
    },
    /// More of a group saw a comment than the group has members.
    SeenAboveMembers {
        group: GroupId,
        comment: CommentId,
    },
    /// The groups' members add up to more than the declared participants.
    MembersAboveParticipants,
    /// Current frames declare different whole-conversation participant totals.
    ParticipantsMismatch,
    /// More participants saw a comment than the conversation has.
    SeenAboveParticipants(CommentId),
    /// Two frames of one tick disagree: the groups' counts for a comment
    /// exceed everyone's in the named field (including `not_seen`).
    FrameInconsistent {
        comment: CommentId,
        field: &'static str,
    },
    /// More marks than votes that could carry one.
    MarksAboveEligible,
    /// Importance inputs that must come from one frame name different sources
    /// or cohorts.
    MarksSourceMismatch,
    /// Marked or eligible-but-unmarked counts exceed a covering aggregate.
    MarksAboveTotal,
    /// Group marks were given without a current group frame of their source.
    GroupMarksWithoutGroups,
    /// A group's eligible votes on a comment exceed the group's members.
    MarksAboveMembers {
        group: GroupId,
        comment: CommentId,
    },
    /// A voter-weight aggregate is not finite, is below its voter count, or
    /// is non-zero with no voters (the comment, or none for the totals).
    InvalidVoterWeight(Option<CommentId>),
    /// The per-comment voter-weight aggregates exceed the conversation's
    /// totals, or leave an impossible residual voter/weight population.
    VoterWeightAboveTotal,
    /// A floor plan was given weights not computed by its base rule with its
    /// base parameters.
    BaseMismatch,
    /// Issue #217 inputs that cannot be: a mark with no marks used, more
    /// marks than votes, more votes than comments, or no comments.
    InvalidVoterMarks,
    /// A term given the other term's kind of inputs.
    TermInputsMismatch,
    /// A term composed twice.
    RepeatedTerm,
    /// A group frame with no groups has no latest counts.
    NoLatestCounts,
    /// Under `base-counts:lag-0` the counts (from the group frame) and the
    /// extremity must name one math update: their sources differ.
    PolicySourceMismatch {
        policy: CountPolicy,
        counts: SourceId,
        extremity: SourceId,
    },
    /// A rule is not defined under the named count policy (every rule has
    /// one fixed policy, or none).
    PolicyNotDefined {
        rule: &'static str,
        policy: CountPolicy,
    },
    /// A count policy name this crate does not know.
    UnknownPolicy {
        asked: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CommentIdOutOfRange(t) => write!(f, "comment id {t} is not a u32"),
            Self::InvalidSourceId => f.write_str("a source id is 1 to 128 printable ASCII bytes"),
            Self::SeenBelowVotes {
                agreed,
                disagreed,
                seen,
            } => write!(
                f,
                "seen {seen} is below agreed {agreed} + disagreed {disagreed}"
            ),
            Self::CountOverflow => f.write_str("a count overflowed"),
            Self::DuplicateComment(id) => write!(f, "comment {id} is given twice"),
            Self::InvalidExtremity => f.write_str("extremity must be finite and not negative"),
            Self::WeightOutOfRange { comment, term } => {
                write!(f, "comment {comment}: the weight left its range at {term}")
            }
            Self::UnsupportedLegacyShape(what) => write!(f, "unsupported stored weights: {what}"),
            Self::Param(e) => e.fmt(f),
            Self::UnknownRule { asked, known } => {
                write!(f, "unknown rule {asked:?}; known: {}", known.join(", "))
            }
            Self::Plain(why) => write!(f, "plain form refused: {why}"),
            Self::DuplicateGroup(g) => write!(f, "group {g} is given twice"),
            Self::EmptyGroup(g) => write!(f, "group {g} has no members"),
            Self::UnknownGroup { group, comment } => {
                write!(f, "comment {comment}: group {group} is not in the frame")
            }
            Self::DuplicateCell { group, comment } => {
                write!(f, "group {group}, comment {comment} is given twice")
            }
            Self::SeenAboveMembers { group, comment } => {
                write!(
                    f,
                    "comment {comment}: group {group} saw it more than its members"
                )
            }
            Self::MembersAboveParticipants => {
                f.write_str("the groups' members exceed the participants")
            }
            Self::ParticipantsMismatch => f.write_str("current participant totals disagree"),
            Self::SeenAboveParticipants(c) => {
                write!(f, "comment {c}: seen by more than the participants")
            }
            Self::FrameInconsistent { comment, field } => {
                write!(
                    f,
                    "comment {comment}: the groups' {field} exceed everyone's"
                )
            }
            Self::MarksAboveEligible => f.write_str("marked exceeds eligible"),
            Self::MarksSourceMismatch => {
                f.write_str("importance inputs name different sources or cohorts")
            }
            Self::MarksAboveTotal => {
                f.write_str("marks or unmarked counts exceed a covering total")
            }
            Self::GroupMarksWithoutGroups => {
                f.write_str("group marks need a current group frame of their source")
            }
            Self::MarksAboveMembers { group, comment } => {
                write!(
                    f,
                    "comment {comment}: group {group}'s eligible votes exceed its members"
                )
            }
            Self::InvalidVoterWeight(Some(c)) => write!(f, "comment {c}: invalid voter weights"),
            Self::InvalidVoterWeight(None) => f.write_str("invalid voter-weight totals"),
            Self::VoterWeightAboveTotal => {
                f.write_str("the voter-weight aggregates do not fit the totals")
            }
            Self::InvalidVoterMarks => f.write_str("impossible issue-217 voter inputs"),
            Self::TermInputsMismatch => f.write_str("a term was given the other term's inputs"),
            Self::RepeatedTerm => f.write_str("a term is composed twice"),
            Self::NoLatestCounts => {
                f.write_str("the group frame has no groups, so it has no latest counts")
            }
            Self::PolicySourceMismatch {
                policy,
                counts,
                extremity,
            } => write!(
                f,
                "under {} the counts and the extremity must come from one update; the groups name {:?} and the extremity {:?}",
                policy.name(),
                counts.as_str(),
                extremity.as_str()
            ),
            Self::PolicyNotDefined { rule, policy } => {
                write!(f, "{rule} is not defined under {}", policy.name())
            }
            Self::UnknownPolicy { asked } => write!(f, "unknown count policy {asked:?}"),
            Self::BaseMismatch => {
                f.write_str("the weights were not computed by the plan's base rule and parameters")
            }
        }
    }
}

impl std::error::Error for Refusal {}

/// Why a draw was refused. A refused draw has no receipt: the caller's own
/// fallback draws, and its receipt names the rule that actually drew.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawRefusal {
    /// The unit is not finite or not in [0, 1).
    UnitOutOfRange,
    Empty,
    DuplicateCandidate(CommentId),
    TooManyCandidates(usize),
    /// A candidate's stored weight is negative, not finite or above
    /// `WEIGHT_CEILING`. Today's read route would draw a finite negative; a
    /// probability cannot be negative, so this rule refuses.
    UnsupportedLegacyWeight(CommentId),
    /// A draw weight given to the shared arithmetic is not finite, negative or
    /// above `WEIGHT_CEILING` (its position in the list).
    InvalidDrawWeight(usize),
    /// The total weight is below 2^-1021, where the arithmetic can fail to
    /// choose anything; refused before drawing.
    TotalBelowNormal,
    /// No running sum exceeded the scaled unit. Proven impossible on the
    /// accepted domain; reported rather than assumed.
    NoInterval,
    /// Every draw weight is zero after donations (`stable-cdf/1`).
    ZeroMass,
    /// `stable-cdf/1`: a positive draw weight below 2^-40 of the total (its
    /// position in the list).
    NumericDegeneracy(usize),
    /// A floor share outside [0, 1).
    InvalidShare,
    /// The candidate is a meta comment excluded by `meta_policy = exclude`;
    /// it has no chance in any lane, and the caller must not pass it.
    ExcludedCandidate(CommentId),
    /// The plan has no facts for this candidate (neither scored nor
    /// unscored); the crate never invents a row for it.
    NeedsBaseline(CommentId),
}

impl fmt::Display for DrawRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnitOutOfRange => f.write_str("the unit must be finite and in [0, 1)"),
            Self::Empty => f.write_str("no candidates"),
            Self::DuplicateCandidate(id) => write!(f, "candidate {id} is given twice"),
            Self::TooManyCandidates(n) => write!(f, "{n} candidates is more than 2^24"),
            Self::UnsupportedLegacyWeight(id) => {
                write!(f, "candidate {id}: stored weight outside [0, 1e150]")
            }
            Self::InvalidDrawWeight(i) => write!(f, "draw weight {i} outside [0, 1e150]"),
            Self::TotalBelowNormal => f.write_str("the total weight is below 2^-1021"),
            Self::NoInterval => f.write_str("no candidate's interval holds the unit"),
            Self::ZeroMass => f.write_str("every draw weight is zero"),
            Self::NumericDegeneracy(i) => {
                write!(
                    f,
                    "draw weight {i} is positive but below 2^-40 of the total"
                )
            }
            Self::InvalidShare => f.write_str("a floor share must be in [0, 1)"),
            Self::ExcludedCandidate(id) => write!(f, "candidate {id} is an excluded meta comment"),
            Self::NeedsBaseline(id) => write!(f, "candidate {id} has no facts in the plan"),
        }
    }
}

impl std::error::Error for DrawRefusal {}

/// The two ticket counts for one comment, shared by every participant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TicketPair {
    early: f64,
    later: f64,
}

impl TicketPair {
    pub fn new(early: f64, later: f64) -> Option<Self> {
        [early, later]
            .into_iter()
            .all(|w| w > 0.0 && w <= WEIGHT_CEILING)
            .then_some(Self { early, later })
    }

    pub fn early(self) -> f64 {
        self.early
    }
    pub fn later(self) -> f64 {
        self.later
    }
}
