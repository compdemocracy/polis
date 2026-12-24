//! The case: one conversation's inputs to the math, as both engines read
//! them. Format `polis-parity-case/1`, one JSON document:
//!
//! ```json
//! {"format": "polis-parity-case/1",
//!  "id": "made-up-small",
//!  "source": {"kind": "generated", "generator": "polis-math-parity/hand", "version": "1",
//!             "seed": 7, "params": {}},
//!  "source_agree": "+1",
//!  "votes": [[1000, 0, 0, 1], [2000, 1, 0, 1], [3000, 1, 1, 0]],
//!  "comments": [{"tid": 0, "moderated": 0, "is_meta": false}],
//!  "schedule": [{"votes": 2}, {"votes": 3, "math_tick": 2}],
//!  "self_check": {"tid": 0, "agrees": 2, "disagrees": 0},
//!  "tier": "short"}
//! ```
//!
//! Each row of `votes` is `[created_ms, pid, tid, vote]`, the row order of
//! the math-chain binary's input. The number in its last cell means what
//! `source_agree` says it means, and nothing else: `source_agree` is
//! required and is one of the contracts file's two declarations
//! (`SOURCE_AGREE_EXPORT` for the public exports and CSVs,
//! `SOURCE_AGREE_WIRE` for rows written in the wire's and, today,
//! storage's sign). Every row is decoded, once, through the contracts
//! file's own `StorageConvention::decode` with the declared number, into a
//! typed `VoteChoice`; a null or any other number refuses the whole case.
//! In memory a case holds choices, never numbers.
//!
//! The sign self-check names one comment and how many of the case's rows
//! agree and disagree with it, counted from a source other than the rows
//! (for a public export, its comments file). A case whose rows read the
//! other way round (agrees and disagrees swapped) is refused as flipped; a
//! case whose counts are otherwise wrong is refused as not matching. A
//! self-check whose two counts are equal could not tell a flip, so it is
//! refused too. A case may leave out the self-check only when every row is
//! a pass, which no sign can change.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::votes::{SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE, StorageConvention, VoteChoice};
use crate::{is_sha256_hex, sha256_hex};

/// The case format this crate reads and writes.
pub const CASE_FORMAT: &str = "polis-parity-case/1";

/// The declared number agree takes in a case's rows: one of the contracts
/// file's two declarations, never a default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceAgree {
    /// `SOURCE_AGREE_EXPORT`: agree is plus one, as in the public exports,
    /// the CSV downloads and the public datasets.
    Export,
    /// `SOURCE_AGREE_WIRE`: agree is minus one, as on the wire and, today,
    /// in storage (`StorageConvention::CURRENT`). Generated rows written in
    /// storage's sign declare this.
    Wire,
}

impl SourceAgree {
    /// The declaration as written in a case file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Export => SOURCE_AGREE_EXPORT,
            Self::Wire => SOURCE_AGREE_WIRE,
        }
    }

    /// Reads a declaration; anything but the two the contracts file names
    /// is refused.
    pub fn parse(text: &str) -> Result<Self, CaseError> {
        match text {
            SOURCE_AGREE_EXPORT => Ok(Self::Export),
            SOURCE_AGREE_WIRE => Ok(Self::Wire),
            other => Err(CaseError::SourceAgree(other.to_owned())),
        }
    }

    /// The contracts file's convention with the declared number agree takes,
    /// read from the declaration itself (as the math-chain binary does).
    pub fn convention(self) -> Result<StorageConvention, CaseError> {
        self.as_str()
            .parse::<i32>()
            .map(|agree| StorageConvention { agree })
            .map_err(|_| CaseError::SourceAgree(self.as_str().to_owned()))
    }
}

/// One vote of a case: who, on which comment, what they chose, and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaseVote {
    pub created_ms: i64,
    pub pid: i32,
    pub tid: i32,
    pub choice: VoteChoice,
}

/// A comment's flags as the math reads them: `moderated` is the comments
/// table's `mod` (out, unmoderated or in: `MODERATION`), `is_meta` its
/// `is_meta`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommentMeta {
    pub tid: i32,
    pub moderated: i8,
    pub is_meta: bool,
}

/// One update of the schedule. `votes` is how many of the case's rows,
/// in file order, the engine has seen at this update (a prefix: file order
/// is the order rows arrive in, which need not be the order of
/// `created_ms`). `math_tick` is the tick the update is given, when the
/// output depends on it (never read from a clock). `comments`, when
/// present, replaces the case's `comments` from this update on until the
/// next cut that names its own: a comment moderated out and back in is two
/// cuts with different flags.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cut {
    pub votes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub math_tick: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments: Option<Vec<CommentMeta>>,
}

/// The sign self-check: one comment, and how many of the case's rows on it
/// agree and disagree (every row counted, as the export's comments file
/// counts them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelfCheck {
    pub tid: i32,
    pub agrees: u64,
    pub disagrees: u64,
}

/// Which check runs a case: short (checked in and run on every change) or
/// long (held by SHA-256, run by command). Decided by size, never by time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Short,
    Long,
}

/// Where a case's rows came from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Source {
    /// A public export: its dataset name, the file the rows were read from
    /// (a path in the repository, or the file's name in the public dataset
    /// it belongs to), and that file's SHA-256.
    Public {
        dataset: String,
        file: String,
        sha256: String,
    },
    /// Made by a named generator at a version, from a seed and parameters.
    Generated {
        generator: String,
        version: String,
        seed: u64,
        params: Value,
    },
}

/// One conversation's inputs to the math. Build it with [`Case::new`],
/// [`Case::from_json`] or [`Case::from_export_votes_csv`]; each refuses a
/// case that does not pass its checks, the sign self-check among them.
#[derive(Clone, Debug, PartialEq)]
pub struct Case {
    pub id: String,
    pub source: Source,
    pub source_agree: SourceAgree,
    pub votes: Vec<CaseVote>,
    pub comments: Vec<CommentMeta>,
    pub schedule: Vec<Cut>,
    pub self_check: Option<SelfCheck>,
    pub tier: Tier,
}

/// A case read from a file, with the SHA-256 of the bytes it was read from:
/// the case's identity in a recording.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedCase {
    pub case: Case,
    pub sha256: String,
}

/// Why a case was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaseError {
    Json(String),
    Format(String),
    Id(String),
    Source(String),
    SourceAgree(String),
    /// A row whose vote cell is null or a number the declared convention
    /// does not hold: the row's index and the cell.
    Row {
        index: usize,
        detail: String,
    },
    Comments(String),
    Schedule(String),
    /// The self-check is missing, or cannot tell a flip.
    SelfCheckShape(String),
    /// The rows read the other way round: agrees and disagrees swapped.
    SignFlipped {
        tid: i32,
        agrees: u64,
        disagrees: u64,
    },
    /// The rows' counts are neither the declared ones nor their swap.
    SelfCheckMismatch {
        tid: i32,
        expected: (u64, u64),
        found: (u64, u64),
    },
    Csv(String),
}

impl fmt::Display for CaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "the case is not JSON of its format: {e}"),
            Self::Format(s) => write!(f, "format {s:?} is not {CASE_FORMAT}"),
            Self::Id(s) => write!(
                f,
                "id {s:?} is not lowercase letters, digits, '.', '_' or '-'"
            ),
            Self::Source(s) => write!(f, "source: {s}"),
            Self::SourceAgree(s) => write!(
                f,
                "source_agree {s:?} is neither {SOURCE_AGREE_EXPORT} nor {SOURCE_AGREE_WIRE}"
            ),
            Self::Row { index, detail } => write!(f, "row {index}: {detail}"),
            Self::Comments(s) => write!(f, "comments: {s}"),
            Self::Schedule(s) => write!(f, "schedule: {s}"),
            Self::SelfCheckShape(s) => write!(f, "self_check: {s}"),
            Self::SignFlipped {
                tid,
                agrees,
                disagrees,
            } => write!(
                f,
                "the sign self-check reads flipped: comment {tid} should have {agrees} agrees and {disagrees} disagrees, and the rows give the reverse; the declared source_agree is wrong for these rows"
            ),
            Self::SelfCheckMismatch {
                tid,
                expected,
                found,
            } => write!(
                f,
                "the sign self-check does not match: comment {tid} should have {} agrees and {} disagrees, the rows give {} and {}",
                expected.0, expected.1, found.0, found.1
            ),
            Self::Csv(s) => write!(f, "the export: {s}"),
        }
    }
}

impl std::error::Error for CaseError {}

/// The case file as written: rows as numbers in the declared sign.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    format: String,
    id: String,
    source: Source,
    source_agree: String,
    votes: Vec<(i64, i32, i32, Option<i32>)>,
    comments: Vec<CommentMeta>,
    schedule: Vec<Cut>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    self_check: Option<SelfCheck>,
    tier: Tier,
}

/// Everything a case is made of, before its checks. [`Case::new`] takes it.
#[derive(Clone, Debug)]
pub struct CaseParts {
    pub id: String,
    pub source: Source,
    pub source_agree: SourceAgree,
    pub votes: Vec<CaseVote>,
    pub comments: Vec<CommentMeta>,
    pub schedule: Vec<Cut>,
    pub self_check: Option<SelfCheck>,
    pub tier: Tier,
}

/// What [`Case::from_export_votes_csv`] needs beside the export's bytes.
#[derive(Clone, Debug)]
pub struct ExportParts {
    pub id: String,
    pub dataset: String,
    /// Where the export's votes file is (a repository path or its name in
    /// the public dataset).
    pub file: String,
    pub comments: Vec<CommentMeta>,
    pub schedule: Vec<Cut>,
    pub self_check: SelfCheck,
    pub tier: Tier,
}

impl Case {
    /// A case from its parts, checked.
    pub fn new(parts: CaseParts) -> Result<Self, CaseError> {
        let case = Self {
            id: parts.id,
            source: parts.source,
            source_agree: parts.source_agree,
            votes: parts.votes,
            comments: parts.comments,
            schedule: parts.schedule,
            self_check: parts.self_check,
            tier: parts.tier,
        };
        case.check()?;
        Ok(case)
    }

    /// Reads a case file, decoding every row through the declared
    /// convention, and checks it.
    pub fn from_json(bytes: &[u8]) -> Result<LoadedCase, CaseError> {
        let file: CaseFile =
            serde_json::from_slice(bytes).map_err(|e| CaseError::Json(e.to_string()))?;
        if file.format != CASE_FORMAT {
            return Err(CaseError::Format(file.format));
        }
        let source_agree = SourceAgree::parse(&file.source_agree)?;
        let convention = source_agree.convention()?;
        let votes = file
            .votes
            .iter()
            .enumerate()
            .map(|(index, &(created_ms, pid, tid, raw))| {
                let choice = convention.decode(raw).ok_or_else(|| CaseError::Row {
                    index,
                    detail: format!(
                        "{} is not agree, disagree or pass when source_agree is {}",
                        raw.map_or("null".to_owned(), |n| n.to_string()),
                        source_agree.as_str()
                    ),
                })?;
                Ok(CaseVote {
                    created_ms,
                    pid,
                    tid,
                    choice,
                })
            })
            .collect::<Result<Vec<_>, CaseError>>()?;
        let case = Self::new(CaseParts {
            id: file.id,
            source: file.source,
            source_agree,
            votes,
            comments: file.comments,
            schedule: file.schedule,
            self_check: file.self_check,
            tier: file.tier,
        })?;
        Ok(LoadedCase {
            case,
            sha256: sha256_hex(bytes),
        })
    }

    /// The case file's bytes: one JSON document and a newline, every row
    /// encoded back through the declared convention. The same case always
    /// gives the same bytes.
    pub fn to_json(&self) -> Result<String, CaseError> {
        let convention = self.source_agree.convention()?;
        let file = CaseFile {
            format: CASE_FORMAT.to_owned(),
            id: self.id.clone(),
            source: self.source.clone(),
            source_agree: self.source_agree.as_str().to_owned(),
            votes: self
                .votes
                .iter()
                .map(|v| {
                    (
                        v.created_ms,
                        v.pid,
                        v.tid,
                        Some(convention.encode(v.choice)),
                    )
                })
                .collect(),
            comments: self.comments.clone(),
            schedule: self.schedule.clone(),
            self_check: self.self_check,
            tier: self.tier,
        };
        let mut text = serde_json::to_string(&file).map_err(|e| CaseError::Json(e.to_string()))?;
        text.push('\n');
        Ok(text)
    }

    /// A case from a public export's votes file (`timestamp`, `comment-id`,
    /// `voter-id`, `vote` columns, timestamps in seconds), read in the
    /// export's convention (`SOURCE_AGREE_EXPORT`). The rows are put in time
    /// order with a stable sort (equal times keep file order), as the Python
    /// replay reads them; `created_ms` is the timestamp times 1000. The
    /// source holds the file's SHA-256.
    pub fn from_export_votes_csv(csv: &str, parts: ExportParts) -> Result<Self, CaseError> {
        let convention = SourceAgree::Export.convention()?;
        let mut lines = csv.lines();
        let header: Vec<&str> = lines
            .next()
            .ok_or_else(|| CaseError::Csv("no header row".to_owned()))?
            .split(',')
            .collect();
        let at = |name: &str| {
            header
                .iter()
                .position(|h| *h == name)
                .ok_or_else(|| CaseError::Csv(format!("no {name} column")))
        };
        let (time, pid, tid, cell) = (
            at("timestamp")?,
            at("voter-id")?,
            at("comment-id")?,
            at("vote")?,
        );
        let mut votes = Vec::new();
        for (index, line) in lines.filter(|l| !l.is_empty()).enumerate() {
            let cells: Vec<&str> = line.split(',').collect();
            if cells.len() != header.len() {
                return Err(CaseError::Csv(format!(
                    "row {index} has {} cells, the header {}",
                    cells.len(),
                    header.len()
                )));
            }
            let number = |i: usize| {
                cells[i].parse::<i64>().map_err(|_| {
                    CaseError::Csv(format!("row {index}: {:?} is not an integer", cells[i]))
                })
            };
            let small = |i: usize| {
                i32::try_from(number(i)?).map_err(|_| {
                    CaseError::Csv(format!("row {index}: {:?} is out of range", cells[i]))
                })
            };
            let raw = small(cell)?;
            let choice = convention.decode(Some(raw)).ok_or_else(|| CaseError::Row {
                index,
                detail: format!("{raw} is not agree, disagree or pass in the export's convention"),
            })?;
            let seconds = number(time)?;
            votes.push(CaseVote {
                created_ms: seconds.checked_mul(1000).ok_or_else(|| {
                    CaseError::Csv(format!("row {index}: timestamp out of range"))
                })?,
                pid: small(pid)?,
                tid: small(tid)?,
                choice,
            });
        }
        votes.sort_by_key(|v| v.created_ms);
        Self::new(CaseParts {
            id: parts.id,
            source: Source::Public {
                dataset: parts.dataset,
                file: parts.file,
                sha256: sha256_hex(csv.as_bytes()),
            },
            source_agree: SourceAgree::Export,
            votes,
            comments: parts.comments,
            schedule: parts.schedule,
            self_check: Some(parts.self_check),
            tier: parts.tier,
        })
    }

    /// The rows the engine has seen at update `update` (0-based), or None
    /// past the schedule.
    pub fn votes_at(&self, update: usize) -> Option<&[CaseVote]> {
        let cut = self.schedule.get(update)?;
        let n = usize::try_from(cut.votes).ok()?;
        self.votes.get(..n)
    }

    /// The comments' flags at update `update` (0-based): those of the last
    /// cut up to it that names its own, else the case's.
    pub fn comments_at(&self, update: usize) -> Option<&[CommentMeta]> {
        self.schedule.get(update)?;
        let named = self.schedule[..=update]
            .iter()
            .rev()
            .find_map(|cut| cut.comments.as_deref());
        Some(named.unwrap_or(&self.comments))
    }

    fn check(&self) -> Result<(), CaseError> {
        check_id(&self.id)?;
        check_source(&self.source)?;
        check_comments(&self.comments)?;
        self.check_schedule()?;
        self.check_sign()
    }

    fn check_schedule(&self) -> Result<(), CaseError> {
        if self.schedule.is_empty() {
            return Err(CaseError::Schedule("no update".to_owned()));
        }
        let total = self.votes.len() as u64;
        let mut previous = 0;
        for (i, cut) in self.schedule.iter().enumerate() {
            if cut.votes < previous {
                return Err(CaseError::Schedule(format!(
                    "update {i} has seen {} rows, fewer than the update before it ({previous})",
                    cut.votes
                )));
            }
            if cut.votes > total {
                return Err(CaseError::Schedule(format!(
                    "update {i} has seen {} rows; the case has {total}",
                    cut.votes
                )));
            }
            if let Some(comments) = &cut.comments {
                check_comments(comments)
                    .map_err(|e| CaseError::Schedule(format!("update {i}: {e}")))?;
            }
            previous = cut.votes;
        }
        Ok(())
    }

    /// The sign self-check (module documentation).
    fn check_sign(&self) -> Result<(), CaseError> {
        let Some(check) = self.self_check else {
            return if self.votes.iter().all(|v| v.choice == VoteChoice::Pass) {
                Ok(())
            } else {
                Err(CaseError::SelfCheckShape(
                    "required: the case has rows that agree or disagree".to_owned(),
                ))
            };
        };
        if check.agrees == check.disagrees {
            return Err(CaseError::SelfCheckShape(format!(
                "comment {} has as many agrees as disagrees ({}), so a flip could not be seen; name another comment",
                check.tid, check.agrees
            )));
        }
        let (mut agrees, mut disagrees) = (0_u64, 0_u64);
        for v in self.votes.iter().filter(|v| v.tid == check.tid) {
            match v.choice {
                VoteChoice::Agree => agrees += 1,
                VoteChoice::Disagree => disagrees += 1,
                VoteChoice::Pass => {}
            }
        }
        if (agrees, disagrees) == (check.agrees, check.disagrees) {
            Ok(())
        } else if (agrees, disagrees) == (check.disagrees, check.agrees) {
            Err(CaseError::SignFlipped {
                tid: check.tid,
                agrees: check.agrees,
                disagrees: check.disagrees,
            })
        } else {
            Err(CaseError::SelfCheckMismatch {
                tid: check.tid,
                expected: (check.agrees, check.disagrees),
                found: (agrees, disagrees),
            })
        }
    }
}

/// The comments table's moderation values: out, unmoderated, in.
pub const MODERATION: [i8; 3] = [-1, 0, 1];

fn check_id(id: &str) -> Result<(), CaseError> {
    let mut bytes = id.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if first_ok
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
    {
        Ok(())
    } else {
        Err(CaseError::Id(id.to_owned()))
    }
}

fn check_source(source: &Source) -> Result<(), CaseError> {
    match source {
        Source::Public {
            dataset,
            file,
            sha256,
        } => {
            if dataset.is_empty() || file.is_empty() {
                return Err(CaseError::Source(
                    "a public source names its dataset and file".to_owned(),
                ));
            }
            if !is_sha256_hex(sha256) {
                return Err(CaseError::Source(format!(
                    "{sha256:?} is not a SHA-256 (64 lowercase hexadecimal digits)"
                )));
            }
        }
        Source::Generated {
            generator, version, ..
        } => {
            if generator.is_empty() || version.is_empty() {
                return Err(CaseError::Source(
                    "a generated source names its generator and version".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn check_comments(comments: &[CommentMeta]) -> Result<(), CaseError> {
    let mut seen = BTreeSet::new();
    for c in comments {
        if !seen.insert(c.tid) {
            return Err(CaseError::Comments(format!(
                "comment {} is listed twice",
                c.tid
            )));
        }
        if !MODERATION.contains(&c.moderated) {
            return Err(CaseError::Comments(format!(
                "comment {}: moderated {} is not one of {MODERATION:?}",
                c.tid, c.moderated
            )));
        }
    }
    Ok(())
}
