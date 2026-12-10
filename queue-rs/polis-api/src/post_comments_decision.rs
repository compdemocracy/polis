//! What Node would do with an admitted comment, as a value.
//!
//! Admission reads the conversation, the member and any existing comment with
//! the same text. `decide` turns that into the decision Node's handler
//! reaches (`server/src/routes/comments.ts`, `handle_POST_comments`), in
//! Node's order: the duplicate check, then the closed conversation, then the
//! insert.
//!
//! Strict moderation does not change the row Node stores: a participant's
//! comment is inserted active with `mod` 0 in a strict conversation exactly
//! as in any other (moderation state is read when comments are listed). What
//! it changes is what Node does after the insert: it counts the conversation's
//! unmoderated comments and emails its moderators, and it does not upsert the
//! notification task. Unless the moderators' email is switched on
//! (`post_comments_email`), the live handler must never store a comment in a
//! strict conversation; it hands that request to Node. The types here make that a property of the code: the insert takes a
//! `Writable`, the only constructor of a `Writable` is in `decide`, and
//! `decide` builds one only for a conversation that is not strict. A strict
//! conversation's comment is a `Modelled`: the same row, readable for
//! comparison with what Node stored, with no way to turn it into a
//! `Writable`.
//!
//! The parts of a decision the live handler does not read (the modelled row,
//! what follows the insert, the status) are read by this crate's tests and by
//! the mode that compares a decision with what Node stored. That mode takes
//! its decision through `Decision::observed`, never `Decision::live`: it
//! compares a strict conversation's comment as it compares any other, and
//! every row it is given is a `Modelled`, an ordinary conversation's too, so
//! nothing it holds can be inserted.
#![allow(dead_code)]
use crate::post_comments_text::CommentText;
use crate::votes::VoteChoice;

/// The value Node writes in `velocity` for every new comment.
pub(crate) const VELOCITY: f32 = 1.0;
/// Node's `polisTypes.mod.unmoderated`: where a participant's comment starts.
pub(crate) const UNMODERATED: i32 = 0;
/// Node's `polisTypes.mod.ok`: where a moderator's comment starts, and so a
/// seed comment, which only a moderator can contribute.
pub(crate) const MOD_OK: i32 = 1;

/// The comment row Node would insert for an admitted request, and the
/// author's vote it would store after it. Most columns the request does not
/// decide are constants for every request this handler admits (no language
/// detection): `velocity` 1, `active` true, `anon` false, `lang` and
/// `lang_confidence` null, `tid` and `created` assigned by the database.
/// Two follow `seed`: a member's comment, or a seed flag sent by someone
/// who does not moderate the conversation (Node ignores it), is `mod` 0
/// and `is_seed` false; a moderator's seed is `mod` 1 (`MOD_OK`) and
/// `is_seed` true, as Node's handler stores it.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub(crate) zid: i32,
    pub(crate) pid: i32,
    pub(crate) uid: i32,
    pub(crate) text: CommentText,
    /// The author's vote, only when the request carries one.
    pub(crate) vote: Option<VoteChoice>,
    /// A moderator's seed comment: the request carried the seed flag and its
    /// author moderates the conversation (Node's `is_seed && is_moderator`).
    pub(crate) seed: bool,
}

impl Row {
    pub(crate) const ACTIVE: bool = true;
    pub(crate) const ANON: bool = false;
    /// `is_seed` on an ordinary comment's row.
    pub(crate) const IS_SEED: bool = false;

    /// The `is_seed` column.
    pub(crate) fn is_seed(&self) -> bool {
        self.seed
    }

    /// The `mod` column: a seed is approved on arrival, as every moderator's
    /// comment is in Node; anything else starts unmoderated.
    pub(crate) fn moderation(&self) -> i32 {
        if self.seed { MOD_OK } else { UNMODERATED }
    }
}

/// The existing comment with the same text in the conversation. The unique
/// key on (zid, txt) allows at most one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Existing {
    pub(crate) tid: i32,
    pub(crate) pid: i32,
    pub(crate) created: Option<i64>,
}

/// What admission read.
#[derive(Clone, Debug)]
pub(crate) struct Admitted {
    pub(crate) zid: i32,
    pub(crate) pid: i32,
    pub(crate) uid: i32,
    pub(crate) active: bool,
    pub(crate) strict: bool,
    pub(crate) existing: Option<Existing>,
    /// A moderator's seed: the request carried the seed flag and admission
    /// found its author moderates the conversation. False for a seed flag
    /// from anyone else, which Node ignores.
    pub(crate) seed: bool,
}

/// A row the live handler may insert. Private field, no public constructor.
#[derive(Clone, Debug)]
pub(crate) struct Writable(Row);

impl Writable {
    pub(crate) fn row(&self) -> &Row {
        &self.0
    }

    /// The same row for the person a first contact creates, whose
    /// participant and user numbers are known only inside the transaction
    /// that creates them. Still only a row `decide` made writable.
    pub(crate) fn authored(&self, pid: i32, uid: i32) -> Self {
        let mut row = self.0.clone();
        row.pid = pid;
        row.uid = uid;
        Self(row)
    }
}

/// A row Node would store that this crate must not: the comment of a
/// conversation with strict moderation.
#[derive(Clone, Debug)]
pub(crate) struct Modelled(Row);

impl Modelled {
    pub(crate) fn row(&self) -> &Row {
        &self.0
    }
}

/// What Node does after the insert, besides the author's last-interaction
/// update it makes either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterInsert {
    /// Upsert the conversation's notification task.
    NotificationTask,
    /// Count the unmoderated comments and email the moderators; no task.
    ModeratorEmail,
}

#[derive(Clone, Debug)]
pub(crate) enum Store {
    Ordinary(Writable),
    Strict(Modelled),
}

impl Store {
    pub(crate) fn row(&self) -> &Row {
        match self {
            Self::Ordinary(row) => row.row(),
            Self::Strict(row) => row.row(),
        }
    }

    pub(crate) fn after_insert(&self) -> AfterInsert {
        match self {
            Self::Ordinary(_) => AfterInsert::NotificationTask,
            Self::Strict(_) => AfterInsert::ModeratorEmail,
        }
    }

    /// The row as a value to compare and never to write. A `Writable` can
    /// become a `Modelled`; nothing turns a `Modelled` back.
    fn into_modelled(self) -> Modelled {
        match self {
            Self::Ordinary(Writable(row)) => Modelled(row),
            Self::Strict(modelled) => modelled,
        }
    }
}

impl AfterInsert {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotificationTask => "notification_task",
            Self::ModeratorEmail => "moderator_email",
        }
    }
}

/// Node's answer to an admitted request.
#[derive(Clone, Debug)]
pub(crate) enum Outcome {
    /// 409 `polis_err_post_comment_duplicate`. The existing row is kept for
    /// a reader that must tell whose row it is; the live handler does not
    /// need it.
    Duplicate(Existing),
    /// 403 `polis_err_conversation_is_closed`.
    Closed,
    /// 200 `{tid, currentPid}`: the comment number the insert assigns and
    /// the row's `pid`.
    Store(Store),
}

#[derive(Clone, Debug)]
pub(crate) struct Decision {
    pub(crate) zid: i32,
    /// The conversation has strict moderation, whatever the outcome.
    pub(crate) strict: bool,
    pub(crate) outcome: Outcome,
}

/// What the live handler does with a decision.
#[derive(Debug)]
pub(crate) enum Live {
    /// Answer as Node does; nothing is written.
    Answer(u16, &'static str),
    /// Hand the request to Node before any write, with this reason.
    HandBack(&'static str),
    /// Insert the row.
    Write(Writable),
}

impl Decision {
    pub(crate) fn status(&self) -> u16 {
        match self.outcome {
            Outcome::Duplicate(_) => 409,
            Outcome::Closed => 403,
            Outcome::Store(_) => 200,
        }
    }

    /// The one place a decision becomes a write. A duplicate and a closed
    /// conversation are answered as Node answers them, strict or not: Node
    /// stores nothing and sends no email for either.
    pub(crate) fn live(self) -> Live {
        match self.outcome {
            Outcome::Duplicate(_) => Live::Answer(409, "polis_err_post_comment_duplicate"),
            Outcome::Closed => Live::Answer(403, "polis_err_conversation_is_closed"),
            Outcome::Store(Store::Strict(_)) => Live::HandBack("strict_moderation"),
            Outcome::Store(Store::Ordinary(row)) => Live::Write(row),
        }
    }

    /// `live`, for the live handler with the moderators' email switched on
    /// (`post_comments_email::SWITCH`): a strict conversation's comment is
    /// written too, and the handler sends the email after it is stored.
    /// Every other decision is `live`'s. Observe mode never calls this.
    pub(crate) fn live_emailing(self) -> Live {
        match self.outcome {
            Outcome::Store(Store::Strict(Modelled(row))) => Live::Write(Writable(row)),
            _ => self.live(),
        }
    }

    /// What observe mode compares with what Node did. Node's answers without
    /// a write are `live`'s; a comment Node stores is `Stored` whether or not
    /// the conversation has strict moderation, with what Node does after the
    /// insert. Its row is a `Modelled` in both cases, so observe mode never
    /// holds a row the insert accepts. `live` is unchanged by this: there a
    /// strict conversation's comment is still handed back.
    pub(crate) fn observed(self) -> Observed {
        match self.outcome {
            Outcome::Duplicate(_) => Observed::Answer(409, "polis_err_post_comment_duplicate"),
            Outcome::Closed => Observed::Answer(403, "polis_err_conversation_is_closed"),
            Outcome::Store(store) => Observed::Stored {
                after: store.after_insert(),
                row: store.into_modelled(),
            },
        }
    }
}

/// What observe mode does with a decision. There is no hand-back here: the
/// one decision `live` hands back, a strict conversation's comment, is
/// compared like any other.
#[derive(Debug)]
pub(crate) enum Observed {
    /// Node answers this without writing.
    Answer(u16, &'static str),
    /// Node stores this row, then does `after`. The row is for comparison:
    /// it cannot be inserted.
    Stored { row: Modelled, after: AfterInsert },
}

/// Node's order: an existing text answers 409 before a closed conversation
/// answers 403.
pub(crate) fn decide(admitted: &Admitted, text: CommentText, vote: Option<VoteChoice>) -> Decision {
    let outcome = if let Some(existing) = admitted.existing {
        Outcome::Duplicate(existing)
    } else if !admitted.active {
        Outcome::Closed
    } else {
        let row = Row {
            zid: admitted.zid,
            pid: admitted.pid,
            uid: admitted.uid,
            text,
            vote,
            seed: admitted.seed,
        };
        Outcome::Store(if admitted.strict {
            Store::Strict(Modelled(row))
        } else {
            Store::Ordinary(Writable(row))
        })
    };
    Decision {
        zid: admitted.zid,
        strict: admitted.strict,
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admitted(active: bool, strict: bool, duplicate: bool) -> Admitted {
        Admitted {
            zid: 1,
            pid: 2,
            uid: 3,
            active,
            strict,
            existing: duplicate.then_some(Existing {
                tid: 4,
                pid: 5,
                created: Some(6),
            }),
            seed: false,
        }
    }

    fn decided(active: bool, strict: bool, duplicate: bool, vote: Option<VoteChoice>) -> Decision {
        decide(
            &admitted(active, strict, duplicate),
            CommentText::new("generated".into()),
            vote,
        )
    }

    /// With the moderators' email switched on, a strict conversation's
    /// comment is written, with the row Node stores; a duplicate and a closed
    /// conversation are answered as before, and an ordinary comment is
    /// written as before.
    #[test]
    fn with_the_email_a_strict_conversation_is_written_and_nothing_else_changes() {
        for active in [true, false] {
            for strict in [true, false] {
                for duplicate in [true, false] {
                    let emailing =
                        decided(active, strict, duplicate, Some(VoteChoice::Agree)).live_emailing();
                    match (duplicate, active) {
                        (true, _) => assert!(matches!(
                            emailing,
                            Live::Answer(409, "polis_err_post_comment_duplicate")
                        )),
                        (false, false) => assert!(matches!(
                            emailing,
                            Live::Answer(403, "polis_err_conversation_is_closed")
                        )),
                        (false, true) => {
                            let Live::Write(writable) = emailing else {
                                panic!("an open conversation's comment is written");
                            };
                            let row = writable.row();
                            assert_eq!((row.zid, row.pid, row.uid), (1, 2, 3));
                            assert_eq!(row.vote, Some(VoteChoice::Agree));
                            assert_eq!(row.moderation(), UNMODERATED);
                        }
                    }
                }
            }
        }
    }

    /// Every combination of what admission can read. The live handler gets a
    /// row to write only from an open, non-strict conversation with no
    /// existing text; in a strict conversation it never does.
    #[test]
    fn live_never_writes_a_strict_conversation_and_keeps_nodes_order() {
        for active in [true, false] {
            for strict in [true, false] {
                for duplicate in [true, false] {
                    let decision = decided(active, strict, duplicate, None);
                    assert_eq!(decision.strict, strict);
                    let status = decision.status();
                    let live = decision.live();
                    match (duplicate, active, strict) {
                        (true, _, _) => {
                            assert_eq!(status, 409);
                            assert!(matches!(
                                live,
                                Live::Answer(409, "polis_err_post_comment_duplicate")
                            ));
                        }
                        (false, false, _) => {
                            assert_eq!(status, 403);
                            assert!(matches!(
                                live,
                                Live::Answer(403, "polis_err_conversation_is_closed")
                            ));
                        }
                        (false, true, true) => {
                            assert_eq!(status, 200);
                            assert!(matches!(live, Live::HandBack("strict_moderation")));
                        }
                        (false, true, false) => {
                            assert_eq!(status, 200);
                            assert!(matches!(live, Live::Write(_)));
                        }
                    }
                }
            }
        }
    }

    /// The row Node stores in a strict conversation is the row it stores in
    /// any other; only what follows the insert differs.
    #[test]
    fn a_strict_conversation_gets_the_same_row_and_another_notification() {
        for vote in [
            None,
            Some(VoteChoice::Agree),
            Some(VoteChoice::Disagree),
            Some(VoteChoice::Pass),
        ] {
            let strict = decided(true, true, false, vote);
            let ordinary = decided(true, false, false, vote);
            let (Outcome::Store(strict), Outcome::Store(ordinary)) =
                (strict.outcome, ordinary.outcome)
            else {
                panic!("both are stored by Node");
            };
            assert!(matches!(strict, Store::Strict(_)));
            assert!(matches!(ordinary, Store::Ordinary(_)));
            let (a, b) = (strict.row(), ordinary.row());
            assert_eq!((a.zid, a.pid, a.uid, a.vote), (b.zid, b.pid, b.uid, b.vote));
            assert_eq!(a.vote, vote);
            assert_eq!(a.text.bytes(), b.text.bytes());
            assert_eq!(strict.after_insert(), AfterInsert::ModeratorEmail);
            assert_eq!(ordinary.after_insert(), AfterInsert::NotificationTask);
        }
    }

    /// Observe mode's reading of every combination: the same answers as
    /// live where Node writes nothing; and where Node stores the comment, the
    /// same row, strict or not, with what follows the insert. Live's reading
    /// of the same decisions is unchanged: a strict conversation is handed
    /// back there.
    #[test]
    fn observe_compares_a_strict_conversation_and_live_still_hands_it_back() {
        for active in [true, false] {
            for strict in [true, false] {
                for duplicate in [true, false] {
                    let vote = Some(VoteChoice::Agree);
                    let observed = decided(active, strict, duplicate, vote).observed();
                    let live = decided(active, strict, duplicate, vote).live();
                    match (duplicate, active, strict) {
                        (true, _, _) | (false, false, _) => {
                            let (Observed::Answer(a, b), Live::Answer(c, d)) = (&observed, &live)
                            else {
                                panic!("{observed:?} {live:?}");
                            };
                            assert_eq!((a, b), (c, d));
                        }
                        (false, true, _) => {
                            let Observed::Stored { row, after } = &observed else {
                                panic!("{observed:?}");
                            };
                            assert_eq!(
                                *after,
                                if strict {
                                    AfterInsert::ModeratorEmail
                                } else {
                                    AfterInsert::NotificationTask
                                }
                            );
                            let row = row.row();
                            assert_eq!((row.zid, row.pid, row.uid, row.vote), (1, 2, 3, vote));
                            assert_eq!(row.text.bytes(), "generated".len());
                            if strict {
                                assert!(matches!(live, Live::HandBack("strict_moderation")));
                            } else {
                                assert!(matches!(live, Live::Write(_)));
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(AfterInsert::NotificationTask.as_str(), "notification_task");
        assert_eq!(AfterInsert::ModeratorEmail.as_str(), "moderator_email");
    }

    /// A moderator's seed is the row Node stores for it: approved on arrival
    /// and marked a seed, with the same author, text and vote; it is decided
    /// in Node's order like any other comment, and in a strict conversation
    /// live still hands it back (the moderators' email follows the insert).
    #[test]
    fn a_seed_is_approved_and_marked_and_decided_like_any_comment() {
        for strict in [true, false] {
            let seeded = decide(
                &Admitted {
                    seed: true,
                    ..admitted(true, strict, false)
                },
                CommentText::new("generated".into()),
                Some(VoteChoice::Pass),
            );
            let Outcome::Store(store) = &seeded.outcome else {
                panic!("Node stores a seed");
            };
            let row = store.row();
            assert!(row.is_seed());
            assert_eq!(row.moderation(), MOD_OK);
            assert_eq!(
                (row.zid, row.pid, row.uid, row.vote),
                (1, 2, 3, Some(VoteChoice::Pass))
            );
            assert_eq!(
                store.after_insert(),
                if strict {
                    AfterInsert::ModeratorEmail
                } else {
                    AfterInsert::NotificationTask
                }
            );
            match seeded.live() {
                Live::Write(writable) => {
                    assert!(!strict);
                    assert!(writable.row().is_seed());
                }
                Live::HandBack(reason) => {
                    assert!(strict);
                    assert_eq!(reason, "strict_moderation");
                }
                Live::Answer(..) => panic!("a seed is stored"),
            }
        }
        let ordinary = decided(true, false, false, None);
        let Outcome::Store(store) = &ordinary.outcome else {
            panic!("Node stores it");
        };
        assert!(!store.row().is_seed());
        assert_eq!(store.row().moderation(), UNMODERATED);
        for (active, duplicate, status) in [(true, true, 409), (false, false, 403)] {
            let seeded = decide(
                &Admitted {
                    seed: true,
                    ..admitted(active, false, duplicate)
                },
                CommentText::new("generated".into()),
                None,
            );
            assert_eq!(seeded.status(), status);
        }
    }
}
