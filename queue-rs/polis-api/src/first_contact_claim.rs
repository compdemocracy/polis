//! A first contact's claim on its COMMIT: the one decision between the
//! request, whose wait for an answer can run out, and the worker, whose
//! transaction cannot be stopped from outside once it has begun.
//!
//! The worker claims its COMMIT as the very last step inside the transaction
//! (`commit`). The request, when its wait has run out with no answer,
//! abandons the write (`abandon`). Whichever comes first decides:
//!
//! - abandoned first: the worker's claim fails and it rolls back whenever it
//!   gets there, so nothing is written, or ever will be, and the request may
//!   hand the write back to Node;
//! - claimed first: the request may not hand it back (Node would write it a
//!   second time), and waits for the worker's outcome instead, which the
//!   transaction's own bounds and the first contact's connections bound.
//!
//! The vote writer's first contact keeps the same protocol inside its own
//! outcome (`post_votes::FirstVoteOutcome`), fused with what a vote's reply
//! needs. The comment writer's first contact uses this type, and the vote
//! writer's second look at a COMMIT whose acknowledgement was lost
//! (`post_votes::look_at_commit`).

use std::sync::atomic::{AtomicU8, Ordering};

const UNDECIDED: u8 = 0;
const ABANDONED: u8 = 1;
const COMMITTING: u8 = 2;

/// Undecided, abandoned or committing; it moves only once, out of undecided.
#[derive(Default)]
pub(crate) struct Claim(AtomicU8);

impl Claim {
    /// The request past its wait, or a worker's side that can no longer
    /// reach its COMMIT. True when the write is abandoned (now or before):
    /// no work of it can commit any more. False when the worker has claimed
    /// its COMMIT: only the worker's outcome may answer.
    pub(crate) fn abandon(&self) -> bool {
        match self
            .0
            .compare_exchange(UNDECIDED, ABANDONED, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => true,
            Err(now) => now == ABANDONED,
        }
    }

    /// The worker, immediately before COMMIT: true when it may commit, false
    /// when the write was abandoned and the worker must roll back.
    pub(crate) fn commit(&self) -> bool {
        self.0
            .compare_exchange(UNDECIDED, COMMITTING, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::Claim;

    #[test]
    fn an_abandoned_write_can_never_be_claimed() {
        let claim = Claim::default();
        assert!(claim.abandon());
        assert!(!claim.commit());
        // Asked again, it is still abandoned.
        assert!(claim.abandon());
        assert!(!claim.commit());
    }

    #[test]
    fn a_claimed_commit_can_never_be_abandoned() {
        let claim = Claim::default();
        assert!(claim.commit());
        assert!(!claim.abandon());
        // The claim is taken once.
        assert!(!claim.commit());
        assert!(!claim.abandon());
    }

    #[test]
    fn of_a_race_exactly_one_side_wins() {
        for _ in 0..200 {
            let claim = std::sync::Arc::new(Claim::default());
            let other = claim.clone();
            let worker = std::thread::spawn(move || other.commit());
            let abandoned = claim.abandon();
            let committed = worker.join().unwrap();
            assert_ne!(abandoned, committed);
        }
    }
}
