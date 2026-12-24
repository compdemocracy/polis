//! Generated cases: the hard conversation shapes, as case files, from a
//! seeded generator.
//!
//! Each shape is one [`Spec`]: a [`Shape`], a seed, and a size (participants,
//! comments, and the share of the participant-by-comment cells that hold a
//! vote, in parts per million). [`Spec::generate`] makes its [`Case`]; the
//! same spec always makes the same case, so its file (`Case::to_json`) has
//! the same SHA-256 on every machine. Everything is integer arithmetic on a
//! counter-based stream (SplitMix64), seeded from the SHA-256 of
//! `"<generator>:<version>:<seed>:<case id>"`: a case's bytes depend on its
//! own identity only, so adding, removing or reordering shapes changes no
//! other case.
//!
//! The rows are written in storage's sign and declare it
//! (`SourceAgree::Wire`, the contracts file's `SOURCE_AGREE_WIRE`, which is
//! `StorageConvention::CURRENT` today). In memory the generator holds
//! `VoteChoice`s only; the number is written by the case's own encoder. The
//! sign self-check is the comment whose agrees and disagrees differ the
//! most, counted from the generator's own list of choices; a case whose every
//! row is a pass (or that has none) carries none, as the case format allows.
//!
//! The catalogue ([`catalogue`]) is the list of the harness design: zero
//! votes; one participant; one comment; one participant and one comment;
//! all passes; a constant column; a participant who voted on everything;
//! everyone voting on everything; ties everywhere; comments moderated out;
//! every comment moderated out; a comment moderated out and back in; meta
//! comments; revotes; equal-time opposite votes; commits out of time order;
//! fewer than 7 comments and fewer than 15 participants; very sparse (0.23%,
//! the largest real conversation's density) and very dense (60%). Two more
//! are parameters only, in the long tier: the largest real shape
//! (18,416 participants by 9,030 comments at 0.23%) and the bg2050 shape
//! (7,973 by 7,730 at 1.68%). The tier is decided by size: a case is short
//! when it has at most [`SHORT_CELLS_MAX`] participant-by-comment cells.
//!
//! Generated data is made up: no row comes from any conversation.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::case::{
    Case, CaseError, CaseParts, CaseVote, CommentMeta, Cut, MODERATION, SelfCheck, Source,
    SourceAgree, Tier,
};
use crate::votes::VoteChoice;

/// The generator's name, as a generated case's `source.generator` gives it.
pub const GENERATOR: &str = "polis-math-parity/generate";
/// Its version. A change to what any spec makes is a new version.
pub const GENERATOR_VERSION: &str = "1";
/// The seed of the checked-in short cases.
pub const DEFAULT_SEED: u64 = 1;
/// The first row's time: 2024-01-01T00:00:00Z in milliseconds, fixed so the
/// bytes never depend on when the generator ran.
pub const BASE_MS: i64 = 1_704_067_200_000;
/// The time between two rows that arrive one after the other.
pub const STEP_MS: i64 = 1_000;
/// Parts per million: a density of `PPM` is every cell.
pub const PPM: u32 = 1_000_000;
/// The most participant-by-comment cells a short case has.
pub const SHORT_CELLS_MAX: u64 = 1_000_000;
/// The largest case file a short case may write.
pub const SHORT_FILE_BYTES_MAX: usize = 1 << 20;

const MOD_OUT: i8 = MODERATION[0];
const MOD_NONE: i8 = MODERATION[1];
const MOD_IN: i8 = MODERATION[2];

/// The opinion groups the modelled shapes draw their participants from.
const GROUPS: u64 = 3;
/// Out of four, how often a participant votes their group's lean on a
/// comment (otherwise any of the three choices, evenly).
const LEAN_OF_FOUR: u64 = 3;

/// The shapes. Each has a name (its case id is `generated-<name>`) and a
/// default size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Shape {
    /// No votes at all (the empty conversation).
    ZeroVotes,
    /// One participant, who voted on every comment.
    OneParticipant,
    /// One comment, every participant voted on it.
    OneComment,
    /// One participant and one comment.
    OneParticipantOneComment,
    /// Every row a pass.
    AllPasses,
    /// Every participant agrees with comment 0.
    ConstantColumn,
    /// Participant 0 voted on every comment; the rest sparsely.
    VotedOnEverything,
    /// Every participant voted on every comment.
    EveryoneOnEverything,
    /// Identical participants (five who agree with everything, four who
    /// disagree with everything, two who pass on everything, exactly between
    /// the other two), identical comments, so every comment ranks the same.
    TiesEverywhere,
    /// A quarter of the comments moderated out, a quarter in, the rest
    /// unmoderated.
    ModeratedOut,
    /// Every comment moderated out.
    AllModeratedOut,
    /// Comment 0 in, then moderated out, then back in: three cuts.
    ModeratedOutAndBackIn,
    /// Every fifth comment is a meta comment.
    MetaComments,
    /// A fifth of the cells voted a second time, later, with another choice.
    Revotes,
    /// Some cells voted twice at the same time with opposite choices.
    EqualTimeOppositeVotes,
    /// File order is not time order: adjacent rows swapped.
    OutOfOrderCommits,
    /// Fewer than 7 comments and fewer than 15 participants.
    FewCommentsFewParticipants,
    /// 0.23% of the cells hold a vote, the largest real conversation's
    /// density.
    VerySparse,
    /// 60% of the cells hold a vote.
    VeryDense,
    /// The largest real conversation's shape: 18,416 participants by 9,030
    /// comments at 0.23%. Long tier.
    LargestRealShape,
    /// The bg2050 conversation's shape: 7,973 participants by 7,730 comments
    /// at 1.68%. Long tier.
    Bg2050Shape,
}

impl Shape {
    /// Every shape, in catalogue order.
    pub const ALL: [Self; 21] = [
        Self::ZeroVotes,
        Self::OneParticipant,
        Self::OneComment,
        Self::OneParticipantOneComment,
        Self::AllPasses,
        Self::ConstantColumn,
        Self::VotedOnEverything,
        Self::EveryoneOnEverything,
        Self::TiesEverywhere,
        Self::ModeratedOut,
        Self::AllModeratedOut,
        Self::ModeratedOutAndBackIn,
        Self::MetaComments,
        Self::Revotes,
        Self::EqualTimeOppositeVotes,
        Self::OutOfOrderCommits,
        Self::FewCommentsFewParticipants,
        Self::VerySparse,
        Self::VeryDense,
        Self::LargestRealShape,
        Self::Bg2050Shape,
    ];

    /// The shape's name: lowercase letters, digits and `-`.
    pub fn name(self) -> &'static str {
        match self {
            Self::ZeroVotes => "zero-votes",
            Self::OneParticipant => "one-participant",
            Self::OneComment => "one-comment",
            Self::OneParticipantOneComment => "one-participant-one-comment",
            Self::AllPasses => "all-passes",
            Self::ConstantColumn => "constant-column",
            Self::VotedOnEverything => "voted-on-everything",
            Self::EveryoneOnEverything => "everyone-on-everything",
            Self::TiesEverywhere => "ties-everywhere",
            Self::ModeratedOut => "moderated-out",
            Self::AllModeratedOut => "all-moderated-out",
            Self::ModeratedOutAndBackIn => "moderated-out-and-back-in",
            Self::MetaComments => "meta-comments",
            Self::Revotes => "revotes",
            Self::EqualTimeOppositeVotes => "equal-time-opposite-votes",
            Self::OutOfOrderCommits => "out-of-order-commits",
            Self::FewCommentsFewParticipants => "few-comments-few-participants",
            Self::VerySparse => "very-sparse",
            Self::VeryDense => "very-dense",
            Self::LargestRealShape => "largest-real-shape",
            Self::Bg2050Shape => "bg2050-shape",
        }
    }

    /// The shape a name (or a default case id, `generated-<name>`) names.
    pub fn parse(text: &str) -> Result<Self, GenerateError> {
        let name = text.strip_prefix("generated-").unwrap_or(text);
        Self::ALL
            .into_iter()
            .find(|shape| shape.name() == name)
            .ok_or_else(|| GenerateError::UnknownShape(text.to_owned()))
    }

    /// The default size: participants, comments, density in parts per
    /// million.
    pub fn size(self) -> (u32, u32, u32) {
        match self {
            Self::ZeroVotes => (0, 5, 0),
            Self::OneParticipant => (1, 8, PPM),
            Self::OneComment => (20, 1, PPM),
            Self::OneParticipantOneComment => (1, 1, PPM),
            Self::AllPasses => (20, 10, 500_000),
            Self::ConstantColumn => (30, 12, 500_000),
            Self::VotedOnEverything => (40, 30, 200_000),
            Self::EveryoneOnEverything => (30, 20, PPM),
            Self::TiesEverywhere => (11, 6, PPM),
            Self::ModeratedOut => (30, 16, 500_000),
            Self::AllModeratedOut => (20, 8, 600_000),
            Self::ModeratedOutAndBackIn => (25, 10, 600_000),
            Self::MetaComments => (30, 15, 500_000),
            Self::Revotes => (40, 25, 400_000),
            Self::EqualTimeOppositeVotes => (30, 20, 400_000),
            Self::OutOfOrderCommits => (30, 20, 500_000),
            Self::FewCommentsFewParticipants => (12, 6, 700_000),
            Self::VerySparse => (1_200, 800, 2_300),
            Self::VeryDense => (60, 40, 600_000),
            Self::LargestRealShape => (18_416, 9_030, 2_300),
            Self::Bg2050Shape => (7_973, 7_730, 16_800),
        }
    }

    /// Whether the shape is drawn from the opinion model, so its size may be
    /// changed ([`Spec::sized`]). The others are fixed patterns.
    pub fn modelled(self) -> bool {
        !matches!(
            self,
            Self::ZeroVotes
                | Self::OneParticipant
                | Self::OneComment
                | Self::OneParticipantOneComment
                | Self::TiesEverywhere
        )
    }
}

/// Why a case could not be generated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GenerateError {
    /// No shape has this name.
    UnknownShape(String),
    /// The source is not this generator's at this version, or its
    /// parameters are not a spec's.
    NotGenerated(String),
    /// A size the shape does not take.
    Size(String),
    /// The rows agree or disagree somewhere, and no comment has more of one
    /// than the other, so no sign self-check could see a flip.
    NoSelfCheck { id: String },
    /// The case refused itself.
    Case(CaseError),
}

impl fmt::Display for GenerateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownShape(s) => write!(f, "no generated shape is named {s:?}"),
            Self::NotGenerated(s) => {
                write!(f, "not a case of {GENERATOR} {GENERATOR_VERSION}: {s}")
            }
            Self::Size(s) => write!(f, "size: {s}"),
            Self::NoSelfCheck { id } => write!(
                f,
                "{id}: no comment has more agrees than disagrees or the reverse, so no sign self-check could see a flip; use another seed"
            ),
            Self::Case(e) => write!(f, "the generated case: {e}"),
        }
    }
}

impl std::error::Error for GenerateError {}

impl From<CaseError> for GenerateError {
    fn from(e: CaseError) -> Self {
        Self::Case(e)
    }
}

/// One generated case's identity: its shape, seed and size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub shape: Shape,
    pub seed: u64,
    pub participants: u32,
    pub comments: u32,
    pub density_ppm: u32,
}

/// A generated case's `source.params`, its keys in alphabetical order so
/// the bytes are the same whichever map serde_json is built with.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    comments: u32,
    density_ppm: u32,
    participants: u32,
    shape: String,
}

impl Spec {
    /// The shape at its default size.
    pub fn new(shape: Shape, seed: u64) -> Self {
        let (participants, comments, density_ppm) = shape.size();
        Self {
            shape,
            seed,
            participants,
            comments,
            density_ppm,
        }
    }

    /// A modelled shape at another size (or any shape at its own).
    pub fn sized(
        shape: Shape,
        seed: u64,
        participants: u32,
        comments: u32,
        density_ppm: u32,
    ) -> Result<Self, GenerateError> {
        let spec = Self {
            shape,
            seed,
            participants,
            comments,
            density_ppm,
        };
        if spec.is_default_size() {
            return Ok(spec);
        }
        if !shape.modelled() {
            return Err(GenerateError::Size(format!(
                "{} is a fixed pattern; its size is {:?}",
                shape.name(),
                shape.size()
            )));
        }
        if density_ppm > PPM {
            return Err(GenerateError::Size(format!(
                "a density of {density_ppm} parts per million is more than every cell"
            )));
        }
        let most = u32::try_from(i32::MAX).unwrap_or(u32::MAX);
        if participants > most || comments > most {
            return Err(GenerateError::Size(
                "participants and comments are each at most the largest 32-bit id".to_owned(),
            ));
        }
        if shape == Shape::ModeratedOutAndBackIn && comments == 0 {
            return Err(GenerateError::Size(
                "a comment moderated out and back in needs a comment".to_owned(),
            ));
        }
        Ok(spec)
    }

    fn is_default_size(&self) -> bool {
        (self.participants, self.comments, self.density_ppm) == self.shape.size()
    }

    /// The case id: `generated-<shape>` at the default size and seed, with
    /// the size and the seed added when they differ.
    pub fn id(&self) -> String {
        let mut id = format!("generated-{}", self.shape.name());
        if !self.is_default_size() {
            id.push_str(&format!(
                "-{}x{}-{}ppm",
                self.participants, self.comments, self.density_ppm
            ));
        }
        if self.seed != DEFAULT_SEED {
            id.push_str(&format!("-s{}", self.seed));
        }
        id
    }

    /// Participants times comments.
    pub fn cells(&self) -> u64 {
        u64::from(self.participants) * u64::from(self.comments)
    }

    /// Short when the case has at most [`SHORT_CELLS_MAX`] cells; long
    /// otherwise.
    pub fn tier(&self) -> Tier {
        if self.cells() <= SHORT_CELLS_MAX {
            Tier::Short
        } else {
            Tier::Long
        }
    }

    /// The case's `source`.
    pub fn source(&self) -> Source {
        let params = Params {
            comments: self.comments,
            density_ppm: self.density_ppm,
            participants: self.participants,
            shape: self.shape.name().to_owned(),
        };
        Source::Generated {
            generator: GENERATOR.to_owned(),
            version: GENERATOR_VERSION.to_owned(),
            seed: self.seed,
            params: serde_json::to_value(params).unwrap_or(Value::Null),
        }
    }

    /// The spec a generated case's source names, so the case can be made
    /// again and its bytes compared.
    pub fn from_source(source: &Source) -> Result<Self, GenerateError> {
        let Source::Generated {
            generator,
            version,
            seed,
            params,
        } = source
        else {
            return Err(GenerateError::NotGenerated(
                "a public export's case".to_owned(),
            ));
        };
        if generator != GENERATOR || version != GENERATOR_VERSION {
            return Err(GenerateError::NotGenerated(format!(
                "{generator} {version}"
            )));
        }
        let params: Params = serde_json::from_value(params.clone())
            .map_err(|e| GenerateError::NotGenerated(e.to_string()))?;
        Self::sized(
            Shape::parse(&params.shape)?,
            *seed,
            params.participants,
            params.comments,
            params.density_ppm,
        )
    }

    /// The case. The same spec always gives the same case.
    pub fn generate(&self) -> Result<Case, GenerateError> {
        let id = self.id();
        let mut stream = Stream::for_case(self.seed, &id);
        let made = self.rows(&mut stream);
        let comments = self.comment_flags();
        let schedule = self.schedule(made.len(), &comments);
        let self_check = self_check(&id, &made)?;
        let votes = made
            .iter()
            .map(|row| CaseVote {
                created_ms: BASE_MS + row.slot * STEP_MS,
                pid: row.pid,
                tid: row.tid,
                choice: row.choice,
            })
            .collect();
        Ok(Case::new(CaseParts {
            id,
            source: self.source(),
            source_agree: SourceAgree::Wire,
            votes,
            comments,
            schedule,
            self_check,
            tier: self.tier(),
        })?)
    }

    /// The rows in file order, each with its time slot.
    fn rows(&self, stream: &mut Stream) -> Vec<Row> {
        let (p, c) = (self.participants, self.comments);
        let mut cells = match self.shape {
            Shape::ZeroVotes => Vec::new(),
            Shape::OneParticipant => (0..c).map(|t| Cell::new(0, t, cycle(t))).collect(),
            Shape::OneComment => (0..p)
                .map(|q| {
                    // Half agree, a quarter disagree, a quarter pass.
                    let choice = match q % 4 {
                        0 | 1 => VoteChoice::Agree,
                        2 => VoteChoice::Disagree,
                        _ => VoteChoice::Pass,
                    };
                    Cell::new(q, 0, choice)
                })
                .collect(),
            Shape::OneParticipantOneComment => vec![Cell::new(0, 0, VoteChoice::Agree)],
            Shape::TiesEverywhere => (0..p)
                .flat_map(|q| {
                    let choice = match q {
                        0..5 => VoteChoice::Agree,
                        5..9 => VoteChoice::Disagree,
                        _ => VoteChoice::Pass,
                    };
                    (0..c).map(move |t| Cell::new(q, t, choice))
                })
                .collect(),
            _ => self.model(stream),
        };
        match self.shape {
            Shape::AllPasses => {
                for cell in &mut cells {
                    cell.choice = VoteChoice::Pass;
                }
            }
            Shape::ConstantColumn if c > 0 => {
                cells.retain(|cell| cell.tid != 0);
                cells.extend((0..p).map(|q| Cell::new(q, 0, VoteChoice::Agree)));
            }
            Shape::VotedOnEverything if p > 0 => {
                cells.retain(|cell| cell.pid != 0);
                cells.extend((0..c).map(|t| Cell::new(0, t, choice_of(stream.below(3)))));
            }
            _ => {}
        }
        // Arrival order: the cells shuffled, then one slot each.
        stream.shuffle(&mut cells);
        let mut rows: Vec<Row> = (0_i64..).zip(cells).map(|(i, cell)| cell.at(i)).collect();
        match self.shape {
            Shape::Revotes => rows = revotes(rows, stream),
            Shape::EqualTimeOppositeVotes => rows = equal_time_opposites(rows),
            Shape::OutOfOrderCommits => out_of_order(&mut rows, stream),
            _ => {}
        }
        rows
    }

    /// The opinion model: each participant in one of `GROUPS` groups, each
    /// comment with a lean per group; a cell holds a vote with the spec's
    /// density, its participant's group's lean three times in four, else any
    /// choice.
    fn model(&self, stream: &mut Stream) -> Vec<Cell> {
        let groups: Vec<usize> = (0..self.participants)
            .map(|_| usize::try_from(stream.below(GROUPS)).unwrap_or(0))
            .collect();
        let leans: Vec<[VoteChoice; 3]> = (0..self.comments)
            .map(|_| {
                [
                    choice_of(stream.below(3)),
                    choice_of(stream.below(3)),
                    choice_of(stream.below(3)),
                ]
            })
            .collect();
        let mut cells = Vec::new();
        for (q, group) in (0..self.participants).zip(&groups) {
            for (t, lean) in (0..self.comments).zip(&leans) {
                if !stream.chance(self.density_ppm) {
                    continue;
                }
                let choice = if stream.below(4) < LEAN_OF_FOUR {
                    lean[*group]
                } else {
                    choice_of(stream.below(3))
                };
                cells.push(Cell::new(q, t, choice));
            }
        }
        cells
    }

    /// Every comment's flags as the case states them (the schedule may
    /// replace them from a cut on).
    fn comment_flags(&self) -> Vec<CommentMeta> {
        (0..self.comments)
            .map(|t| {
                let (moderated, is_meta) = match self.shape {
                    Shape::ModeratedOut => (
                        match t % 4 {
                            1 => MOD_OUT,
                            2 => MOD_IN,
                            _ => MOD_NONE,
                        },
                        false,
                    ),
                    Shape::AllModeratedOut => (MOD_OUT, false),
                    Shape::ModeratedOutAndBackIn => (MOD_IN, false),
                    Shape::MetaComments => (MOD_NONE, t % 5 == 0),
                    _ => (MOD_NONE, false),
                };
                CommentMeta {
                    tid: id_of(t),
                    moderated,
                    is_meta,
                }
            })
            .collect()
    }

    /// Three updates, at a third, two thirds and all of the rows (fewer when
    /// they coincide); one update of no rows for a case with none. The
    /// moderated-out-and-back-in shape always has three, and takes comment 0
    /// out at the second and back in at the third.
    fn schedule(&self, rows: usize, comments: &[CommentMeta]) -> Vec<Cut> {
        let n = rows as u64;
        let mut seen: Vec<u64> = vec![n.div_ceil(3), (2 * n).div_ceil(3), n];
        seen.dedup();
        let mut cuts: Vec<Cut> = seen
            .into_iter()
            .map(|votes| Cut {
                votes,
                math_tick: None,
                comments: None,
            })
            .collect();
        if self.shape == Shape::ModeratedOutAndBackIn {
            while cuts.len() < 3 {
                cuts.push(Cut {
                    votes: n,
                    math_tick: None,
                    comments: None,
                });
            }
            let with_first = |moderated: i8| {
                let mut flags = comments.to_vec();
                if let Some(first) = flags.first_mut() {
                    first.moderated = moderated;
                }
                flags
            };
            cuts[1].comments = Some(with_first(MOD_OUT));
            cuts[2].comments = Some(with_first(MOD_IN));
        }
        cuts
    }
}

/// Every shape at its default size, in catalogue order: the short ones and
/// the two long ones.
pub fn catalogue(seed: u64) -> Vec<Spec> {
    Shape::ALL
        .into_iter()
        .map(|shape| Spec::new(shape, seed))
        .collect()
}

/// A generated case made again from its own source: the same bytes when the
/// generator has not changed.
pub fn regenerate(case: &Case) -> Result<Case, GenerateError> {
    Spec::from_source(&case.source)?.generate()
}

/// A participant's choice on one comment, before it has a time.
#[derive(Clone, Copy, Debug)]
struct Cell {
    pid: i32,
    tid: i32,
    choice: VoteChoice,
}

impl Cell {
    fn new(participant: u32, comment: u32, choice: VoteChoice) -> Self {
        Self {
            pid: id_of(participant),
            tid: id_of(comment),
            choice,
        }
    }

    fn at(self, slot: i64) -> Row {
        Row {
            pid: self.pid,
            tid: self.tid,
            choice: self.choice,
            slot,
        }
    }
}

/// A row of the case: a cell and its time slot (`BASE_MS + slot * STEP_MS`).
#[derive(Clone, Copy, Debug)]
struct Row {
    pid: i32,
    tid: i32,
    choice: VoteChoice,
    slot: i64,
}

/// A size `Spec::sized` has checked (at most `i32::MAX`), as an id.
fn id_of(n: u32) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn choice_of(n: u64) -> VoteChoice {
    match n {
        0 => VoteChoice::Agree,
        1 => VoteChoice::Disagree,
        _ => VoteChoice::Pass,
    }
}

/// Agree, disagree, pass, agree, ...
fn cycle(t: u32) -> VoteChoice {
    choice_of(u64::from(t % 3))
}

/// The other choice a revote makes: agree, then disagree, then pass, then
/// agree.
fn next_choice(choice: VoteChoice) -> VoteChoice {
    match choice {
        VoteChoice::Agree => VoteChoice::Disagree,
        VoteChoice::Disagree => VoteChoice::Pass,
        VoteChoice::Pass => VoteChoice::Agree,
    }
}

/// A fifth of the rows voted again with the next choice, each revote placed
/// at a later position than its first vote; slots follow the new order, so a
/// revote is also later in time.
fn revotes(rows: Vec<Row>, stream: &mut Stream) -> Vec<Row> {
    let n = rows.len() as u64;
    let mut keyed: Vec<(u64, Row)> = Vec::with_capacity(rows.len() + rows.len() / 4);
    for (i, row) in (0_u64..).zip(rows) {
        keyed.push((2 * i, row));
        if stream.below(5) == 0 {
            let later = i + 1 + stream.below(n - i);
            let again = Row {
                choice: next_choice(row.choice),
                ..row
            };
            keyed.push((2 * later + 1, again));
        }
    }
    keyed.sort_by_key(|(key, _)| *key);
    (0_i64..)
        .zip(keyed)
        .map(|(slot, (_, row))| Row { slot, ..row })
        .collect()
}

/// After every sixth row that agrees or disagrees, the same participant's
/// opposite choice on the same comment at the same time.
fn equal_time_opposites(rows: Vec<Row>) -> Vec<Row> {
    let mut out = Vec::with_capacity(rows.len() + rows.len() / 6 + 1);
    for (i, row) in rows.into_iter().enumerate() {
        out.push(row);
        let opposite = match row.choice {
            VoteChoice::Agree => Some(VoteChoice::Disagree),
            VoteChoice::Disagree => Some(VoteChoice::Agree),
            VoteChoice::Pass => None,
        };
        if let Some(choice) = opposite.filter(|_| i % 6 == 0) {
            out.push(Row { choice, ..row });
        }
    }
    out
}

/// A quarter of the adjacent pairs of rows swapped in file order, each row
/// keeping its time: the later row arrives first.
fn out_of_order(rows: &mut [Row], stream: &mut Stream) {
    let mut i = 0;
    while i + 1 < rows.len() {
        if stream.below(4) == 0 {
            rows.swap(i, i + 1);
            i += 2;
        } else {
            i += 1;
        }
    }
}

/// The comment whose agrees and disagrees differ the most (the lowest
/// comment id among equals), counted over every row. None when every row is
/// a pass.
fn self_check(id: &str, rows: &[Row]) -> Result<Option<SelfCheck>, GenerateError> {
    let mut counts: BTreeMap<i32, (u64, u64)> = BTreeMap::new();
    for row in rows {
        let entry = counts.entry(row.tid).or_default();
        match row.choice {
            VoteChoice::Agree => entry.0 += 1,
            VoteChoice::Disagree => entry.1 += 1,
            VoteChoice::Pass => {}
        }
    }
    if counts.values().all(|&(a, d)| a == 0 && d == 0) {
        return Ok(None);
    }
    let mut best: Option<(i32, u64, u64)> = None;
    for (&tid, &(agrees, disagrees)) in &counts {
        let spread = agrees.abs_diff(disagrees);
        if spread > 0 && best.is_none_or(|(_, a, d)| spread > a.abs_diff(d)) {
            best = Some((tid, agrees, disagrees));
        }
    }
    let (tid, agrees, disagrees) =
        best.ok_or_else(|| GenerateError::NoSelfCheck { id: id.to_owned() })?;
    Ok(Some(SelfCheck {
        tid,
        agrees,
        disagrees,
    }))
}

/// SplitMix64: a counter through a fixed mix. Integer arithmetic only, so
/// the same seed gives the same numbers on every machine.
struct Stream {
    state: u64,
}

impl Stream {
    /// The stream of one case: seeded from the first eight bytes of the
    /// SHA-256 of `"<generator>:<version>:<seed>:<case id>"`.
    fn for_case(seed: u64, id: &str) -> Self {
        use sha2::Digest;
        let key = format!("{GENERATOR}:{GENERATOR_VERSION}:{seed}:{id}");
        let digest = sha2::Sha256::digest(key.as_bytes());
        let mut first = [0_u8; 8];
        first.copy_from_slice(&digest[..8]);
        Self {
            state: u64::from_be_bytes(first),
        }
    }

    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `0..n` (n at least 1), every value equally likely.
    fn below(&mut self, n: u64) -> u64 {
        let n = n.max(1);
        let zone = u64::MAX - u64::MAX % n;
        loop {
            let x = self.next();
            if x < zone {
                return x % n;
            }
        }
    }

    /// True with probability `ppm` in a million.
    fn chance(&mut self, ppm: u32) -> bool {
        self.below(u64::from(PPM)) < u64::from(ppm)
    }

    /// Fisher-Yates.
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = self.below(i as u64 + 1);
            items.swap(i, usize::try_from(j).unwrap_or(i));
        }
    }
}
