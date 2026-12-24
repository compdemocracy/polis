//! The capture from the atoms: the fields of the Python engine's document that
//! name an update, computed from rows of `votes` and `comments` instead of
//! read from Python's document. A pure function: rows in, fields out. Nothing
//! here reads the database, and nothing calls it yet.
//!
//! The fields, by the names the document carries them under
//! (`DOCUMENT_FIELDS`): `lastVoteTimestamp` (T, the newest vote time the update
//! covers), `mod-out`, `mod-in`, `meta-tids`, `tids` and `lastModTimestamp`.
//! Each is what the live Python poller's update writes
//! (`delphi/polismath`): `Conversation.update_votes`, then, when the update
//! polls moderation, `PostgresClient.poll_moderation` and
//! `Conversation.update_moderation`, then `recompute`, then the writer's document
//! (`to_dict`, `_apply_legacy_blob_shape`, and for a conversation with no vote
//! `empty_contract_payloads`). The moderation sets come from the moderation
//! reader (`crate::moderation`), reused as it is.
//!
//! The rules, each Python's, each with a test:
//!
//! - **T.** The previous update's T, raised to the newest `created` among the
//!   update's vote rows (`advance_watermark`, then `max` in `update_votes`); it never
//!   falls. A row whose `created` is NULL raises nothing. A new conversation
//!   starts at 0 (the poller's `Conversation(zid, last_updated=1)` floored to 0).
//!   An update with no vote row keeps the previous T.
//! - **`tids`.** Every comment that has a vote, in the order of its first vote
//!   in the rows as the updates hand them over (`tid_arrival_order`): the previous
//!   update's order, then the comments new in this update in the order of their
//!   first row. The order is the rows' order, not `created`: two votes with the
//!   same `created` on two new comments come in the order given, and a later row
//!   with an older `created` still comes after. The Python poller reads its rows
//!   ordered by comment, participant and `created` (`_vote_rows`; `poll_order` sorts
//!   so); the public recordings hand them over in time order. Moderation never
//!   removes a comment from `tids` (a moderated-out column is zeroed, kept).
//! - **The vote values.** Each row's stored value is decoded through the one
//!   storage convention (`StorageConvention::CURRENT`); the value itself changes
//!   none of these fields. A NULL refuses the update, as the Python poll fails
//!   on it. A value the convention cannot decode refuses it too, as the Rust
//!   votes reader does (`super::votes`). The Python poll reads one instead: it
//!   takes the sign of the stored value times the storage sign, so a stored 2
//!   counts as a disagree and its comment enters `tids`.
//! - **Whether moderation is polled** (`ModerationRead`). The poller's warm update
//!   polls when its moderation poll delivers a change; its cold rebuild
//!   (`_load_or_init`) polls always. The moderation poll is the poller's window
//!   (`ModerationWindow` in `poller/service.py`, `_poll_moderation_once`): it
//!   reads the comment rows whose `modified` is above its lower bound, the
//!   watermark less the overlap (`MODERATION_OVERLAP_MS`, the poller's default),
//!   and delivers each row whose key (`ModerationKey`: the comment, `modified`,
//!   `mod` and `is_meta`, `_moderation_key`) the poll before did not already
//!   handle. So a change stamped at the same millisecond as the last poll (a
//!   moderating transaction that began before that poll and committed after it),
//!   or committed late with a stamp below the watermark but inside the overlap,
//!   is a change and is polled; a row the previous poll read as it is now is
//!   not. A row whose `modified` is NULL never starts a poll (the poll's
//!   `modified > lower` never reads it) but is read by a poll that runs.
//! - **`mod-out`, `mod-in`, `meta-tids`.** The moderation reader's state after
//!   the update: the kept-set rule included (an empty polled list keeps the
//!   previous set). `mod-out` and `mod-in` are null until a poll has been applied;
//!   `meta-tids` is never null.
//! - **No vote yet** (the empty contract): T is 0, `tids` is empty, and `mod-out` and
//!   `mod-in` are lists (never null) of the sets held, applied or not.
//! - **`lastModTimestamp`.** Null whenever the conversation has a vote: the
//!   recompute clears it before its steps. With no vote the recompute returns
//!   first, and the previous update's value is kept (a poll carries none).
//!
//! What it does not compute: the document's lists' order for `mod-out`,
//! `mod-in` and `meta-tids` (CPython's set order, the document writer's), and
//! every field the math steps compute (`in-conv`, `pca`, the clusters).
use std::collections::BTreeSet;
use std::fmt;

use polis_pca_kmeans::votes::StorageConvention;
use polis_pca_kmeans::{Pid, Tid};

use crate::moderation::{self, CommentRow, Cutoff, ModerationState};

/// The document fields this capture computes, by the names the Python engine
/// writes them under, in the order `DocumentFields` holds them.
pub const DOCUMENT_FIELDS: [&str; 6] = [
    "lastVoteTimestamp",
    "mod-out",
    "mod-in",
    "meta-tids",
    "tids",
    "lastModTimestamp",
];

/// One `votes` row as stored: the columns the capture reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoteRow {
    pub pid: Pid,
    pub tid: Tid,
    /// `votes.vote` as stored (nullable, no CHECK in the schema), decoded only
    /// through `StorageConvention::CURRENT`.
    pub stored: Option<i32>,
    /// `votes.created`, milliseconds since the epoch (nullable in the schema).
    pub created: Option<i64>,
}

/// What one update hands the next: the parts of the Python engine's
/// conversation these fields follow from. `Default` is a new conversation's
/// (the poller's cold start).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Carried {
    /// T so far (`Conversation.last_updated`).
    pub t: i64,
    /// The comments with a vote, in first-vote order (`tid_arrival_order`).
    pub tid_order: Vec<Tid>,
    /// The moderation reader's state.
    pub moderation: ModerationState,
    /// The newest `comments.modified` admitted at the previous update; none
    /// when no row with a stamp has been read (the moderation poll's
    /// watermark).
    pub moderation_stamp: Option<i64>,
    /// The moderation poll's lower bound: it reads the rows whose `modified`
    /// is above it; none reads every row with a stamp (the poller's
    /// `ModerationWindow.lower`).
    pub moderation_lower: Option<i64>,
    /// The rows the previous poll read that are above the lower bound, by
    /// their key: a row read again as it was is not a change (the poller's
    /// `ModerationWindow.handled`).
    pub moderation_handled: BTreeSet<ModerationKey>,
}

/// A comment row as the moderation poll keys it (`_moderation_key` in
/// `poller/service.py`): the comment, `modified`, `mod` and `is_meta`. Two
/// changes to one comment can carry the same `modified`, so the moderation
/// state is part of the key.
pub type ModerationKey = (Tid, i64, i32, bool);

/// How far below its watermark the moderation poll reads, in milliseconds:
/// the poller's default (`DEFAULT_MODERATION_OVERLAP_MS`,
/// `POLL_MODERATION_OVERLAP_MS` unset, `delphi/polismath/poller/__init__.py`).
pub const MODERATION_OVERLAP_MS: i64 = 60_000;

/// When an update polls moderation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModerationRead {
    /// The warm update's rule: when the moderation poll delivers a change.
    WhenChanged,
    /// The cold rebuild's rule (`_load_or_init`): always.
    Always,
}

/// The fields as the document carries them; a set's order is not held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentFields {
    /// `lastVoteTimestamp`: T.
    pub last_vote_timestamp: i64,
    /// `mod-out`; none is null.
    pub mod_out: Option<BTreeSet<Tid>>,
    /// `mod-in`; none is null.
    pub mod_in: Option<BTreeSet<Tid>>,
    /// `meta-tids`.
    pub meta_tids: BTreeSet<Tid>,
    /// `tids`, in its order.
    pub tids: Vec<Tid>,
    /// `lastModTimestamp`; none is null.
    pub last_mod_timestamp: Option<i64>,
}

/// One update's capture: the fields, whether moderation was polled, and what
/// the next update starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtomCapture {
    pub fields: DocumentFields,
    pub polled: bool,
    pub next: Carried,
}

/// Why an update is refused. Nothing is captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomsError {
    /// Stored values the convention cannot decode: NULL, and anything else
    /// that is not agree, disagree or pass, counted.
    Undecodable { null: u64, invalid: u64 },
}

impl fmt::Display for AtomsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undecodable { null, invalid } => write!(
                f,
                "math_atoms_undecodable: {null} null, {invalid} out of range"
            ),
        }
    }
}

impl std::error::Error for AtomsError {}

/// Every row's stored value decodes, or the counts of those that do not.
pub fn decodable(rows: &[VoteRow]) -> Result<(), AtomsError> {
    let (mut null, mut invalid) = (0u64, 0u64);
    for row in rows {
        match row.stored {
            None => null += 1,
            raw @ Some(_) => {
                if StorageConvention::CURRENT.decode(raw).is_none() {
                    invalid += 1;
                }
            }
        }
    }
    if null == 0 && invalid == 0 {
        Ok(())
    } else {
        Err(AtomsError::Undecodable { null, invalid })
    }
}

/// T after the rows: the previous T raised to the newest non-NULL `created`.
pub fn newest_vote(previous: i64, rows: &[VoteRow]) -> i64 {
    rows.iter()
        .filter_map(|row| row.created)
        .fold(previous, i64::max)
}

/// The first-vote order after the rows: the previous order, then each comment
/// not yet in it, in the order of its first row.
pub fn arrival_order(previous: &[Tid], rows: &[VoteRow]) -> Vec<Tid> {
    let mut seen: BTreeSet<Tid> = previous.iter().copied().collect();
    let mut order = previous.to_vec();
    for row in rows {
        if seen.insert(row.tid) {
            order.push(row.tid);
        }
    }
    order
}

/// The rows in the order the Python poller reads them (`_vote_rows`: comment,
/// participant, `created`), the order the Rust votes reader reads them in too;
/// rows equal in those keep their order.
pub fn poll_order(rows: &mut [VoteRow]) {
    rows.sort_by_key(|row| (row.tid, row.pid, row.created));
}

/// The moderation stamp of the comment rows `cutoff` admits: the newest
/// non-NULL `modified`; none when no admitted row has one.
pub fn moderation_stamp(comments: &[CommentRow], cutoff: Cutoff) -> Option<i64> {
    comments
        .iter()
        .filter(|row| admitted(cutoff, row))
        .filter_map(|row| row.modified)
        .max()
}

/// The moderation reader's cutoff rule (`moderation::Cutoff`), for the stamp.
fn admitted(cutoff: Cutoff, row: &CommentRow) -> bool {
    match (cutoff, row.modified) {
        (Cutoff::Every, _) | (Cutoff::AtOrBefore(_), None) => true,
        (Cutoff::AtOrBefore(t), Some(modified)) => modified <= t,
    }
}

/// The keys of the comment rows `cutoff` admits that the moderation poll
/// reads: those whose `modified` is above `lower` (every row with a stamp
/// when it is none); a row whose `modified` is NULL is never read.
pub fn read_by_the_poll(
    comments: &[CommentRow],
    cutoff: Cutoff,
    lower: Option<i64>,
) -> Vec<ModerationKey> {
    comments
        .iter()
        .filter(|row| admitted(cutoff, row))
        .filter_map(|row| {
            let modified = row.modified?;
            // None is below every stamp.
            (Some(modified) > lower).then_some((row.tid, modified, row.moderation, row.is_meta))
        })
        .collect()
}

/// Whether an update polls moderation: always on the cold rebuild; on the warm
/// update when the poll read a row the previous poll did not handle.
pub fn polls(
    read: ModerationRead,
    handled: &BTreeSet<ModerationKey>,
    read_now: &[ModerationKey],
) -> bool {
    match read {
        ModerationRead::Always => true,
        ModerationRead::WhenChanged => read_now.iter().any(|key| !handled.contains(key)),
    }
}

/// The poll's window after it read `read_now` and its watermark moved to
/// `watermark` (`ModerationWindow.advanced`): the lower bound rises to the
/// watermark less the overlap and never falls, and the rows read above it are
/// handled.
pub fn advanced(
    lower: Option<i64>,
    watermark: Option<i64>,
    read_now: &[ModerationKey],
) -> (Option<i64>, BTreeSet<ModerationKey>) {
    let lower = lower.max(watermark.map(|w| w.saturating_sub(MODERATION_OVERLAP_MS)));
    let handled = read_now
        .iter()
        .filter(|(_, modified, _, _)| Some(*modified) > lower)
        .copied()
        .collect();
    (lower, handled)
}

/// One update: `votes`, the vote rows the update reads, in the order they are
/// handed over (the caller's read decides which rows these are); `comments`, the
/// conversation's comment rows; `cutoff`, which of them are read; `read`, when
/// moderation is polled. Refused, with nothing captured, when a stored value
/// does not decode.
pub fn capture(
    previous: &Carried,
    votes: &[VoteRow],
    comments: &[CommentRow],
    cutoff: Cutoff,
    read: ModerationRead,
) -> Result<AtomCapture, AtomsError> {
    decodable(votes)?;
    let t = newest_vote(previous.t, votes);
    let tid_order = arrival_order(&previous.tid_order, votes);
    let stamp = moderation_stamp(comments, cutoff);
    let read_now = read_by_the_poll(comments, cutoff, previous.moderation_lower);
    let polled = polls(read, &previous.moderation_handled, &read_now);
    let watermark = stamp.max(previous.moderation_stamp);
    let (moderation_lower, moderation_handled) =
        advanced(previous.moderation_lower, watermark, &read_now);
    let mut held = if polled {
        moderation::moderation_state(comments, cutoff, &previous.moderation)
    } else {
        previous.moderation.clone()
    };
    let has_votes = !tid_order.is_empty();
    if has_votes {
        // The recompute clears it before its steps.
        held.last_mod_timestamp = None;
    }
    let fields = if has_votes {
        DocumentFields {
            last_vote_timestamp: t,
            mod_out: held.applied.then(|| held.mod_out.clone()),
            mod_in: held.applied.then(|| held.mod_in.clone()),
            meta_tids: held.meta.clone(),
            tids: tid_order.clone(),
            last_mod_timestamp: None,
        }
    } else {
        // The empty contract.
        DocumentFields {
            last_vote_timestamp: 0,
            mod_out: Some(held.mod_out.clone()),
            mod_in: Some(held.mod_in.clone()),
            meta_tids: held.meta.clone(),
            tids: Vec::new(),
            last_mod_timestamp: held.last_mod_timestamp,
        }
    };
    Ok(AtomCapture {
        fields,
        polled,
        next: Carried {
            t,
            tid_order,
            moderation: held,
            moderation_stamp: watermark,
            moderation_lower,
            moderation_handled,
        },
    })
}

#[cfg(test)]
mod tests;
