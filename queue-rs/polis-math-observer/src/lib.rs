//! The whole-document observer: for each listed conversation, the math jobs'
//! committed results of one update paired with the Python engine's stored
//! document of the same update, judged by
//! `polis_math_parity::document_verdict::judge`, and one line
//! (`math_shadow_document`, version 2) on the observer's own standard output.
//!
//! **A separate program.** The math job daemon is not changed and knows
//! nothing of it: no thread, queue, pipe, lock, claim or wait of the daemon's
//! is shared. The observer uses the daemon's own readers as a library
//! (`polis_queue_adapter`: the chain keys, the stored results and inputs, the
//! run records, the admission manifest, the capture of Python's row and the
//! votes' identity), so what it reads is read the way the jobs read it.
//!
//! **Off unless asked for**: the program does nothing unless
//! `POLIS_MATH_OBSERVER=1` (`main.rs`).
//!
//! **One sample** ([`read::sample`]) is one `REPEATABLE READ READ ONLY`
//! transaction with its own lock timeout, statement timeout and idle timeout,
//! on one connection of the math login opened for that sample; the
//! connection is closed before anything is computed or printed. Plain
//! `SELECT`s only (`ACCESS SHARE`): no write, no advisory lock, no row lock,
//! no queue claim, no participation pool, nothing kept on disk. What was
//! observed before is held in memory only, for the counters; a restart
//! starts them again, and the next sample is read from Postgres as any other.
//!
//! **The selector: the same update, proven.** The conversation's active
//! chains are found by the daemon's chain keys (PCA, then k-means under the
//! PCA chain's root, then representativeness under the k-means chain's root,
//! each `state='active'`), and the representativeness chain's newest result
//! by the index the daemon reads it by. From that one result, only its own
//! references are followed: its run record, the admission manifest the run
//! record names, the k-means result the manifest names (by job and output
//! digest), the PCA result the k-means run record folded its votes in (by
//! job and output digest), and the capture the manifest names. All three
//! runs are verified before anything is judged: each result's own run
//! record, of the result's kind and of the code that wrote it; the manifest
//! each run names, of its kind, its chain and the same capture; and every
//! link both ways (the representativeness manifest and run name the k-means
//! result, the k-means manifest and run name the PCA result, the k-means and
//! representativeness runs folded their votes in that PCA result, and all
//! three runs read the same votes). Every result must be of the update's
//! tick (its order key), of the active chain, and carry the digest it is
//! named by; the stored inputs are held to their digests by the table's own
//! check. Python's row is the one the update was
//! admitted from only when its capture now, read in the same snapshot, has
//! the digest the manifest names (the conversation, the label, the column
//! tick, T, `caching_tick`, `modified` and the nine fields the capture
//! copies). The votes are read up to T in the same snapshot and used only
//! when their identity is the one the representativeness run recorded.
//! Python's whole document and the comments' moderation rows are read in the
//! same snapshot too. Anything else is a refusal with a fixed reason
//! ([`Reason`]), and a refused pair is never judged.
//!
//! **What the line can never claim**: that both engines read the same vote
//! cells. Python's document carries totals of its cells, which are checked;
//! totals cannot prove the cells, so every compared line carries
//! `cells_unverified: true`. Nothing about what any client displays.
//!
//! The line carries no participant, comment, vote, coordinate, text or
//! conversation number: the queue's own ids, the tick and T, fixed names,
//! true/false facts, counts and largest differences.

pub mod compute;
pub mod line;
pub mod privileges;
pub mod read;
pub mod votes;

use std::time::Duration;

/// The line's event name.
pub const EVENT: &str = "math_shadow_document";
/// The version of the line's keys.
pub const VERSION: i64 = 2;
/// The counters' event name (a line of its own).
pub const COUNTS_EVENT: &str = "math_shadow_document_counts";
/// No line is longer.
pub const MAX_LINE_BYTES: usize = 4096;
/// The `application_name` the observer's connections carry.
pub const APPLICATION_NAME: &str = "polis-math-observer/1";

/// The size limits of one sample. Each refusal past one is `over_bound`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    /// Python's document plus the comments' moderation rows, in bytes (the
    /// document's text, and sixteen bytes a row), checked in the statement
    /// before the document leaves the database.
    pub document_bytes: i64,
    /// Participants times comments of the PCA's order, checked before any
    /// vote is read.
    pub cells: usize,
    /// Vote rows read up to T, checked before each page is kept.
    pub votes: usize,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            document_bytes: 8 * 1024 * 1024,
            cells: 8_000_000,
            votes: 2_000_000,
        }
    }
}

/// The timeouts of one sample's transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// `lock_timeout`: a lock a read waits for longer than this ends the
    /// sample (`read_timeout`).
    pub lock: Duration,
    /// `statement_timeout` of each statement (each votes page included).
    pub statement: Duration,
    /// `idle_in_transaction_session_timeout`: the server ends the session
    /// if the observer stops between statements for longer than this.
    pub idle: Duration,
    /// The whole read; past it no further statement starts.
    pub read: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            lock: Duration::from_millis(500),
            statement: Duration::from_secs(5),
            idle: Duration::from_secs(10),
            read: Duration::from_secs(30),
        }
    }
}

impl Timeouts {
    /// The statement that sets the transaction's own timeouts.
    pub fn sql(&self) -> String {
        let ms = |d: Duration| d.as_millis().clamp(1, i32::MAX as u128);
        format!(
            "SET LOCAL lock_timeout={}; SET LOCAL statement_timeout={}; \
             SET LOCAL idle_in_transaction_session_timeout={}; SET LOCAL TimeZone='UTC'",
            ms(self.lock),
            ms(self.statement),
            ms(self.idle)
        )
    }
}

/// What the observer observes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The queue environment (`math_job_*.env`).
    pub env: String,
    /// The math label (`math_main.math_env`).
    pub math_env: String,
    pub bounds: Bounds,
    pub timeouts: Timeouts,
}

/// Why a pair was not formed, or not judged. A closed list; each name is
/// fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// No connection could be opened for the sample.
    NoConnection,
    /// No active chain of the three kinds under the label.
    NoActiveChain,
    /// The active representativeness chain has no result yet.
    NoResult,
    /// A result or input the update's references name is not stored any
    /// more (the retention pass removed it): the field says which.
    ResultRemoved,
    /// A result is not of the active chain, or not of the update's tick.
    NotTheUpdate,
    /// Bytes are not the digest they are named by, or not the stored form:
    /// the field says which (`capture` is Python's row at the same tick,
    /// changed since the update was admitted).
    DigestMismatch,
    /// Python's row has moved past the update's tick (`ahead`), or is
    /// behind it (`behind`): the pair would be of two updates.
    PythonMoved,
    /// Python's row is not there, or has committed no update.
    PythonAbsent,
    /// Python's moderation sets are not the ones the comments' rows name.
    ModerationChanged,
    /// A size limit ([`Bounds`]): the field says which.
    OverBound,
    /// The votes up to T are not the ones the representativeness run read.
    VotesMoved,
    /// A stored vote the convention cannot decode.
    VotesUnreadable,
    /// The inputs are not shown the same: the field says which (`cells`,
    /// `late_vote`, `vote_sign`, `column_order`, `row_order`,
    /// `no_votes`, `cells_unknown`).
    Inputs,
    /// A statement or a lock wait ran out of its time, or the whole read did.
    ReadTimeout,
    /// Any other failure of the database or the connection.
    ReadFailed,
    /// A stored result does not parse.
    ResultUnreadable,
    /// Python's document does not parse, or a part the rules align on.
    PythonUnreadable,
    /// The Rust's document could not be built from the results.
    RustDocumentRefused,
    /// The read or the calculation panicked.
    Panicked,
}

impl Reason {
    pub const ALL: [Reason; 19] = [
        Self::NoConnection,
        Self::NoActiveChain,
        Self::NoResult,
        Self::ResultRemoved,
        Self::NotTheUpdate,
        Self::DigestMismatch,
        Self::PythonMoved,
        Self::PythonAbsent,
        Self::ModerationChanged,
        Self::OverBound,
        Self::VotesMoved,
        Self::VotesUnreadable,
        Self::Inputs,
        Self::ReadTimeout,
        Self::ReadFailed,
        Self::ResultUnreadable,
        Self::PythonUnreadable,
        Self::RustDocumentRefused,
        Self::Panicked,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::NoConnection => "no_connection",
            Self::NoActiveChain => "no_active_chain",
            Self::NoResult => "no_result",
            Self::ResultRemoved => "result_removed",
            Self::NotTheUpdate => "not_the_update",
            Self::DigestMismatch => "digest_mismatch",
            Self::PythonMoved => "python_moved",
            Self::PythonAbsent => "python_absent",
            Self::ModerationChanged => "moderation_changed",
            Self::OverBound => "over_bound",
            Self::VotesMoved => "votes_moved",
            Self::VotesUnreadable => "votes_unreadable",
            Self::Inputs => "inputs",
            Self::ReadTimeout => "read_timeout",
            Self::ReadFailed => "read_failed",
            Self::ResultUnreadable => "result_unreadable",
            Self::PythonUnreadable => "python_unreadable",
            Self::RustDocumentRefused => "rust_document_refused",
            Self::Panicked => "panicked",
        }
    }

    /// Whether another sample of the same update can come out otherwise: a
    /// connection, a timeout or a failure of the database. Every other
    /// reason is of the update's stored data, so a later sample of the same
    /// update is a duplicate.
    pub fn transient(self) -> bool {
        matches!(
            self,
            Self::NoConnection | Self::ReadTimeout | Self::ReadFailed | Self::Panicked
        )
    }
}

/// A refusal: its reason, and a fixed field name where the reason has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub reason: Reason,
    pub field: Option<&'static str>,
}

impl Refusal {
    pub fn of(reason: Reason) -> Self {
        Self {
            reason,
            field: None,
        }
    }

    pub fn at(reason: Reason, field: &'static str) -> Self {
        Self {
            reason,
            field: Some(field),
        }
    }
}

/// The update a sample is of: the join key of the line with the daemon's
/// own lines (the environment, the representativeness job and the tick).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub env: String,
    /// The representativeness job.
    pub job_id: uuid::Uuid,
    /// The representativeness chain's root job.
    pub chain_root: uuid::Uuid,
    /// The update's tick: the result's order key and `math_main.math_tick`.
    pub math_tick: i64,
    /// T, once the manifest is read.
    pub t: Option<i64>,
}

pub use line::{Counters, Observer, Outcome};
