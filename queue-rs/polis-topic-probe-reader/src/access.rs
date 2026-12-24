//! The login check: before anything is read, each of the two logins is held
//! to what this reader needs and to nothing it could change.
//!
//! The reader opens one transaction on each connection,
//! `REPEATABLE READ READ ONLY`, and keeps it for the whole run, so every
//! read on one connection sees one snapshot and no statement can write. Then,
//! inside that transaction, it asks Postgres about the login itself
//! (`has_table_privilege`, `has_column_privilege`, `has_function_privilege`,
//! `pg_has_role` on each object's owner, `rolsuper`):
//!
//! - the queue login must be able to read the view `delphi_result_jobs`
//!   (SELECT) and execute the five read functions (`pd_run_record`,
//!   `pq_attempt_logs`, `pd_result_artifact_wire`, `pd_embedding_set`,
//!   `pd_embedding_rows`), and must hold no INSERT, UPDATE, DELETE, TRUNCATE
//!   or TRIGGER on the view and own none of the six;
//! - the text login must be able to read `comments.zid`, `comments.tid` and
//!   `comments.txt`, and must hold no INSERT, UPDATE, DELETE, TRUNCATE or
//!   TRIGGER on `comments`, no INSERT or UPDATE on any of its columns, and
//!   not own it;
//! - neither may be a superuser, and each transaction must report itself
//!   read only and repeatable read.
//!
//! These are the objects the reader names in its statements. The five
//! functions are `SECURITY DEFINER` and `STABLE` (migrations 000023, 000028,
//! 000038, 000041): they read their tables with their owner's privileges, and
//! the reader never names those tables. The existing queue role
//! (`polis_queue_executor`) also holds INSERT on `polis_queue_logs`
//! (000023:816) and EXECUTE on the queue's write functions; the reader names
//! neither, and its read-only transaction would refuse either.
//!
//! A refusal is one sentence naming the login and the privilege; the reader
//! then exits without reading anything.

use postgres::Transaction;

/// The view the queue login reads.
pub const QUEUE_VIEW: &str = "public.delphi_result_jobs";
/// The five functions the queue login executes, by signature.
pub const QUEUE_FUNCTIONS: [&str; 5] = [
    "public.pd_run_record(text,uuid)",
    "public.pq_attempt_logs(text,uuid,bigint,integer)",
    "public.pd_result_artifact_wire(text,uuid,text)",
    "public.pd_embedding_set(text,uuid,text)",
    "public.pd_embedding_rows(text,uuid,text)",
];
/// The table and columns the text login reads.
pub const TEXT_TABLE: &str = "public.comments";
pub const TEXT_COLUMNS: [&str; 3] = ["zid", "tid", "txt"];
/// The table privileges that change rows or what happens to them.
const TABLE_WRITES: &str = "INSERT,UPDATE,DELETE,TRUNCATE,TRIGGER";

fn one(tx: &mut Transaction<'_>, sql: &str, name: &str) -> Result<Option<bool>, String> {
    tx.query_one(sql, &[&name])
        .and_then(|row| row.try_get::<_, Option<bool>>(0))
        .map_err(|e| format!("the login check could not run: {e}"))
}

/// Both transactions are what the reader opened.
fn transaction_is_read_only(tx: &mut Transaction<'_>, login: &str) -> Result<(), String> {
    let row = tx
        .query_one(
            "SELECT current_setting('transaction_read_only'), current_setting('transaction_isolation'), \
             (SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user)",
            &[],
        )
        .map_err(|e| format!("the login check could not run: {e}"))?;
    let read_only: String = row.try_get(0).map_err(|e| e.to_string())?;
    let isolation: String = row.try_get(1).map_err(|e| e.to_string())?;
    let superuser: Option<bool> = row.try_get(2).map_err(|e| e.to_string())?;
    if read_only != "on" || isolation != "repeatable read" {
        return Err(format!(
            "the {login} login's transaction is not REPEATABLE READ READ ONLY"
        ));
    }
    if superuser != Some(false) {
        return Err(format!("the {login} login is a superuser"));
    }
    Ok(())
}

/// The queue login: what it must be able to read, and nothing it may write.
pub fn check_queue(tx: &mut Transaction<'_>) -> Result<(), String> {
    transaction_is_read_only(tx, "queue")?;
    let exists = one(tx, "SELECT to_regclass($1) IS NOT NULL", QUEUE_VIEW)?;
    if exists != Some(true) {
        return Err(format!("the queue login cannot see {QUEUE_VIEW}"));
    }
    if one(
        tx,
        "SELECT has_table_privilege($1::text::regclass, 'SELECT')",
        QUEUE_VIEW,
    )? != Some(true)
    {
        return Err(format!("the queue login lacks SELECT on {QUEUE_VIEW}"));
    }
    let writes = format!("SELECT has_table_privilege($1::text::regclass, '{TABLE_WRITES}')");
    if one(tx, &writes, QUEUE_VIEW)? != Some(false) {
        return Err(format!("the queue login can write {QUEUE_VIEW}"));
    }
    let owns_view = "SELECT pg_has_role(c.relowner, 'USAGE') FROM pg_catalog.pg_class c \
                     WHERE c.oid = $1::text::regclass";
    if one(tx, owns_view, QUEUE_VIEW)? != Some(false) {
        return Err(format!("the queue login owns {QUEUE_VIEW}"));
    }
    for function in QUEUE_FUNCTIONS {
        if one(tx, "SELECT to_regprocedure($1) IS NOT NULL", function)? != Some(true) {
            return Err(format!("the queue login cannot see {function}"));
        }
        let execute = "SELECT has_function_privilege($1::text::regprocedure, 'EXECUTE')";
        if one(tx, execute, function)? != Some(true) {
            return Err(format!("the queue login lacks EXECUTE on {function}"));
        }
        let owns = "SELECT pg_has_role(p.proowner, 'USAGE') FROM pg_catalog.pg_proc p \
                    WHERE p.oid = $1::text::regprocedure";
        if one(tx, owns, function)? != Some(false) {
            return Err(format!("the queue login owns {function}"));
        }
    }
    Ok(())
}

/// The text login: the three columns it reads, and nothing it may write.
pub fn check_text(tx: &mut Transaction<'_>) -> Result<(), String> {
    transaction_is_read_only(tx, "text")?;
    if one(tx, "SELECT to_regclass($1) IS NOT NULL", TEXT_TABLE)? != Some(true) {
        return Err(format!("the text login cannot see {TEXT_TABLE}"));
    }
    for column in TEXT_COLUMNS {
        let sql = format!("SELECT has_column_privilege($1::text::regclass, '{column}', 'SELECT')");
        if one(tx, &sql, TEXT_TABLE)? != Some(true) {
            return Err(format!(
                "the text login lacks SELECT on {TEXT_TABLE}.{column}"
            ));
        }
    }
    let writes = format!("SELECT has_table_privilege($1::text::regclass, '{TABLE_WRITES}')");
    if one(tx, &writes, TEXT_TABLE)? != Some(false) {
        return Err(format!("the text login can write {TEXT_TABLE}"));
    }
    let columns = "SELECT has_any_column_privilege($1::text::regclass, 'INSERT,UPDATE')";
    if one(tx, columns, TEXT_TABLE)? != Some(false) {
        return Err(format!("the text login can write a column of {TEXT_TABLE}"));
    }
    let owns = "SELECT pg_has_role(c.relowner, 'USAGE') FROM pg_catalog.pg_class c \
                WHERE c.oid = $1::text::regclass";
    if one(tx, owns, TEXT_TABLE)? != Some(false) {
        return Err(format!("the text login owns {TEXT_TABLE}"));
    }
    Ok(())
}
