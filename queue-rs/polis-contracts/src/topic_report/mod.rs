//! The topic report of one conversation: the document `polis-topic-report/1`.
//!
//! One document per conversation and Delphi run, of one moment: the topics of
//! the run, the comments participants were shown, the votes on them by
//! opinion group, what the votes say (importance, group-informed consensus,
//! which comments have enough consensus to include, where the groups stand
//! apart), and, where they are written, how the groups differ and each
//! topic's narrative report and collective statement. The votes in the
//! document are the votes its texts were written from.
//!
//! Who makes it, in order:
//!
//! 1. A numbers job reads the run, the groups, the comments and the votes at
//!    one moment ([`Inputs`]) and works the document out
//!    ([`numbers::work_out`]). No text is in it yet; it is whole without any.
//! 2. A groups job writes how the groups differ ([`GroupsText`]), a narrative
//!    job one topic's [`Narrative`], and a statement job one topic's
//!    [`Statement`], each from that document and naming it by its digest
//!    ([`Report::numbers_sha256`]).
//! 3. [`Report::with_texts`] puts the texts into the document they were
//!    written from, and refuses a text written from another.
//!    [`Report::with_texts_that_hold`] leaves such a text out and says so.
//! 4. Whoever serves it takes out the comments held back from readers since
//!    ([`Report::for_reader`]).
//!
//! When the numbers are worked out again later, the texts still name the
//! document they were written from. Serve the newest complete numbers with
//! only their matching texts; older captures remain dated versions.
//!
//! **Votes are counts with names** (`agree`, `disagree`, `pass`), never signed
//! numbers: whoever reads stored votes decodes them with the storage
//! convention ([`crate::votes`] in the contracts crate) before they come here.
//!
//! **Every number follows from the counts.** The document carries the counts
//! and the rule its numbers were worked out with, so [`Report::check`] works
//! them out again and refuses a document whose numbers are not theirs.
//!
//! What it does not say: who voted what. It holds counts by opinion group and
//! no participant.
//!
//! This file needs serde, serde_json and sha2 and nothing else of its crate,
//! so a crate of another workspace can compile it by path, as the topic map's
//! contract is. `serde_json` must have `float_roundtrip` on.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;

pub mod numbers;

/// The document's `schema`. A changed field is a new version, never an edit.
pub const SCHEMA: &str = "polis-topic-report/1";

/// Why inputs, a text or a document is refused, in words for a log. It names
/// topic and comment ids and never a comment's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Invalid {}

pub(crate) fn invalid<T>(why: impl Into<String>) -> Result<T, Invalid> {
    Err(Invalid(why.into()))
}

/// How many people chose each answer (each person's latest vote).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Votes {
    pub agree: u32,
    pub disagree: u32,
    pub pass: u32,
}

impl Votes {
    /// Everyone who voted, a pass included.
    pub fn voters(&self) -> u64 {
        u64::from(self.agree) + u64::from(self.disagree) + u64::from(self.pass)
    }
}

/// The Delphi run the topics are from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub job_id: String,
    /// When the run was created (RFC 3339, UTC).
    pub created_at: Option<String>,
    /// The comment rule the run was made under (`participant_visible/1`).
    pub selection: Option<String>,
    /// The model that named the topics; null when none did.
    pub topic_model: Option<String>,
}

/// The conversation at the moment of the read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    /// The conversation's own title or question, as its owner wrote it.
    pub title: String,
    /// People with at least one vote in the conversation.
    pub participants: u32,
    pub comments: CommentCounts,
    /// The first and the last vote, Unix milliseconds; null with no vote.
    pub first_vote_ms: Option<u64>,
    pub last_vote_ms: Option<u64>,
}

/// How many comments people wrote, and how many of them participants are not
/// shown. The ones they are shown are the document's own ([`Report::comments`]).
/// Together those can be fewer than were submitted: a comment can be inactive
/// or muted, or newer than the run.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommentCounts {
    /// All of the conversation, the owner's own included.
    pub submitted: u32,
    pub moderated_out: u32,
    /// No moderator has looked at them, and participants are shown none until
    /// one does. 0 where a comment is shown without that.
    pub waiting: u32,
}

/// The rule the numbers were worked out with. It is in the document, so an
/// older document still says what its own numbers mean.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// A comment has enough consensus to include when its group-informed
    /// consensus is this much or more, or when that of disagreeing is.
    pub consensus: f64,
    /// And when at least this share of every group voted on it, passes
    /// included.
    pub group_share: f64,
    /// Topics and comments are ordered by importance when at least this many
    /// votes in the whole conversation said important ([`Order`]).
    pub importance_least: u32,
    /// A topic can have a collective statement from this many such comments.
    pub statement_least: u32,
    /// A statement is written from at most this many, the most important.
    pub statement_most: u32,
    /// The first topic in so many gets a narrative report (3: the top third),
    pub narrative_one_in: u32,
    /// but at least this many topics (or all there are),
    pub narrative_least: u32,
    /// and at most this many.
    pub narrative_most: u32,
    /// A group is on a side when its share of agree is clear of one half: the
    /// part of its distribution past one half is under this ([`Side`]). 0.05
    /// is the two ends of a 90% interval.
    pub side_tail: f64,
    /// A group that is on no side is split when the share of agree among its
    /// agrees and disagrees is this near one half, or nearer: 0.1 is 40% to
    /// 60%.
    pub split_within: f64,
    /// How the groups differ is written from at most this many of the comments
    /// they are furthest apart on, besides each group's representative ones.
    pub apart_most: u32,
}

impl Rule {
    /// What the product uses.
    pub const PRODUCT: Self = Self {
        consensus: 0.8,
        group_share: 0.05,
        importance_least: 1,
        statement_least: 3,
        statement_most: 10,
        narrative_one_in: 3,
        narrative_least: 3,
        narrative_most: 10,
        side_tail: 0.05,
        split_within: 0.1,
        apart_most: 40,
    };

    /// How many of `topics` topics get a narrative report.
    pub fn narratives(&self, topics: usize) -> usize {
        topics
            .div_ceil(self.narrative_one_in.max(1) as usize)
            .max(self.narrative_least as usize)
            .min(self.narrative_most as usize)
            .min(topics)
    }
}

/// The math result the opinion groups are from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MathResult {
    /// Its environment and tick, as `math_main` has them.
    pub env: String,
    pub tick: u64,
}

/// Source-table totals from the same snapshot as the captured inputs. These
/// include historical votes and comments held back from participants.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Freshness {
    pub vote_count: u64,
    pub comment_count: u64,
    /// Greatest stored vote creation time, Unix milliseconds; null if none.
    pub newest_vote_created_ms: Option<u64>,
}

/// What the numbers job reads, all at one moment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Inputs {
    pub run: Run,
    /// The moment of the read, Unix milliseconds: everyone's votes, each
    /// group's votes, the importance and the comments' moderation are all of
    /// this moment. Who is in which group, and which comments represent it,
    /// are the math's ([`Inputs::math`]), which may be a little older.
    pub read_at_ms: u64,
    /// The math result the groups are from. Null when it is not known.
    pub math: Option<MathResult>,
    /// Absent in older atoms and when reconstructing inputs from a report.
    /// Keep it out of the numbers document: it describes capture freshness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness: Option<Freshness>,
    pub conversation: Conversation,
    /// The opinion groups, ascending by id.
    pub groups: Vec<GroupInput>,
    /// The comments participants are shown, ascending by id.
    pub comments: Vec<CommentInput>,
    /// The run's topics, in any order.
    pub topics: Vec<TopicInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GroupInput {
    /// The math's group id.
    pub id: u32,
    pub members: u32,
    /// The comments the math chose as most representative of the group (its
    /// `repness`), in its order, those among [`Inputs::comments`] only.
    pub representative: Vec<Representative>,
}

/// A comment that represents a group, and by which answer: agreeing with it
/// or disagreeing with it more than everyone else does.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Representative {
    pub comment: i32,
    pub by: Answer,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Agree,
    Disagree,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommentInput {
    pub id: i32,
    pub text: String,
    /// Everyone's votes, people in no group included.
    pub votes: Votes,
    /// How many of those voters said the comment is important to them.
    pub important: u32,
    /// Each group's votes, in the order of [`Inputs::groups`].
    pub groups: Vec<Votes>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TopicInput {
    /// The layer (0 is the finest) and the cluster of the run.
    pub level: u32,
    pub cluster: u32,
    pub name: String,
    /// Its comments among [`Inputs::comments`], ascending by id.
    pub comments: Vec<i32>,
}

/// The document.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub schema: String,
    pub run: Run,
    /// The moment of the read ([`Inputs::read_at_ms`]).
    pub read_at_ms: u64,
    /// The math result the groups are from ([`Inputs::math`]).
    pub math: Option<MathResult>,
    pub conversation: Conversation,
    pub rule: Rule,
    pub groups: Vec<Group>,
    /// The comments the groups are furthest apart on, furthest first, at most
    /// [`Rule::apart_most`]: by [`Comment::distance`], of those whose
    /// inclusion is `not_enough`, and not one the groups are together on: all
    /// clearly agreeing, all clearly disagreeing, or all leaning the same way
    /// ([`Comment::same_side`]) with none of them clearly on a side. None with
    /// fewer than two groups.
    pub apart: Vec<i32>,
    /// How the groups differ, in words. Absent until it is written.
    pub how_groups_differ: Option<GroupsText>,
    /// What the topics are ordered by.
    pub order: Order,
    pub totals: Totals,
    /// In the report's order, first to last.
    pub topics: Vec<Topic>,
    /// How many comments were taken out of this form of the document since it
    /// was stored ([`Report::for_reader`]). 0 in a stored document.
    pub held_back: u32,
    /// Ascending by id. A comment of no topic is here too.
    pub comments: Vec<Comment>,
}

/// What the topics are ordered by.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// The share of the topic's votes that said important, largest first.
    Importance,
    /// Fewer than [`Rule::importance_least`] votes said important in the whole
    /// conversation: by `consensus_either_way`, largest first. Every
    /// `importance` is null.
    Consensus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: u32,
    /// `A`, `B`, ... in order: the name the texts and the page use.
    pub label: String,
    pub members: u32,
    /// As [`GroupInput::representative`].
    pub representative: Vec<Representative>,
}

/// The whole conversation, over every comment of the document.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Totals {
    pub votes: u64,
    pub important: u64,
    /// `important / votes`; null as [`Topic::importance`].
    pub importance: Option<f64>,
    /// The means over the comments; null with no comment or no group.
    pub consensus: Option<f64>,
    pub consensus_either_way: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    /// `<level>_<cluster>`.
    pub id: String,
    pub level: u32,
    pub cluster: u32,
    pub name: String,
    /// Coarser topics of the run that hold exactly the same comments: one
    /// topic here, under the finest one's id and name.
    pub also: Vec<AlsoNamed>,
    /// The smallest other topic that holds all its comments and more.
    pub inside: Option<String>,
    /// Ascending by id.
    pub comments: Vec<i32>,
    /// The votes on its comments, and how many of them said important.
    pub votes: u64,
    pub important: u64,
    /// `important / votes`, a plain share. Null when the topic has no vote, or
    /// the report is not ordered by importance ([`Order`]).
    pub importance: Option<f64>,
    /// The mean of its comments' group-informed consensus: 1 is all groups
    /// agree, 0 all groups disagree. Null with no group.
    pub consensus: Option<f64>,
    /// The mean of its comments' `consensus_either_way`.
    pub consensus_either_way: Option<f64>,
    /// The comments with enough consensus to include, the one to include
    /// first first: by importance, then by consensus either way, then by
    /// votes. A statement is written from the first
    /// [`Rule::statement_most`] ([`Topic::offered`]).
    pub included: Vec<i32>,
    /// Which texts the rule gives this topic, written yet or not. A text it
    /// does not give is refused.
    pub chosen: Chosen,
    pub narrative: Option<Narrative>,
    pub statement: Option<Statement>,
}

impl Topic {
    /// The comments a collective statement of this topic is written from. In a
    /// stored document: a reader's form has them in [`Statement::offered`].
    pub fn offered(&self, rule: &Rule) -> &[i32] {
        &self.included[..self.included.len().min(rule.statement_most as usize)]
    }

    fn check_narrative(&self, text: &Narrative, numbers_sha256: &str) -> Result<(), Invalid> {
        let at = format!("{} narrative", self.id);
        if text.topic != self.id {
            return invalid(format!("{at}: it is of topic {}", text.topic));
        }
        text.made.check(&at, numbers_sha256)?;
        if !self.chosen.narrative {
            return invalid(format!("{at}: the rule gives this topic none"));
        }
        let own: BTreeSet<i32> = self.comments.iter().copied().collect();
        match &text.lead {
            Some(lead) => lead.check(&at, &own)?,
            None => return invalid(format!("{at}: no lead")),
        }
        if text.paragraphs.is_empty() {
            return invalid(format!("{at}: no paragraph"));
        }
        for paragraph in &text.paragraphs {
            if paragraph.title.trim().is_empty() || paragraph.sentences.is_empty() {
                return invalid(format!("{at}: a paragraph has no title or no sentence"));
            }
            for sentence in &paragraph.sentences {
                sentence.check(&at, &own)?;
            }
        }
        Ok(())
    }

    fn check_statement(
        &self,
        text: &Statement,
        rule: &Rule,
        numbers_sha256: &str,
    ) -> Result<(), Invalid> {
        let at = format!("{} statement", self.id);
        if text.topic != self.id {
            return invalid(format!("{at}: it is of topic {}", text.topic));
        }
        text.made.check(&at, numbers_sha256)?;
        if !self.chosen.statement {
            return invalid(format!("{at}: the rule gives this topic none"));
        }
        if text.offered != self.offered(rule) {
            return invalid(format!(
                "{at}: it was not given the comments the rule offers"
            ));
        }
        if text.sentences.is_empty() {
            return invalid(format!("{at}: no sentence"));
        }
        let offered: BTreeSet<i32> = text.offered.iter().copied().collect();
        for sentence in &text.sentences {
            sentence.check(&at, &offered)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AlsoNamed {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Chosen {
    /// It is among the first topics ([`Rule::narratives`]).
    pub narrative: bool,
    /// And it has enough comments to include ([`Rule::statement_least`]).
    pub statement: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Comment {
    pub id: i32,
    pub text: String,
    pub votes: Votes,
    pub important: u32,
    /// `important` over everyone who voted on it. Null with no voter, or when
    /// the report is not ordered by importance ([`Order`]).
    pub importance: Option<f64>,
    /// Each group's votes, in the order of [`Report::groups`].
    pub groups: Vec<Votes>,
    /// Group-informed consensus ([`numbers::consensus`]): 1 is all groups
    /// agree, 0 all groups disagree, 0.5 in the middle. Null with no group.
    pub consensus: Option<f64>,
    /// The larger of that and the same for disagreeing: all groups
    /// disagreeing is consensus too. From 0.5 to 1.
    pub consensus_either_way: Option<f64>,
    pub inclusion: Inclusion,
    /// Whether every group leans the same way: in every group more agree than
    /// disagree, or in every group more disagree than agree. A group that is
    /// even, or only passed, leans no way. False with fewer than two groups:
    /// one group is not all of them. Only where this is true may a text or a
    /// page say "all groups agree" of a comment, or "all groups disagree":
    /// with three groups or more a comment can have enough consensus while one
    /// group is even or leans the other way.
    pub same_side: bool,
    /// How far apart the groups are: the highest group's share of agree less
    /// the lowest's, the shares being those of `consensus`. Null with no
    /// group, 0 with one.
    pub distance: Option<f64>,
    /// Each group's side, in the order of [`Report::groups`]: what the text on
    /// how the groups differ goes by. Stricter than `same_side`, which only
    /// asks which way a group leans, so a group can lean with all the others
    /// and be on no side.
    pub sides: Vec<Side>,
}

/// What a group did with a comment, as far as its votes can say. A group's
/// share of agree has the distribution Beta(agree + 1, disagree + 1); it is on
/// a side when its 90% interval is wholly on that side of one half
/// ([`Rule::side_tail`]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Agrees,
    Disagrees,
    /// It disagrees, and nobody in it agreed.
    NobodyAgreed,
    /// On no side, and near one half ([`Rule::split_within`]). Only this one
    /// may be written as "split".
    Split,
    /// On no side, and not near one half: it leans, and its votes cannot say
    /// so clearly.
    Neither,
    /// So few agrees and disagrees that the group would be on no side were
    /// they all the same.
    TooFewVotes,
}

impl Side {
    /// Whether the group is clearly on a side.
    pub fn is_clear(self) -> bool {
        matches!(self, Self::Agrees | Self::Disagrees | Self::NobodyAgreed)
    }

    /// Whether a text may claim `claimed` of a group whose side is this one.
    /// A group in which nobody agreed also disagrees, and a split group is on
    /// neither side.
    pub fn bears_out(self, claimed: Self) -> bool {
        self == claimed
            || matches!(
                (self, claimed),
                (Self::NobodyAgreed, Self::Disagrees) | (Self::Split, Self::Neither)
            )
    }
}

/// Whether a comment can be included in a collective statement.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Inclusion {
    /// Enough consensus, on agreeing with it.
    Agree,
    /// Enough consensus, on disagreeing with it: a statement may say its
    /// opposite, never the comment.
    Disagree,
    /// Enough votes from every group, not enough consensus.
    NotEnough,
    /// Some group has too few votes on it to say.
    TooFewVotes,
}

impl Inclusion {
    pub fn included(self) -> bool {
        matches!(self, Self::Agree | Self::Disagree)
    }
}

/// The instructions a text was written with: the same for every topic, and
/// without the data that goes with them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Instructions {
    pub version: String,
    /// The SHA-256 of their text.
    pub sha256: String,
}

/// How a text was generated: one model call of one job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Made {
    pub job_id: String,
    /// Who served the model (`anthropic`, `bedrock`), the model and the
    /// effort: data, never a closed list.
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub instructions: Instructions,
    /// The SHA-256 of the whole request the model was sent.
    pub prompt_sha256: String,
    /// The document it was written from ([`Report::numbers_sha256`]).
    pub numbers_sha256: String,
    pub input_tokens: u64,
    /// Thinking included.
    pub output_tokens: u64,
    /// How many of those were thinking. Null when the provider does not say.
    pub thinking_tokens: Option<u64>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
}

/// How the groups differ, as its job stores it: one model call for all the
/// groups together.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GroupsText {
    /// Every group of the document once, in its order.
    pub groups: Vec<GroupText>,
    /// The comments the model was given ([`Report::groups_offered`]).
    pub offered: Vec<i32>,
    pub made: Made,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GroupText {
    /// The group's label.
    pub group: String,
    /// May be empty for a group there is nothing to say of, not for all.
    pub sentences: Vec<ClaimSentence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClaimSentence {
    pub clauses: Vec<ClaimClause>,
}

/// A part of a sentence about groups, and what it rests on: at least one
/// comment, each once, with what it claims each group did.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClaimClause {
    pub text: String,
    pub claims: Vec<Claim>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    pub comment: i32,
    /// Every group once, in any order. The document refuses a side the votes
    /// do not bear out.
    pub sides: Vec<ClaimedSide>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClaimedSide {
    /// The group's label.
    pub group: String,
    pub side: Side,
}

impl ClaimSentence {
    /// The sentence as it reads, as [`Sentence::text`].
    pub fn text(&self) -> String {
        join(self.clauses.iter().map(|c| c.text.as_str()))
    }

    fn cites(&self, any_of: &BTreeSet<i32>) -> bool {
        self.clauses
            .iter()
            .flat_map(|c| &c.claims)
            .any(|c| any_of.contains(&c.comment))
    }
}

/// The texts of a document ([`Report::with_texts`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Texts {
    pub how_groups_differ: Option<GroupsText>,
    pub narratives: Vec<Narrative>,
    pub statements: Vec<Statement>,
}

/// Which text of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextName {
    HowGroupsDiffer,
    /// Of the topic with this id.
    Narrative(String),
    Statement(String),
}

/// A text left out of a document ([`Report::with_texts_that_hold`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftOut {
    pub text: TextName,
    pub why: Invalid,
}

/// A narrative report of one topic, as its job stores it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Narrative {
    /// The topic's id.
    pub topic: String,
    /// One sentence that says the most important thing. Null only in a
    /// reader's form ([`Report::for_reader`]): one without it is refused in a
    /// stored document.
    pub lead: Option<Sentence>,
    pub paragraphs: Vec<Paragraph>,
    pub made: Made,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Paragraph {
    pub title: String,
    pub sentences: Vec<Sentence>,
}

/// A candidate collective statement of one topic, as its job stores it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Statement {
    /// The topic's id.
    pub topic: String,
    pub sentences: Vec<Sentence>,
    /// The comments the model was given ([`Topic::offered`]), in that order.
    /// Those it used are its citations.
    pub offered: Vec<i32>,
    pub made: Made,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sentence {
    pub clauses: Vec<Clause>,
}

/// A part of a sentence and the comments it rests on: at least one, each once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Clause {
    pub text: String,
    pub citations: Vec<i32>,
}

impl Sentence {
    /// The sentence as it reads: the clauses in order, with a space before
    /// each but the first, unless it begins with one of `, . ; : ! ?`.
    pub fn text(&self) -> String {
        join(self.clauses.iter().map(|c| c.text.as_str()))
    }

    fn cites(&self, any_of: &BTreeSet<i32>) -> bool {
        self.clauses
            .iter()
            .flat_map(|c| &c.citations)
            .any(|id| any_of.contains(id))
    }

    fn check(&self, at: &str, may_cite: &BTreeSet<i32>) -> Result<(), Invalid> {
        if self.clauses.is_empty() {
            return invalid(format!("{at}: a sentence has no clause"));
        }
        for clause in &self.clauses {
            if clause.text.trim().is_empty() {
                return invalid(format!("{at}: a clause has no text"));
            }
            if clause.citations.is_empty() {
                return invalid(format!("{at}: a clause cites no comment"));
            }
            let mut seen = BTreeSet::new();
            for id in &clause.citations {
                if !may_cite.contains(id) {
                    return invalid(format!("{at}: comment {id} may not be cited"));
                }
                if !seen.insert(id) {
                    return invalid(format!("{at}: a clause cites comment {id} twice"));
                }
            }
        }
        Ok(())
    }
}

impl Made {
    fn check(&self, at: &str, numbers_sha256: &str) -> Result<(), Invalid> {
        if self.numbers_sha256 != numbers_sha256 {
            return invalid(format!("{at}: it was written from another document"));
        }
        if !is_sha256(&self.prompt_sha256) || !is_sha256(&self.instructions.sha256) {
            return invalid(format!(
                "{at}: the request's or the instructions' SHA-256 is not one"
            ));
        }
        for (name, value) in [
            ("job_id", &self.job_id),
            ("provider", &self.provider),
            ("model", &self.model),
            ("effort", &self.effort),
            ("the instructions' version", &self.instructions.version),
        ] {
            if value.trim().is_empty() {
                return invalid(format!("{at}: {name} is empty"));
            }
        }
        if self.thinking_tokens > Some(self.output_tokens) {
            return invalid(format!("{at}: more thinking tokens than output tokens"));
        }
        if self.started_at_ms == 0 || self.finished_at_ms < self.started_at_ms {
            return invalid(format!("{at}: it finished before it started"));
        }
        Ok(())
    }
}

fn join<'a>(clauses: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for text in clauses.map(str::trim) {
        if !out.is_empty() && !text.starts_with([',', '.', ';', ':', '!', '?']) {
            out.push(' ');
        }
        out.push_str(text);
    }
    out
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl Report {
    /// The document without its texts: what the numbers job stored.
    pub fn without_texts(&self) -> Self {
        let mut out = self.clone();
        out.how_groups_differ = None;
        for topic in &mut out.topics {
            topic.narrative = None;
            topic.statement = None;
        }
        out
    }

    /// The SHA-256 of the document without its texts, as `serde_json` writes
    /// it: the name a text gives the document it was written from. Adding or
    /// replacing a text does not change it.
    pub fn numbers_sha256(&self) -> Result<String, Invalid> {
        let bytes = serde_json::to_vec(&self.without_texts())
            .map_err(|e| Invalid(format!("the document cannot be written: {e}")))?;
        Ok(Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    /// The inputs this document was worked out from. A topic merged into a
    /// finer one ([`Topic::also`]) comes back as its own topic.
    pub fn inputs(&self) -> Result<Inputs, Invalid> {
        let mut topics = Vec::new();
        for topic in &self.topics {
            topics.push(TopicInput {
                level: topic.level,
                cluster: topic.cluster,
                name: topic.name.clone(),
                comments: topic.comments.clone(),
            });
            for also in &topic.also {
                let Some((level, cluster)) = numbers::parse_topic_id(&also.id) else {
                    return invalid(format!("{}: not a topic id", also.id));
                };
                topics.push(TopicInput {
                    level,
                    cluster,
                    name: also.name.clone(),
                    comments: topic.comments.clone(),
                });
            }
        }
        Ok(Inputs {
            run: self.run.clone(),
            read_at_ms: self.read_at_ms,
            math: self.math.clone(),
            freshness: None,
            conversation: self.conversation.clone(),
            groups: self
                .groups
                .iter()
                .map(|g| GroupInput {
                    id: g.id,
                    members: g.members,
                    representative: g.representative.clone(),
                })
                .collect(),
            comments: self
                .comments
                .iter()
                .map(|c| CommentInput {
                    id: c.id,
                    text: c.text.clone(),
                    votes: c.votes,
                    important: c.important,
                    groups: c.groups.clone(),
                })
                .collect(),
            topics,
        })
    }

    /// The document with these texts in place of any it had, for a job that
    /// must know that its text holds. Each text is checked: its topic is in
    /// the document and is chosen for it, it was written from this document,
    /// every clause cites comments of its topic, a statement was given the
    /// comments the rule offers and cites no other, and what is said of a group
    /// is what its votes say. One that does not hold refuses them all.
    pub fn with_texts(&self, texts: Texts) -> Result<Self, Invalid> {
        let (out, left_out) = self.with_texts_that_hold(texts)?;
        match left_out.into_iter().next() {
            Some(text) => Err(text.why),
            None => Ok(out),
        }
    }

    /// As [`Report::with_texts`], for whoever serves the document: a text that
    /// does not hold is left out, and the others stay. The second part says
    /// which were left out and why. Of two texts for one place, the first that
    /// holds is in. It is an error only when the document cannot be written.
    pub fn with_texts_that_hold(&self, texts: Texts) -> Result<(Self, Vec<LeftOut>), Invalid> {
        let mut out = self.without_texts();
        let sha = out.numbers_sha256()?;
        let mut left_out = Vec::new();
        if let Some(text) = texts.how_groups_differ {
            match out.check_groups_text(&text, &sha) {
                Ok(()) => out.how_groups_differ = Some(text),
                Err(why) => left_out.push(LeftOut {
                    text: TextName::HowGroupsDiffer,
                    why,
                }),
            }
        }
        for narrative in texts.narratives {
            let holds = out.topic(&narrative.topic).and_then(|(i, topic)| {
                if topic.narrative.is_some() {
                    return invalid(format!("{}: two narratives", topic.id));
                }
                topic.check_narrative(&narrative, &sha).map(|()| i)
            });
            match holds {
                Ok(i) => out.topics[i].narrative = Some(narrative),
                Err(why) => left_out.push(LeftOut {
                    text: TextName::Narrative(narrative.topic),
                    why,
                }),
            }
        }
        for statement in texts.statements {
            let holds = out.topic(&statement.topic).and_then(|(i, topic)| {
                if topic.statement.is_some() {
                    return invalid(format!("{}: two statements", topic.id));
                }
                topic
                    .check_statement(&statement, &out.rule, &sha)
                    .map(|()| i)
            });
            match holds {
                Ok(i) => out.topics[i].statement = Some(statement),
                Err(why) => left_out.push(LeftOut {
                    text: TextName::Statement(statement.topic),
                    why,
                }),
            }
        }
        Ok((out, left_out))
    }

    /// The form a reader gets when comments of the stored document are held
    /// back now (moderated out since, say). The comment goes, with its words
    /// and its votes, and its id goes from every list. Every sentence that
    /// cites it goes. A narrative's paragraph goes whole when one of its
    /// sentences does: its title, which cites nothing, can be about that
    /// comment, and the sentences after it can lean on it. A text with nothing
    /// left is null. [`Report::held_back`] counts the comments taken out.
    ///
    /// Everything else stays as it was stored: the numbers, the topics and
    /// their order, and which document a text says it was written from. So the
    /// totals still count the held back comments, which
    /// [`CommentCounts::moderated_out`] does not, a topic can have no comment
    /// left, and a narrative can have no lead.
    ///
    /// Once a comment is out, this form is not for [`Report::check`] or
    /// [`Report::with_texts`]: put the texts in first.
    pub fn for_reader(&self, held_back: &BTreeSet<i32>) -> Self {
        let mut out = self.clone();
        let stays = |id: &i32| !held_back.contains(id);
        out.comments.retain(|c| stays(&c.id));
        out.held_back += (self.comments.len() - out.comments.len()) as u32;
        out.apart.retain(stays);
        for group in &mut out.groups {
            group.representative.retain(|r| stays(&r.comment));
        }
        if let Some(text) = &mut out.how_groups_differ {
            text.offered.retain(stays);
            for group in &mut text.groups {
                group.sentences.retain(|s| !s.cites(held_back));
            }
            if text.groups.iter().all(|g| g.sentences.is_empty()) {
                out.how_groups_differ = None;
            }
        }
        for topic in &mut out.topics {
            topic.comments.retain(stays);
            topic.included.retain(stays);
            if let Some(text) = &mut topic.narrative {
                text.lead = text.lead.take().filter(|s| !s.cites(held_back));
                text.paragraphs
                    .retain(|p| !p.sentences.iter().any(|s| s.cites(held_back)));
                if text.lead.is_none() && text.paragraphs.is_empty() {
                    topic.narrative = None;
                }
            }
            if let Some(text) = &mut topic.statement {
                text.offered.retain(stays);
                text.sentences.retain(|s| !s.cites(held_back));
                if text.sentences.is_empty() {
                    topic.statement = None;
                }
            }
        }
        out
    }

    /// The comments how the groups differ is written from: each group's
    /// representative ones, then the ones the groups are furthest apart on,
    /// each once.
    pub fn groups_offered(&self) -> Vec<i32> {
        let mut seen = BTreeSet::new();
        self.groups
            .iter()
            .flat_map(|g| g.representative.iter().map(|r| r.comment))
            .chain(self.apart.iter().copied())
            .filter(|id| seen.insert(*id))
            .collect()
    }

    fn check_groups_text(&self, text: &GroupsText, sha: &str) -> Result<(), Invalid> {
        let at = "how the groups differ";
        text.made.check(at, sha)?;
        if self.groups.len() < 2 {
            return invalid(format!("{at}: there are no two groups"));
        }
        let labels: Vec<&str> = self.groups.iter().map(|g| g.label.as_str()).collect();
        if !text
            .groups
            .iter()
            .map(|g| g.group.as_str())
            .eq(labels.iter().copied())
        {
            return invalid(format!("{at}: not every group once, in order"));
        }
        if text.groups.iter().all(|g| g.sentences.is_empty()) {
            return invalid(format!("{at}: no sentence"));
        }
        if text.offered != self.groups_offered() {
            return invalid(format!(
                "{at}: it was not given the comments the rule offers"
            ));
        }
        for sentence in text.groups.iter().flat_map(|g| &g.sentences) {
            if sentence.clauses.is_empty() {
                return invalid(format!("{at}: a sentence has no clause"));
            }
            for clause in &sentence.clauses {
                if clause.text.trim().is_empty() || clause.claims.is_empty() {
                    return invalid(format!("{at}: a clause has no text or cites no comment"));
                }
                let mut seen = BTreeSet::new();
                for claim in &clause.claims {
                    self.check_claim(claim, &labels, &text.offered)?;
                    if !seen.insert(claim.comment) {
                        return invalid(format!(
                            "{at}: a clause cites comment {} twice",
                            claim.comment
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn check_claim(&self, claim: &Claim, labels: &[&str], offered: &[i32]) -> Result<(), Invalid> {
        let id = claim.comment;
        let at = "how the groups differ";
        let comment = self.comments.iter().find(|c| c.id == id);
        let Some(comment) = comment.filter(|_| offered.contains(&id)) else {
            return invalid(format!("{at}: comment {id} may not be cited"));
        };
        if claim.sides.len() != labels.len() {
            return invalid(format!("{at}: comment {id}: not every group once"));
        }
        for (label, side) in labels.iter().zip(&comment.sides) {
            let mut claimed = claim.sides.iter().filter(|s| s.group == *label);
            match (claimed.next(), claimed.next()) {
                (Some(one), None) if side.bears_out(one.side) => {}
                (Some(_), None) => {
                    return invalid(format!(
                        "{at}: comment {id}: group {label}'s votes do not say that"
                    ));
                }
                _ => return invalid(format!("{at}: comment {id}: not every group once")),
            }
        }
        Ok(())
    }

    fn topic(&self, id: &str) -> Result<(usize, &Topic), Invalid> {
        match self.topics.iter().enumerate().find(|(_, t)| t.id == id) {
            Some(found) => Ok(found),
            None => invalid(format!("{id}: no such topic in the document")),
        }
    }

    fn check_texts(&self) -> Result<(), Invalid> {
        let sha = self.numbers_sha256()?;
        if let Some(text) = &self.how_groups_differ {
            self.check_groups_text(text, &sha)?;
        }
        for topic in &self.topics {
            if let Some(text) = &topic.narrative {
                topic.check_narrative(text, &sha)?;
            }
            if let Some(text) = &topic.statement {
                topic.check_statement(text, &self.rule, &sha)?;
            }
        }
        Ok(())
    }

    /// Whether the document is whole: its schema is this one, its numbers are
    /// what its counts and its rule give, and its texts were written from it.
    /// For a document as stored, never a reader's form with a comment taken
    /// out ([`Report::for_reader`]).
    pub fn check(&self) -> Result<(), Invalid> {
        if self.schema != SCHEMA {
            return invalid(format!("schema {:?} is not {SCHEMA}", self.schema));
        }
        if self.held_back != 0 {
            return invalid("a reader's form, with comments held back, is not a stored document");
        }
        if numbers::work_out(&self.inputs()?, &self.rule)? != self.without_texts() {
            return invalid("the numbers do not follow from the counts");
        }
        self.check_texts()
    }
}

#[cfg(test)]
mod tests {
    /// Every crate that compiles this file runs this. Without serde_json's
    /// `float_roundtrip` the number is read one bit off, and a document that
    /// is read and written again gets another digest.
    #[test]
    fn serde_json_reads_a_number_to_the_last_bit() {
        let written = "0.9243799153055051";
        let read = serde_json::from_str::<f64>(written).ok();
        assert_eq!(read, written.parse().ok(), "turn float_roundtrip on");
    }
}
