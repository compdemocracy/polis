//! Shared primary transaction policy for staged identity writes.
use postgres::{Client, Error, IsolationLevel, Transaction};
use std::time::{Duration, Instant};

/// Upper bound on sending `ROLLBACK` after a non-fatal `COMMIT` error.
/// Keeps teardown inside the first-contact reply margin even if the transport
/// stalls right after delivering an `ErrorResponse`.
const FAILED_COMMIT_ROLLBACK_BOUND: Duration = Duration::from_millis(50);

pub(crate) fn begin(client: &mut Client) -> Result<Transaction<'_>, Error> {
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'; SET LOCAL idle_in_transaction_session_timeout='5s'")?;
    Ok(tx)
}

fn is_fatal_commit_error(error: &Error) -> bool {
    error.is_closed()
        || error.as_db_error().is_some_and(|db| {
            matches!(
                db.parsed_severity(),
                Some(postgres::error::Severity::Fatal | postgres::error::Severity::Panic)
            ) || matches!(db.severity(), "FATAL" | "PANIC")
        })
}

/// After a `COMMIT` that failed. The driver counts a transaction as finished
/// from the moment it sends `COMMIT`, so `Transaction::drop` sends no
/// `ROLLBACK`. If the transport is already closed or PostgreSQL terminated the
/// session with `FATAL`/`PANIC` (such as `idle_in_transaction_session_timeout`,
/// `25P03`), drop the socket immediately without sending another statement or
/// blocking for TCP `FIN`. For a non-fatal `ERROR`, issue a tightly bounded
/// `ROLLBACK` so a healthy caller session can be reused while a stalled
/// transport closes promptly instead of blocking for the full I/O timeout.
pub(crate) fn end_failed_commit(client: &mut Client, error: &Error) {
    if client.is_closed() || is_fatal_commit_error(error) {
        client.close_now();
        return;
    }
    client.set_deadline(Some(Instant::now() + FAILED_COMMIT_ROLLBACK_BOUND));
    if client.batch_execute("ROLLBACK").is_err() {
        client.close_now();
    }
    client.set_deadline(None);
}
