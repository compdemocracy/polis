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

use crate::jobs::rpc::DbError;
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

/// The SQLSTATE an error of the database carries. None when the connection
/// itself failed, or when the answer could not be read.
pub fn sql_state(e: &postgres::Error) -> Option<&str> {
    e.code().map(postgres::error::SqlState::code)
}

/// A database error by its SQLSTATE, never by its message, which can quote a
/// value; an error with no SQLSTATE by its own words, which quote none.
pub fn named(e: &postgres::Error) -> String {
    match sql_state(e) {
        Some(code) => format!("SQLSTATE {code}"),
        None => e.to_string(),
    }
}

/// The SQLSTATE of a statement that ran out of its time.
pub const TIMED_OUT: &str = "57014";

/// Whether an error of a statement that reads one stored document belongs to
/// that document: the same statement over the same bytes would fail again.
/// - `57014`: the statement timeout;
/// - class `22`: the bytes are not what the statement reads;
/// - class `54`: a limit the document passes (nested too deeply, too long);
/// - class `XX`: the stored bytes cannot be fetched.
pub fn of_the_document(e: &postgres::Error) -> bool {
    sql_state(e).is_some_and(|c| {
        c == TIMED_OUT || c.starts_with("22") || c.starts_with("54") || c.starts_with("XX")
    })
}

/// The SQLSTATEs of `of_the_server`.
fn state_of_the_server(c: &str) -> bool {
    c.starts_with("08")
        || c.starts_with("53")
        || (c.starts_with("57") && c != TIMED_OUT)
        || c.starts_with("58")
        || c == "25006"
        || c == "55P03"
}

/// The server's or the connection's failure in an error, by its SQLSTATE or
/// its own words: a lost connection, a shutdown, too many connections, a
/// read-only server, a lock not given in time. Nothing about the conversation
/// being read, so it is answered by waiting. None for any other error.
pub fn of_the_server(e: &anyhow::Error) -> Option<String> {
    let e = e
        .chain()
        .find_map(|c| c.downcast_ref::<postgres::Error>())?;
    let theirs = match sql_state(e) {
        Some(c) => state_of_the_server(c),
        // The connection failed, or could not be made. A value that could not
        // be read is about the row.
        None => {
            e.is_closed()
                || std::error::Error::source(e).is_some_and(|s| s.is::<std::io::Error>())
                || e.to_string().starts_with("error connecting")
        }
    };
    theirs.then(|| named(e))
}

/// The database's failure in an error: the server's or the connection's
/// (`of_the_server`), or a statement that ran out of its time (`57014`), by
/// SQLSTATE. A pass that meets one ends, and the loop waits longer each time:
/// the next statement would most likely meet it too, and cost the same. A
/// queue call's error (`rpc::DbError`) counts as a statement's. None for any
/// other error.
pub fn of_the_database(e: &anyhow::Error) -> Option<String> {
    of_the_server(e).or_else(|| {
        let state = e.chain().find_map(|c| {
            c.downcast_ref::<postgres::Error>()
                .and_then(sql_state)
                .or_else(|| c.downcast_ref::<DbError>()?.sqlstate.as_deref())
        })?;
        (state == TIMED_OUT || state_of_the_server(state)).then(|| format!("SQLSTATE {state}"))
    })
}

/// An error for the log: its own words down to the database's, and the
/// database's by SQLSTATE only (`named`).
pub fn described(e: &anyhow::Error) -> String {
    let mut words = vec![];
    for cause in e.chain() {
        if let Some(db) = cause.downcast_ref::<postgres::Error>() {
            words.push(named(db));
            break;
        }
        // A queue call's: its functions raise their own words (P0001).
        if let Some(DbError {
            sqlstate: Some(state),
            ..
        }) = cause.downcast_ref::<DbError>()
            && state != "P0001"
        {
            words.push(format!("SQLSTATE {state}"));
            break;
        }
        words.push(cause.to_string());
    }
    words.join(": ")
}

/// Lowercase hex SHA-256 of exact bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::jobs::sha256_hex(bytes)
}
