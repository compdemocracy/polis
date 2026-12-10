//! Shared primary transaction policy for staged identity writes.
use postgres::{Client, Error, IsolationLevel, Transaction};

pub(crate) fn begin(client: &mut Client) -> Result<Transaction<'_>, Error> {
    let mut tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute("SET LOCAL lock_timeout='5s'; SET LOCAL statement_timeout='5s'; SET LOCAL idle_in_transaction_session_timeout='5s'")?;
    Ok(tx)
}

/// After a `COMMIT` that failed. The driver counts a transaction as finished
/// from the moment it sends `COMMIT`, so `Transaction::drop` sends no
/// `ROLLBACK`. If PostgreSQL ended the session with a `FATAL` error (such as
/// `idle_in_transaction_session_timeout`, `25P03`) and closed the socket,
/// `client.is_closed()` can still be `false` until the next I/O reads EOF; a
/// pool checking `!client.is_closed()` would then hand the dead socket to the
/// next caller. If PostgreSQL instead refused `COMMIT` with a non-fatal
/// `ERROR` while keeping the session inside an aborted transaction, the next
/// caller's `BEGIN` would fail. Sending `ROLLBACK` handles both without ever
/// changing what the failed `COMMIT` stored.
pub(crate) fn end_failed_commit(client: &mut Client) {
    let _ = client.batch_execute("ROLLBACK");
}
