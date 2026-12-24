//! The observer's atoms: every table and column one sample reads, and the
//! check, at startup, that the login it was given may read each. A login
//! that lacks one is refused before any sample, with the privilege named.
use postgres::Client;

/// Each table the sample reads, with the columns it reads.
pub const ATOMS: [(&str, &[&str]); 6] = [
    (
        "public.math_job_chains",
        &["env", "root_job_id", "zid", "kind", "chain_key", "state"],
    ),
    (
        "public.math_job_results",
        &[
            "env",
            "job_id",
            "zid",
            "root_job_id",
            "chain_key",
            "order_key",
            "code_digest",
            "input_digest",
            "output",
            "output_sha256",
            "facts",
        ],
    ),
    ("public.math_job_inputs", &["env", "zid", "digest", "body"]),
    (
        "public.math_main",
        &[
            "zid",
            "math_env",
            "data",
            "last_vote_timestamp",
            "math_tick",
            "caching_tick",
            "modified",
        ],
    ),
    ("public.votes", &["zid", "tid", "pid", "created", "vote"]),
    ("public.comments", &["zid", "tid", "mod", "is_meta"]),
];

/// The first privilege the connected login lacks, as `SELECT on
/// <table>(<column>)`, or a table that is not there; none when it may read
/// every atom.
pub fn missing(c: &mut Client) -> anyhow::Result<Option<String>> {
    for (table, columns) in ATOMS {
        let exists: bool = c
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&table])?
            .try_get(0)?;
        if !exists {
            return Ok(Some(format!("table {table} is not there")));
        }
        for column in columns {
            let may: bool = c
                .query_one(
                    "SELECT has_column_privilege($1::text, $2::text, 'SELECT')",
                    &[&table, column],
                )?
                .try_get(0)?;
            if !may {
                return Ok(Some(format!("SELECT on {table}({column})")));
            }
        }
    }
    Ok(None)
}
