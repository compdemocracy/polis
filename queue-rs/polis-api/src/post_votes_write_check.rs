//! The live vote writer's startup check (`Writer::check_can_write`). Before the
//! process serves anything, every pool the writer was built with opens a
//! connection on the writer's own login (`POLIS_API_POST_VOTES_DATABASE_URL`),
//! and that login is asked whether it holds the rights the statements run on
//! that pool need: the vote and its star, the notification lane, admission and
//! the next comment, and, with the identity and first-contact switches, an
//! identity's reads and a first vote's person. A writer that cannot connect, or
//! whose login lacks one of them, stops the process with a message that names
//! the pool and the missing right, never a value of a setting.
//!
//! It asks the database's privilege functions (`has_table_privilege` and its
//! siblings), which read the catalog and nothing else, so it writes nothing: no
//! vote, no participant, no row anyone or the math would see. A trial write in
//! a transaction rolled back at the end would not do: a vote must name a
//! conversation and a participant that exist, so it needs rows to point at; it
//! would take the conversation's row lock and the participant-number lock that
//! a real first vote waits on; and a new user would spend a user number that
//! no participant then gets. A writable session is already proven when a
//! writer pool connects: it sets every session `READ WRITE`
//! (`db::Pool::writer`), which a standby refuses.
//!
//! What it cannot prove: a trigger or rule that runs a statement the login has
//! no right to (the votes rule runs with its table owner's rights, so it is not
//! one), a constraint a real row would break, and a right revoked after
//! startup. Those still fail a vote, and the vote is answered as any failed
//! vote is.
use super::*;

/// The setting every message names: the writer's login is in it.
const LOGIN: &str = "POLIS_API_POST_VOTES_DATABASE_URL";

/// Set once `check_can_write` has passed in this process: `/health` reports
/// it (`startupCheck`), and the deploy check requires it.
pub(crate) static PASSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One right a pool's statements need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Right {
    /// A privilege on a table: `SELECT`, `INSERT` or `UPDATE`.
    Table(&'static str, &'static str),
    /// A privilege on at least one column of a table: `SELECT ... FOR SHARE`
    /// needs `UPDATE` on one.
    AnyColumn(&'static str, &'static str),
    /// `USAGE` on the sequence behind a column's default, which an insert that
    /// leaves the column out takes its value from. A column with no sequence
    /// asks for none.
    Sequence(&'static str, &'static str),
    /// `EXECUTE` on a function, named by its signature.
    Function(&'static str),
}

impl Right {
    /// The three text columns the rights query reads.
    fn columns(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Table(table, privilege) => ("table", table, privilege),
            Self::AnyColumn(table, privilege) => ("column", table, privilege),
            Self::Sequence(table, column) => ("sequence", table, column),
            Self::Function(signature) => ("function", signature, "EXECUTE"),
        }
    }

    /// What is missing, in the words of a message: the right and its object.
    fn missing(self) -> String {
        match self {
            Self::Table(table, privilege) => format!("{privilege} on {table}"),
            Self::AnyColumn(table, privilege) => {
                format!("{privilege} on a column of {table}")
            }
            Self::Sequence(table, column) => {
                format!("USAGE on the sequence of {table}.{column}")
            }
            Self::Function(signature) => format!("EXECUTE on {signature}"),
        }
    }
}

/// The vote's own statements (`append_in_transaction`) and its star
/// (`star`): on the append pool for a member, on the first contact's pool
/// for a first vote.
pub(crate) const VOTE: &[Right] = &[
    Right::Table("votes_latest_unique", "SELECT"),
    Right::Table("votes_latest_unique", "INSERT"),
    // `select ... for update` of the latest row.
    Right::Table("votes_latest_unique", "UPDATE"),
    // `returning created`.
    Right::Table("votes", "SELECT"),
    Right::Table("votes", "INSERT"),
    Right::Table("stars", "INSERT"),
];

/// The notification lane: the participant's notification state
/// (`notification_state`) and the event when nothing is left to vote on,
/// with the count of the participant's votes it carries.
pub(crate) const NOTIFICATIONS: &[Right] = &[
    Right::Table("participants", "SELECT"),
    Right::Table("participants", "UPDATE"),
    Right::Table("event_ptpt_no_more_comments", "INSERT"),
    Right::Table("votes", "SELECT"),
];

/// With the first-contact switch the notification lane also records where a
/// new participant came from (`schedule_extended_info`).
pub(crate) const EXTENDED_INFO: &[Right] = &[
    Right::Table("participants_extended", "SELECT"),
    Right::Table("participants_extended", "UPDATE"),
];

/// Admission and the next comment, on the reads pool: the conversation's code
/// and rules, the member and its account, the comments, the votes already
/// cast, the priorities, the counts and the stored translations.
pub(crate) const READS: &[Right] = &[
    Right::Table("zinvites", "SELECT"),
    Right::Table("conversations", "SELECT"),
    Right::Table("users", "SELECT"),
    Right::Table("participants", "SELECT"),
    Right::Table("comments", "SELECT"),
    Right::Table("votes_latest_unique", "SELECT"),
    Right::Table("comment_translations", "SELECT"),
    Right::Table("math_main", "SELECT"),
    Right::Function("get_visible_comments(integer)"),
];

/// The identity reads (the identity switch): who an external id's token, a
/// request with no token or a first contact is.
pub(crate) const IDENTITY_READS: &[Right] = &[
    Right::Table("zinvites", "SELECT"),
    Right::Table("conversations", "SELECT"),
    Right::Table("users", "SELECT"),
    Right::Table("participants", "SELECT"),
    Right::Table("xids", "SELECT"),
    Right::Table("xid_whitelist", "SELECT"),
];

/// A first vote's person (`polis_auth::admission::admit_then`): the
/// conversation's code and its open check (`FOR SHARE`), a new user and its
/// number, the participant and its extended row. The vote's own statements
/// follow on the same pool (`VOTE`).
pub(crate) const FIRST_CONTACT: &[Right] = &[
    Right::Table("zinvites", "SELECT"),
    Right::Table("conversations", "SELECT"),
    Right::AnyColumn("conversations", "UPDATE"),
    Right::Table("users", "SELECT"),
    Right::Table("users", "INSERT"),
    Right::Sequence("users", "uid"),
    Right::Table("participants", "SELECT"),
    Right::Table("participants", "INSERT"),
    Right::Table("participants_extended", "INSERT"),
    Right::Table("xids", "SELECT"),
];

/// One pool the writer was built with, and what its statements need.
pub(crate) struct Step<'a> {
    pub(crate) pool: &'static str,
    pub(crate) connections: &'a Arc<db::Pool>,
    pub(crate) rights: Vec<Right>,
}

impl Writer {
    /// Every pool this writer was built with, in the order they are checked,
    /// and the rights each one's statements need. A pool a switch did not
    /// build is not in it.
    pub(crate) fn write_check_plan(&self) -> Vec<Step<'_>> {
        let first_contact = self.first_contact.as_ref();
        let mut notifications = NOTIFICATIONS.to_vec();
        if first_contact.is_some() {
            notifications.extend_from_slice(EXTENDED_INFO);
        }
        let mut plan = vec![
            Step {
                pool: "vote append pool",
                connections: &self.pool,
                rights: VOTE.to_vec(),
            },
            Step {
                pool: "notification pool",
                connections: &self.background.pool,
                rights: notifications,
            },
            Step {
                pool: "admission reads pool",
                connections: &self.reads,
                rights: READS.to_vec(),
            },
        ];
        if let Some(identity_reads) = &self.identity_reads {
            plan.push(Step {
                pool: "identity reads pool",
                connections: identity_reads,
                rights: IDENTITY_READS.to_vec(),
            });
        }
        if let Some(first) = first_contact {
            plan.push(Step {
                pool: "first contact pool",
                connections: &first.pool,
                rights: [FIRST_CONTACT, VOTE].concat(),
            });
            // The second look asks `txid_status`, which needs no right: the
            // connection is what is checked.
            plan.push(Step {
                pool: "commit look pool",
                connections: &first.looks,
                rights: vec![],
            });
        }
        plan
    }

    /// The startup check (the module's comment says what it proves and why it
    /// writes nothing). Run once, by `startup`, before anything is served.
    /// Every pool is checked, and every failure named, before it answers.
    pub(crate) async fn check_can_write(&self) -> Result<()> {
        let mut failures = Vec::new();
        for step in self.write_check_plan() {
            match lacking(step.connections, &step.rights).await {
                Ok(missing) if missing.is_empty() => {}
                Ok(missing) => failures.push(format!(
                    "the login in {LOGIN} lacks what the vote writer's {} needs: {}",
                    step.pool,
                    missing.join(", ")
                )),
                Err(_) => failures.push(format!(
                    "the vote writer's {} could not connect, or its connection did not answer, on the login in {LOGIN}",
                    step.pool
                )),
            }
        }
        anyhow::ensure!(
            failures.is_empty(),
            "POLIS_API_POST_VOTES=1: the vote writer's startup check failed: {}",
            failures.join("; ")
        );
        PASSED.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

/// The rights in `rights` that the login of `connections` does not hold, or
/// whose table, column or function does not exist, each in the words of a
/// message. An error when the pool cannot connect or its query fails; the
/// error is never put in a message, since a connection's error can carry the
/// login's name or its host.
async fn lacking(connections: &Arc<db::Pool>, rights: &[Right]) -> Result<Vec<String>> {
    let rights = rights.to_vec();
    connections
        .with(move |c| {
            let (mut kinds, mut objects, mut details) = (vec![], vec![], vec![]);
            for right in &rights {
                let (kind, object, detail) = right.columns();
                kinds.push(kind);
                objects.push(object);
                details.push(detail);
            }
            let held = c.query(RIGHTS, &[&kinds, &objects, &details])?;
            let mut missing = vec![];
            for (right, row) in rights.iter().zip(&held) {
                match row.try_get::<_, Option<bool>>(0)? {
                    Some(true) => {}
                    Some(false) => missing.push(right.missing()),
                    None => missing.push(format!("{} (it does not exist)", right.missing())),
                }
            }
            anyhow::ensure!(held.len() == rights.len(), "one answer for each right");
            Ok(missing)
        })
        .await
}

/// One row for each right, in the order asked: true when the login holds it,
/// false when it does not, NULL when its table, column or function does not
/// exist. Names resolve through the session's search path, as the writer's
/// own statements do. `WITH ORDINALITY` keeps the order.
const RIGHTS: &str = "select case r.kind
    when 'table' then has_table_privilege(to_regclass(r.object)::oid, r.detail)
    when 'column' then has_any_column_privilege(to_regclass(r.object)::oid, r.detail)
    when 'sequence' then case when exists (
            select 1 from pg_attribute a
            where a.attrelid = to_regclass(r.object) and a.attname = r.detail
              and a.attnum > 0 and not a.attisdropped)
        then coalesce(has_sequence_privilege(pg_get_serial_sequence(r.object, r.detail), 'USAGE'), true)
        end
    when 'function' then has_function_privilege(to_regprocedure(r.object)::oid, r.detail)
    end
  from unnest($1::text[], $2::text[], $3::text[]) with ordinality as r(kind, object, detail, n)
  order by r.n";
