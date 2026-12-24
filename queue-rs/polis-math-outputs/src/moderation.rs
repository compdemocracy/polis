//! The moderation state the math reads, from the conversation's comment rows:
//! which comments are moderated out, which are moderated in, which are meta,
//! whether moderation has been applied, and the last moderation timestamp.
//! A pure function: rows in, state out. Nothing here reads the database; a
//! caller that reads `comments` hands the rows in. Nothing calls it yet.
//!
//! It is the live Python poller's rule, exactly (`delphi/polismath`): on a
//! moderation change the service polls every comment row of the conversation
//! (`PostgresClient.poll_moderation(zid, None)`, `database/postgres.py`) and
//! hands the lists to `Conversation.update_moderation`
//! (`conversation/conversation.py`). The poll and the update are two
//! functions here, `poll` and `update`; `moderation_state` is the two together.
//!
//! What the Python poller does, each rule reproduced here, and the ones that
//! look unintended named as Python's behaviour (each has a test that states
//! it):
//!
//! - **The poll.** A comment is moderated out when its `mod` is -1, moderated
//!   in when it is 1, and meta when `is_meta` is true. Any other `mod` (0, the
//!   unmoderated value, or 2) is neither.
//! - **Meta is not moderated out.** A meta comment goes into the meta set
//!   only, so its votes stay in the PCA matrix. Python's replay and the
//!   retired Clojure engine put meta comments in the moderated-out set too
//!   (`Conversation.mod_update`); the live poller does not.
//! - **Strict moderation is not read.** An unmoderated comment (`mod` 0) of a
//!   strict conversation, which participants never see, is not moderated
//!   out, so its votes are counted.
//! - **The kept set** (`kept_unless_polled_empty`). Each of the three sets is
//!   replaced by the poll's list only when that list is not empty; an empty
//!   list keeps the previous set. So when the last moderated-out comment is
//!   moderated back in, it stays moderated out (its column stays zeroed in
//!   the matrix) until the conversation is rebuilt without a stored
//!   document; the same for the last moderated-in comment and the last meta
//!   comment.
//! - **Applied.** Every update sets it, whatever the poll returned.
//! - **The last moderation timestamp is never taken from the rows.** The poll
//!   returns none, so the update keeps the previous value. The previous value
//!   is the one a stored document restored (`ModerationState::restored`) or
//!   none; the service's next step, the recompute, sets it to none whenever
//!   the conversation has votes, so the documents the poller writes carry
//!   none.
//!
//! **The cutoff.** The poller reads the table as it stands when it polls; it
//! has no cutoff. A job that must give the same answer whenever it runs reads
//! up to a moment T: `Cutoff::AtOrBefore(t)` leaves out every row whose
//! `modified` is after T. That equals the poll when no row was modified after
//! T. A comment moderated again after T is left out whole (its row holds only
//! its newest state), so it is in none of the polled lists; `Cutoff::Every` is
//! the poller's own reading. A row whose `modified` is NULL is read under any
//! cutoff, as the poller reads it.
//!
//! What it does not hold: the moderated-out participants the poller also
//! reads (`participants.mod = -1`), which no engine applies, and the
//! comment's `active` and `velocity`, which the poller does not read.
use std::collections::BTreeSet;

use polis_pca_kmeans::Tid;

/// The `comments.mod` value of a comment moderated out.
pub const MODERATED_OUT: i32 = -1;

/// The `comments.mod` value of a comment moderated in.
pub const MODERATED_IN: i32 = 1;

/// One `comments` row of the conversation, the columns the poll reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentRow {
    pub tid: Tid,
    /// `comments.mod` (NOT NULL in the schema).
    pub moderation: i32,
    /// `comments.is_meta` (NOT NULL in the schema).
    pub is_meta: bool,
    /// `comments.modified`, milliseconds since the epoch (nullable in the
    /// schema).
    pub modified: Option<i64>,
}

/// Which rows the poll reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cutoff {
    /// Every row, as the poller reads the table when it polls.
    Every,
    /// The rows whose `modified` is at or before T (milliseconds), and the
    /// rows whose `modified` is NULL.
    AtOrBefore(i64),
}

impl Cutoff {
    fn admits(self, row: &CommentRow) -> bool {
        match (self, row.modified) {
            (Self::Every, _) | (Self::AtOrBefore(_), None) => true,
            (Self::AtOrBefore(t), Some(modified)) => modified <= t,
        }
    }
}

/// What the poll returns (Python's `mod_out_tids`, `mod_in_tids`, `meta_tids`),
/// as sets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Polled {
    pub mod_out: BTreeSet<Tid>,
    pub mod_in: BTreeSet<Tid>,
    pub meta: BTreeSet<Tid>,
}

/// The moderation state one update hands the next: Python's
/// `Conversation.mod_out_tids`, `mod_in_tids`, `meta_tids`, `moderation_applied`
/// and `last_mod_timestamp`. `Default` is a new conversation's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModerationState {
    pub mod_out: BTreeSet<Tid>,
    pub mod_in: BTreeSet<Tid>,
    pub meta: BTreeSet<Tid>,
    pub applied: bool,
    pub last_mod_timestamp: Option<i64>,
}

impl ModerationState {
    /// The state Python's `Conversation.from_dict` restores from a stored
    /// document's `moderation` sets and `lastModTimestamp`: applied when any
    /// set is not empty, so a conversation whose sets were all emptied
    /// restores as not applied. (The document's participant set counts too in
    /// Python; it is not held here, and no engine fills it from a ban.)
    pub fn restored(
        mod_out: BTreeSet<Tid>,
        mod_in: BTreeSet<Tid>,
        meta: BTreeSet<Tid>,
        last_mod_timestamp: Option<i64>,
    ) -> Self {
        let applied = !(mod_out.is_empty() && mod_in.is_empty() && meta.is_empty());
        Self {
            mod_out,
            mod_in,
            meta,
            applied,
            last_mod_timestamp,
        }
    }
}

/// The poll (Python's `poll_moderation`): every admitted row, each comment
/// moderated out when its `mod` is -1, moderated in when it is 1, and meta
/// when `is_meta`; meta is not moderated out. The rows' order does not
/// matter.
pub fn poll(rows: &[CommentRow], cutoff: Cutoff) -> Polled {
    let mut polled = Polled::default();
    for row in rows.iter().filter(|row| cutoff.admits(row)) {
        match row.moderation {
            MODERATED_OUT => {
                polled.mod_out.insert(row.tid);
            }
            MODERATED_IN => {
                polled.mod_in.insert(row.tid);
            }
            _ => {}
        }
        if row.is_meta {
            polled.meta.insert(row.tid);
        }
    }
    polled
}

/// Python's kept-set rule (`update_moderation`, `if mod_out_tids: ...`): the
/// poll's set replaces the previous one only when it is not empty; an empty
/// poll keeps the previous set. Python's behaviour, reproduced: it keeps the
/// last comment moderated back in moderated out (and the last meta comment
/// meta, the last moderated-in comment in).
pub fn kept_unless_polled_empty(previous: &BTreeSet<Tid>, polled: &BTreeSet<Tid>) -> BTreeSet<Tid> {
    if polled.is_empty() {
        previous.clone()
    } else {
        polled.clone()
    }
}

/// The update (Python's `update_moderation` given the poll's lists): each set
/// by the kept-set rule, applied set, and the last moderation timestamp kept
/// (the poll carries none).
pub fn update(previous: &ModerationState, polled: &Polled) -> ModerationState {
    ModerationState {
        mod_out: kept_unless_polled_empty(&previous.mod_out, &polled.mod_out),
        mod_in: kept_unless_polled_empty(&previous.mod_in, &polled.mod_in),
        meta: kept_unless_polled_empty(&previous.meta, &polled.meta),
        applied: true,
        last_mod_timestamp: previous.last_mod_timestamp,
    }
}

/// The moderation state after one update: the poll of `rows` under `cutoff`,
/// then the update from `previous`.
pub fn moderation_state(
    rows: &[CommentRow],
    cutoff: Cutoff,
    previous: &ModerationState,
) -> ModerationState {
    update(previous, &poll(rows, cutoff))
}

#[cfg(test)]
mod tests;
