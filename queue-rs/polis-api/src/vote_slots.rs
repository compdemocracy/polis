//! Only a PostgreSQL lock rejection followed by an acknowledged rollback
//! can move a member vote from a fast slot to the single waiting slot.
//! There is no ownership or ordering state keyed by voter.
use super::*;
use postgres::error::{Severity, SqlState};
use std::{sync::atomic::AtomicBool, time::Instant};
use tokio::sync::Semaphore;

pub(super) struct VoteSlots {
    pub(super) fast: Arc<Semaphore>,
    slow: Semaphore,
    #[cfg(all(test, feature = "db-tests"))]
    pub(super) transfers: std::sync::atomic::AtomicUsize,
}

impl Default for VoteSlots {
    fn default() -> Self {
        Self {
            fast: Arc::new(Semaphore::new(writer_limits().size - 1)),
            slow: Semaphore::new(1),
            #[cfg(all(test, feature = "db-tests"))]
            transfers: Default::default(),
        }
    }
}

pub(super) struct VotePlan {
    pub(super) slots: Arc<VoteSlots>,
    pub(super) ingress: tokio::time::Instant,
    pub(super) waiting: Arc<AtomicBool>,
}

pub(super) enum Attempt {
    Stored(AcceptedVote),
    Locked,
    Failed(Outcome),
}

const FAST: &str = "SET LOCAL lock_timeout='5ms';
    SET LOCAL statement_timeout FROM CURRENT;
    SET LOCAL idle_in_transaction_session_timeout='1s'";

#[derive(Debug)]
struct Expired;

impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("vote deadline")
    }
}

impl std::error::Error for Expired {}

impl VotePlan {
    pub(super) fn new(writer: &Writer, ingress: tokio::time::Instant) -> Self {
        Self {
            ingress,
            slots: writer.slots.clone(),
            waiting: Arc::default(),
        }
    }

    pub(super) async fn append(
        &self,
        pool: &Arc<db::Pool>,
        admitted: &Admitted,
        fields: &ParsedFields,
        alarm: (Duration, impl Fn() + Clone + Send + 'static),
    ) -> Result<Attempt> {
        let bound = self.ingress + wait::VOTE_BOUND;
        let io = (self.ingress + wait::VOTE_IO).into_std();

        for slow in [false, true] {
            let slots = if slow {
                &self.slots.slow
            } else {
                &self.slots.fast
            };
            let Ok(permit) = tokio::time::timeout_at(bound, slots.acquire()).await else {
                return Ok(Attempt::Locked);
            };
            let permit = permit?;
            if tokio::time::Instant::now() >= bound {
                return Ok(Attempt::Locked);
            }
            let a = admitted.clone();
            let f = fields.clone();
            let fast_budget = pool.statement_timeout();
            let result = pool
                .with_writer_transaction_until(
                    Some((alarm.0, Box::new(alarm.1.clone()))),
                    if slow { TRANSACTION_BOUNDS } else { FAST },
                    Some(io),
                    move |tx| attempt(tx, &a, &f, bound.into_std(), slow, fast_budget),
                )
                .await;
            // The pool task has returned its connection and its permit.
            drop(permit);
            match result? {
                Attempt::Locked if !slow => {
                    #[cfg(all(test, feature = "db-tests"))]
                    self.slots.transfers.fetch_add(1, Ordering::SeqCst);
                    self.waiting.store(true, Ordering::Release);
                }
                result => return Ok(result),
            }
        }
        unreachable!()
    }
}

fn attempt(
    tx: &mut postgres::Transaction<'_>,
    a: &Admitted,
    fields: &ParsedFields,
    bound: Instant,
    slow: bool,
    fast_budget: Duration,
) -> Result<db::WriterTx<Attempt>> {
    let failed = || db::WriterTx::Abort(Attempt::Failed(Outcome::Failure(500, FAILED_WRITE)));
    // Bound the whole fast transaction as well as individual lock waits.
    if !slow {
        tx.set_deadline(Some(
            (Instant::now() + fast_budget + Duration::from_millis(100))
                .min(bound + (wait::VOTE_IO - wait::VOTE_BOUND)),
        ));
    }
    let vote = append_choice(tx, a, fields, !slow, |tx| {
        let ms = bound.saturating_duration_since(Instant::now()).as_millis();
        if ms == 0 {
            return Err(Expired.into());
        }
        if slow {
            // PostgreSQL restarts lock_timeout at each lock. Debit earlier
            // statements, cap the whole statement too, and check the clock
            // again before COMMIT. Zero would disable either timeout.
            tx.batch_execute(&format!(
                "SET LOCAL lock_timeout='{ms}ms'; SET LOCAL statement_timeout='{}ms'",
                ms + 1
            ))?;
        }
        Ok(())
    });
    match vote {
        Ok(_) if Instant::now() >= bound => Ok(failed()),
        Ok(vote) => Ok(db::WriterTx::Commit(Attempt::Stored(vote))),
        Err(error) if error.is::<Expired>() => Ok(failed()),
        Err(error) => {
            let Some(db) = error
                .downcast_ref::<postgres::Error>()
                .and_then(postgres::Error::as_db_error)
                .filter(|db| db.parsed_severity() == Some(Severity::Error))
            else {
                return Err(error);
            };
            Ok(match *db.code() {
                SqlState::LOCK_NOT_AVAILABLE => db::WriterTx::Abort(Attempt::Locked),
                SqlState::UNIQUE_VIOLATION => db::WriterTx::Abort(Attempt::Failed(
                    Outcome::Failure(406, "polis_err_vote_duplicate"),
                )),
                _ => failed(),
            })
        }
    }
}
