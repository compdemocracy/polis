//! The math jobs' readers: pure functions over a connection the caller
//! supplies, with no dependency on any worker loop. Each read runs in its own
//! read-only transaction with its own statement timeout and returns before
//! any computation starts, so no transaction is ever held across one.
//!
//! - `capture`: one statement over one `math_main` row (a conversation and a
//!   math label): the update's tick, the moment its votes run up to (T), and
//!   the fields of the Python engine's document the steps read or compare,
//!   each named, kept as stored (the centres on the served axis). A typed
//!   `Capture` with a canonical byte form, its SHA-256 and a source id naming
//!   the update.
//! - `votes`: every `votes` row of the conversation created at or before T,
//!   read in pages, decoded through the one storage convention
//!   (`polis_pca_kmeans::votes::StorageConvention`, polis-contracts' vote module
//!   compiled in) into the fold's `Vote`, with the identity of the read
//!   (T, the row count, a SHA-256 over the rows in a fixed order).
//!
//! - `compare`: one update of the three steps against the document its capture
//!   holds, a pure function (the worker's reads and log line around it are in
//!   `jobs::math::observe`).
//!
//! The two readers take only `ACCESS SHARE` locks (plain `SELECT`s), which conflict with
//! no insert and no other read: a vote, a comment or a next-comment request
//! never waits on them.
pub mod canonical;
pub mod capture;
pub mod compare;
pub mod votes;

use postgres::{Client, IsolationLevel, Transaction};
use std::time::Duration;

/// How long a read waits for a lock before it gives up. Only a statement
/// that takes `ACCESS EXCLUSIVE` (a migration's `ALTER TABLE`) can make a
/// plain `SELECT` wait.
const LOCK_TIMEOUT_MS: u128 = 1_000;

/// Opens a read-only transaction with the read's limits set in the session
/// for this transaction only (`SET LOCAL`): the statement timeout, the lock
/// timeout, and the same bound on time idle inside the transaction.
fn read_only(
    client: &mut Client,
    isolation: IsolationLevel,
    statement_timeout: Duration,
) -> Result<Transaction<'_>, postgres::Error> {
    let mut tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(isolation)
        .start()?;
    let ms = statement_timeout.as_millis().clamp(1, i32::MAX as u128);
    tx.batch_execute(&format!(
        "SET LOCAL statement_timeout = {ms}; SET LOCAL lock_timeout = {LOCK_TIMEOUT_MS}; SET LOCAL idle_in_transaction_session_timeout = {ms}"
    ))?;
    Ok(tx)
}

/// Lowercase hex SHA-256 of exact bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::jobs::sha256_hex(bytes)
}
