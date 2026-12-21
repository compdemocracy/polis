//! The live vote writer's startup check (`Writer::check_can_write`). Before the
//! process serves anything, every pool the writer was built with opens a
//! connection on the writer's own login (`POLIS_API_POST_VOTES_DATABASE_URL`).
//! On a pool whose statements write, that connection must be on a database
//! that is not in recovery, in a transaction that is not read-only. Then the
//! login is asked whether it holds the rights the statements run on that pool
//! need: the vote and its star, the notification lane, admission and the next
//! comment, and, with the identity and first-contact switches, an identity's
//! reads, a first vote's person and the second look at its commit. A writer
//! that cannot connect, is on a database it cannot write, or whose login lacks
//! one of them, stops the process with a message that names the pool and the
//! missing right, never a value of a setting. The whole check has one
//! deadline (`DEADLINE`). A missing vote time right disables only the stored
//! draw that needs it. Ordinary selection uses the same rights as before.
//!
//! It asks the database's privilege functions (`has_table_privilege` and its
//! siblings) and two settings, then calls the timestamp helper in a read-only transaction. It
//! writes nothing: no vote, no participant, no row anyone or the math would
//! see. A trial write in a transaction rolled back at the end would not do: a
//! vote must name a conversation and a participant that exist, so it needs
//! rows to point at; it would take the conversation's row lock and the
//! participant-number lock that a real first vote waits on; and a new user
//! would spend a user number that no participant then gets.
//!
//! A writer pool's session setup (`db::Pool::writer`) does not prove it can
//! write: a hot standby accepts `SET SESSION CHARACTERISTICS AS TRANSACTION
//! READ WRITE` and still starts every transaction read-only, and answers the
//! rights query from the primary's replicated catalog. So a writing pool's
//! connection is asked, after its setup, whether the database is in recovery
//! and whether its transaction is read-only.
//!
//! What it cannot prove: a trigger or rule that runs a statement the login has
//! no right to (the votes rule runs with its table owner's rights, so it is not
//! one; `pid_auto`'s statements are checked, as the first contact pool's
//! rights), a row-level policy, a constraint a real row would break, a right
//! revoked or a failover after startup, and an error at commit. Those still
//! fail a vote, and the vote is answered as any failed vote is.
use super::*;

/// The setting every message names: the writer's login is in it.
const LOGIN: &str = "POLIS_API_POST_VOTES_DATABASE_URL";

/// The one wall-clock bound on the whole check, every pool together: the
/// pools are checked one after another, and each connection's own bounds
/// (`db::ConnectionBounds`) add up. Past it the check refuses.
pub(crate) const DEADLINE: Duration = Duration::from_secs(20);

/// Set once `check_can_write` has passed in this process: `/health` reports
/// it (`startupCheck`), and the deploy check requires it.
pub(crate) static PASSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One right a pool's statements need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Right {
    /// The referenced columns, or every current column for a wildcard projection.
    Columns(&'static str, &'static str, &'static str),
    /// A function needed only on a particular installed schema.
    ConditionalFunction(&'static str, &'static str),
    /// A privilege on at least one column of a table: `SELECT ... FOR SHARE`
    /// needs `UPDATE` on one.
    AnyColumn(&'static str, &'static str),
    /// A privilege on one named column of a table: (table, column, privilege).
    Column(&'static str, &'static str, &'static str),
    /// `USAGE` or `UPDATE` on the sequence behind a column's default, which an insert that
    /// leaves the column out takes its value from. A column with no sequence
    /// asks for none.
    Sequence(&'static str, &'static str),
    /// `EXECUTE` on a function, named by its signature.
    Function(&'static str),
}

impl Right {
    /// The four text columns the rights query reads.
    fn columns(self) -> [&'static str; 4] {
        match self {
            Self::Columns(table, privilege, columns) => ["columns", table, privilege, columns],
            Self::ConditionalFunction(signature, condition) => {
                ["conditional", signature, "EXECUTE", condition]
            }
            Self::AnyColumn(table, privilege) => ["any column", table, privilege, ""],
            Self::Column(table, column, privilege) => ["column", table, privilege, column],
            Self::Sequence(table, column) => ["sequence", table, column, ""],
            Self::Function(signature) => ["function", signature, "EXECUTE", ""],
        }
    }

    /// What is missing, in the words of a message: the right and its object.
    pub(crate) fn missing(self) -> String {
        match self {
            Self::Columns(table, privilege, _) => format!("{privilege} on {table}"),
            Self::AnyColumn(table, privilege) => {
                format!("{privilege} on a column of {table}")
            }
            Self::Column(table, column, privilege) => {
                format!("{privilege} on {table}.{column}")
            }
            Self::Sequence(table, column) => {
                format!("USAGE or UPDATE on the sequence of {table}.{column}")
            }
            Self::Function(signature) | Self::ConditionalFunction(signature, _) => {
                format!("EXECUTE on {signature}")
            }
        }
    }
}

/// The helper every vote's statements call: the latest row's `modified`, and
/// the default of `votes.created`.
const NOW_AS_MILLIS: Right = Right::Function("now_as_millis()");

/// The vote's own statements (`append_in_transaction`) and its star
/// (`star`): on the append pool for a member, on the first contact's pool
/// for a first vote.
pub(crate) const VOTE: &[Right] = &[
    Right::Columns("votes_latest_unique", "SELECT", "zid,pid,tid,vote,modified"),
    Right::Columns(
        "votes_latest_unique",
        "INSERT",
        "zid,pid,tid,vote,weight_x_32767,modified",
    ),
    // `select ... for update` of the latest row.
    Right::AnyColumn("votes_latest_unique", "UPDATE"),
    // `returning created`.
    Right::Columns("votes", "SELECT", "created"),
    Right::Columns(
        "votes",
        "INSERT",
        "pid,zid,tid,vote,weight_x_32767,high_priority",
    ),
    Right::Columns("stars", "INSERT", "pid,zid,tid,starred,created"),
    NOW_AS_MILLIS,
];

/// The notification lane: the participant's notification state
/// (`notification_state`, `last_interaction=now_as_millis()`) and the event
/// when nothing is left to vote on, with the count of the participant's votes
/// it carries (its `created` defaults to `now_as_millis()`).
pub(crate) const NOTIFICATIONS: &[Right] = &[
    Right::Columns("participants", "SELECT", "zid,uid"),
    Right::Columns("participants", "UPDATE", "last_interaction,nsli"),
    Right::Columns(
        "event_ptpt_no_more_comments",
        "INSERT",
        "zid,pid,votes_placed",
    ),
    Right::Columns("votes", "SELECT", "zid,pid"),
    NOW_AS_MILLIS,
];

/// The server's logging settings, read before an external id, a referrer or
/// an origin is bound as a parameter (`external_id_may_be_sent`).
const LOG_NAME: Right = Right::Column("pg_catalog.pg_settings", "name", "SELECT");
const LOG_SETTING: Right = Right::Column("pg_catalog.pg_settings", "setting", "SELECT");

/// With the first-contact switch the notification lane also records where a
/// new participant came from (`schedule_extended_info`), after reading the
/// logging settings on the same connection.
pub(crate) const EXTENDED_INFO: &[Right] = &[
    Right::Columns("participants_extended", "SELECT", "referrer,origin,zid,uid"),
    Right::Columns(
        "participants_extended",
        "UPDATE",
        "referrer,origin,modified",
    ),
    LOG_NAME,
    LOG_SETTING,
];

/// Admission and the next comment, on the reads pool: the conversation's code
/// and rules, the member and its account, the comments, the votes already
/// cast, the priorities, the counts and the stored translations.
pub(crate) const READS: &[Right] = &[
    Right::Columns("zinvites", "SELECT", "zid,zinvite"),
    Right::Columns(
        "conversations",
        "SELECT",
        "owner,zid,is_active,xid_required,use_xid_whitelist,treevite_enabled,strict_moderation",
    ),
    Right::Columns("users", "SELECT", "uid,site_id"),
    Right::Columns("participants", "SELECT", "zid,uid,pid"),
    Right::Columns("comments", "SELECT", "*"),
    Right::Columns("votes_latest_unique", "SELECT", "*"),
    Right::Columns("comment_translations", "SELECT", "*"),
    Right::Function("get_visible_comments(integer)"),
];

// Both CASE arms in the generation query require EXECUTE at expression
// initialization. The -> operator is resolved for the installed column type.
pub(crate) const PRIORITIES: &[Right] = &[
    Right::Columns("math_main", "SELECT", "zid,math_env,math_tick,data"),
    Right::Function("pg_catalog.pg_typeof(\"any\")"),
    Right::Function("pg_catalog.octet_length(text)"),
    Right::Function("pg_catalog.json_typeof(json)"),
    Right::Function("pg_catalog.jsonb_typeof(jsonb)"),
    Right::ConditionalFunction("pg_catalog.json_object_field(json,text)", "json"),
    Right::ConditionalFunction("pg_catalog.jsonb_object_field(jsonb,text)", "jsonb"),
];

// Only the post-commit read with a held stored-weights/1 plan uses this column.
const VOTE_TIME: Right = Right::Column("math_main", "last_vote_timestamp", "SELECT");

pub(crate) fn needs_vote_time(get: impl Fn(&str) -> Option<String>) -> bool {
    get("POLIS_API_POST_VOTES_STORED_WEIGHTS").as_deref() == Some("1")
        && crate::routing_weights::start::rule_text(
            get("POLIS_API_POST_VOTES_STORED_WEIGHTS_RULE").as_deref(),
        ) == Some(polis_routing_draw::ParamSet::StoredWeights1.to_plain())
}

/// Checked on both admission pools only when `TOPICAL_COMMENT_RATIO` can be
/// positive (`hand_back_topic_selections`).
pub(crate) const TOPIC_AGENDA_SELECTIONS: Right =
    Right::Columns("topic_agenda_selections", "SELECT", "zid,pid");

/// The identity reads (the identity switch): who an external id's token, a
/// request with no token or a first contact is, an external id's account
/// (`xid_account`, which reads whether the user signs in with an account),
/// the allow-list, and the logging settings before an external id is bound.
pub(crate) const IDENTITY_READS: &[Right] = &[
    Right::Columns("zinvites", "SELECT", "zid,zinvite"),
    Right::Columns(
        "conversations",
        "SELECT",
        "owner,zid,is_active,xid_required,use_xid_whitelist,treevite_enabled",
    ),
    Right::Columns("users", "SELECT", "uid,site_id,is_owner"),
    Right::Columns("participants", "SELECT", "zid,uid,pid"),
    Right::Columns("xids", "SELECT", "uid,xid,owner"),
    Right::Columns("xid_whitelist", "SELECT", "owner,xid"),
    Right::Column("oidc_user_mappings", "uid", "SELECT"),
    Right::Function("pg_catalog.set_config(text,text,boolean)"),
    LOG_NAME,
    LOG_SETTING,
];

/// A first vote's person (`polis_auth::admission::admit_then`): the
/// conversation's code and its open check (`FOR SHARE`), a new user (its
/// number from the sequence, its `created` and `site_id` from their
/// defaults), the participant and its extended row (`created` from
/// `now_as_millis()`), the participant-number trigger's statements
/// (`pid_auto`: it reads the participants and updates the conversation's
/// participant count), and the transaction's id read before COMMIT. The
/// vote's own statements follow on the same pool (`VOTE`).
pub(crate) const FIRST_CONTACT: &[Right] = &[
    Right::Columns("zinvites", "SELECT", "*"),
    Right::Columns(
        "conversations",
        "SELECT",
        "owner,zid,is_active,xid_required,use_xid_whitelist,treevite_enabled",
    ),
    Right::AnyColumn("conversations", "UPDATE"),
    Right::Column("conversations", "participant_count", "UPDATE"),
    Right::Columns("users", "SELECT", "uid"),
    Right::Columns("users", "INSERT", "created"),
    Right::Sequence("users", "uid"),
    Right::Function("random_polis_site_id()"),
    Right::Function("random_string(integer)"),
    Right::Function("pg_catalog.nextval(regclass)"),
    Right::Function("pg_catalog.random()"),
    Right::Function("pg_catalog.generate_series(integer,integer)"),
    Right::Function("pg_catalog.ceil(double precision)"),
    Right::Function("pg_catalog.substring(text,integer,integer)"),
    Right::Function("pg_catalog.array_to_string(anyarray,text)"),
    Right::Function("pg_catalog.float8mul(double precision,double precision)"),
    Right::Function("pg_catalog.int4(double precision)"),
    Right::Function("pg_catalog.textcat(text,text)"),
    Right::Function("pg_catalog.set_config(text,text,boolean)"),
    Right::ConditionalFunction(
        "pg_catalog.pg_advisory_xact_lock(integer,integer)",
        "transaction lock",
    ),
    Right::ConditionalFunction(
        "pg_catalog.pg_advisory_lock(integer,integer)",
        "session lock",
    ),
    Right::ConditionalFunction(
        "pg_catalog.pg_advisory_unlock(integer,integer)",
        "session lock",
    ),
    Right::Columns("participants_extended", "SELECT", "zid,uid"),
    Right::Columns("participants", "SELECT", "zid,uid,pid"),
    Right::Columns("participants", "INSERT", "pid,zid,uid,created"),
    Right::Columns("participants_extended", "INSERT", "zid,uid"),
    Right::Columns("xids", "SELECT", "uid"),
    Right::Function("pg_catalog.max(integer)"),
    Right::Function("pg_catalog.int4pl(integer,integer)"),
    Right::Function("pg_catalog.txid_current()"),
];

/// The second look at a first vote's commit (`second_look`).
pub(crate) const COMMIT_LOOK: &[Right] = &[Right::Function("pg_catalog.txid_status(bigint)")];

/// One pool the writer was built with, and what its statements need.
pub(crate) struct Step<'a> {
    pub(crate) pool: &'static str,
    pub(crate) connections: &'a Arc<db::Pool>,
    pub(crate) rights: Vec<Right>,
    /// Its statements write: its connection must be on a database that is
    /// not in recovery, in a transaction that is not read-only.
    pub(crate) writes: bool,
}

/// Why the startup check refused, in fixed words: a pool's name, a right, or
/// the deadline. Never a value of a setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The pool could not connect, or its connection did not answer.
    Unreachable(&'static str),
    /// The pool's statements write, and its connection is on a database in
    /// recovery or in a read-only transaction.
    NotWritable(&'static str),
    /// The pool's login lacks these rights, each with whether its table,
    /// column or function exists.
    Lacks(&'static str, Vec<(Right, bool)>),
    /// The whole check did not end within its deadline.
    Deadline,
}

impl Refusal {
    /// The one name the check-only invocation prints for it: the pool, the
    /// first right missing, or `deadline`.
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Unreachable(pool) | Self::NotWritable(pool) => (*pool).to_owned(),
            Self::Lacks(pool, missing) => missing
                .first()
                .map_or_else(|| (*pool).to_owned(), |(right, _)| right.missing()),
            Self::Deadline => "deadline".to_owned(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(pool) => write!(
                f,
                "the vote writer's {pool} could not connect, or its connection did not answer, on the login in {LOGIN}"
            ),
            Self::NotWritable(pool) => write!(
                f,
                "the vote writer's {pool} is on a database in recovery, or its transactions are read-only"
            ),
            Self::Lacks(pool, missing) => {
                let missing: Vec<String> = missing
                    .iter()
                    .map(|(right, exists)| {
                        if *exists {
                            right.missing()
                        } else {
                            format!("{} (it does not exist)", right.missing())
                        }
                    })
                    .collect();
                write!(
                    f,
                    "the login in {LOGIN} lacks what the vote writer's {pool} needs: {}",
                    missing.join(", ")
                )
            }
            Self::Deadline => write!(
                f,
                "the check did not end within its deadline of {} s",
                DEADLINE.as_secs()
            ),
        }
    }
}

/// The startup check's refusal: every failure it found, in the order of the
/// plan, or the deadline alone.
#[derive(Debug)]
pub(crate) struct Refused(pub(crate) Vec<Refusal>);

/// The fixed start of the startup check's refusal: no setting and no value.
pub(crate) const REFUSED_PREFIX: &str = "vote writer startup check failed";

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts: Vec<String> = self.0.iter().map(ToString::to_string).collect();
        write!(f, "{REFUSED_PREFIX}: {}", parts.join("; "))
    }
}

impl std::error::Error for Refused {}

impl Writer {
    #[cfg(test)]
    pub(crate) fn write_check_plan(&self) -> Vec<Step<'_>> {
        self.write_check_plan_for(false)
    }

    /// Every pool this writer was built with, in the order they are checked,
    /// and the rights each one's statements need. A pool a switch did not
    /// build is not in it.
    pub(crate) fn write_check_plan_for(&self, vote_time: bool) -> Vec<Step<'_>> {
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
                writes: true,
            },
            Step {
                pool: "notification pool",
                connections: &self.background.pool,
                rights: notifications,
                writes: true,
            },
            Step {
                pool: "admission reads pool",
                connections: &self.reads,
                rights: {
                    let mut rights = [READS, PRIORITIES].concat();
                    if vote_time {
                        rights.push(VOTE_TIME);
                    }
                    if self.hand_back_topic_selections {
                        rights.push(TOPIC_AGENDA_SELECTIONS);
                    }
                    rights
                },
                writes: false,
            },
        ];
        if let Some(identity_reads) = &self.identity_reads {
            let mut rights = [IDENTITY_READS, PRIORITIES].concat();
            if self.hand_back_topic_selections {
                rights.push(TOPIC_AGENDA_SELECTIONS);
            }
            plan.push(Step {
                pool: "identity reads pool",
                connections: identity_reads,
                rights,
                writes: false,
            });
        }
        if let Some(first) = first_contact {
            plan.push(Step {
                pool: "first contact pool",
                connections: &first.pool,
                rights: [FIRST_CONTACT, VOTE].concat(),
                writes: true,
            });
            plan.push(Step {
                pool: "commit look pool",
                connections: &first.looks,
                rights: COMMIT_LOOK.to_vec(),
                writes: false,
            });
        }
        plan
    }

    /// The startup check (the module's comment says what it proves and why it
    /// writes nothing), within `DEADLINE` from now: what `startup` and
    /// `--check-vote-writer` run (`check_can_write_until`), for the tests.
    #[cfg(test)]
    pub(crate) async fn check_can_write(&self) -> Result<()> {
        self.check_can_write_until(tokio::time::Instant::now() + DEADLINE)
            .await
            .map(|_| ())
    }

    /// `check_can_write` with the deadline given: every pool is checked, and
    /// every failure named, before it answers, unless the deadline passes
    /// first. The error is a `Refused`.
    pub(crate) async fn check_can_write_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<bool> {
        self.check_rights_until(deadline, needs_vote_time(|key| std::env::var(key).ok()))
            .await
    }

    /// Return true only when the optional column was checked and granted.
    /// All other missing rights still refuse the writer, even on the same pool.
    pub(crate) async fn check_rights_until(
        &self,
        deadline: tokio::time::Instant,
        vote_time: bool,
    ) -> Result<bool> {
        let mut can_read_vote_time = vote_time;
        let checked = tokio::time::timeout_at(deadline, async {
            let mut failures = Vec::new();
            for step in self.write_check_plan_for(vote_time) {
                match lacking(
                    step.connections,
                    &step.rights,
                    step.writes,
                    deadline.into_std(),
                )
                .await
                {
                    Ok(Found::Holds) => {}
                    Ok(Found::NotWritable) => failures.push(Refusal::NotWritable(step.pool)),
                    Ok(Found::Lacks(mut missing)) => {
                        if let Some(index) =
                            missing.iter().position(|(right, _)| *right == VOTE_TIME)
                        {
                            missing.remove(index);
                            can_read_vote_time = false;
                        }
                        if !missing.is_empty() {
                            failures.push(Refusal::Lacks(step.pool, missing));
                        }
                    }
                    Err(_) => failures.push(Refusal::Unreachable(step.pool)),
                }
            }
            failures
        })
        .await;
        let failures = checked.unwrap_or_else(|_| vec![Refusal::Deadline]);
        if !failures.is_empty() {
            return Err(Refused(failures).into());
        }
        PASSED.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(can_read_vote_time)
    }
}

/// What one pool's connection answered.
enum Found {
    Holds,
    NotWritable,
    Lacks(Vec<(Right, bool)>),
}

/// Whether a writing pool's connection, after its session setup, can write:
/// the database is not in recovery and the transaction is not read-only.
pub(crate) const WRITABLE: &str = "select not pg_catalog.pg_is_in_recovery()
    and not pg_catalog.current_setting('transaction_read_only')::boolean";

/// Asks `connections`, on one connection: whether it can write, when
/// `writes`, and then which of `rights` its login does not hold (or whose
/// table, column or function does not exist). An error when the pool cannot
/// connect or a query fails; the error is never put in a message, since a
/// connection's error can carry the login's name or its host.
async fn lacking(
    connections: &Arc<db::Pool>,
    rights: &[Right],
    writes: bool,
    deadline: std::time::Instant,
) -> Result<Found> {
    let rights = rights.to_vec();
    connections
        .with_startup_deadline(deadline, move |c| {
            if writes && !c.query_one(WRITABLE, &[])?.try_get::<_, bool>(0)? {
                return Ok(Found::NotWritable);
            }
            let mut asked: [Vec<&str>; 4] = Default::default();
            for right in &rights {
                for (column, value) in asked.iter_mut().zip(right.columns()) {
                    column.push(value);
                }
            }
            let [kinds, objects, details, extras] = &asked;
            let held = c.query(RIGHTS, &[kinds, objects, details, extras])?;
            anyhow::ensure!(held.len() == rights.len(), "one answer for each right");
            let mut missing = vec![];
            for (right, row) in rights.iter().zip(&held) {
                match row.try_get::<_, Option<bool>>(0)? {
                    Some(true) => {}
                    Some(false) => missing.push((*right, true)),
                    None => missing.push((*right, false)),
                }
            }
            // PL/pgSQL resolves the timestamp helper's body as its invoker,
            // including casts and operators. Check it on this same login.
            if rights.contains(&NOW_AS_MILLIS) && !missing.iter().any(|(r, _)| *r == NOW_AS_MILLIS)
            {
                let mut tx = c.build_transaction().read_only(true).start()?;
                let result = tx.query_one("select now_as_millis()", &[]);
                tx.rollback()?;
                match result {
                    Ok(_) => {}
                    Err(error)
                        if error.code()
                            == Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE) =>
                    {
                        missing.push((NOW_AS_MILLIS, true));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(if missing.is_empty() {
                Found::Holds
            } else {
                Found::Lacks(missing)
            })
        })
        .await
}

/// One row for each right, in the order asked: true when the login holds it,
/// false when it does not, NULL when its table, column or function does not
/// exist. Names resolve through the session's search path, as the writer's
/// own statements do. `WITH ORDINALITY` keeps the order.
const RIGHTS: &str = "select case r.kind
    when 'columns' then case when r.extra = '*' then
            has_table_privilege(to_regclass(r.object)::oid, r.detail) or (
            select bool_and(has_column_privilege(a.attrelid, a.attnum, r.detail))
            from pg_catalog.pg_attribute a where a.attrelid = to_regclass(r.object)
              and a.attnum > 0 and not a.attisdropped)
        else (select bool_and(has_column_privilege(a.attrelid, a.attnum, r.detail))
              from unnest(string_to_array(r.extra, ',')) as col(name)
              left join pg_catalog.pg_attribute a on a.attrelid = to_regclass(r.object)
                and a.attname = col.name and a.attnum > 0 and not a.attisdropped
              having count(a.attnum) = count(*))
        end
    when 'conditional' then case when case r.extra
        when 'session lock' then legacy.pid_lock
        when 'transaction lock' then not legacy.pid_lock
        else exists (select 1 from pg_catalog.pg_attribute a
            where a.attrelid = to_regclass('math_main') and a.attname = 'data'
              and a.atttypid = to_regtype('pg_catalog.' || r.extra))
        end then has_function_privilege(to_regprocedure(r.object)::oid, r.detail) else true end
    when 'any column' then has_any_column_privilege(to_regclass(r.object)::oid, r.detail)
    when 'column' then case when exists (
            select 1 from pg_attribute a
            where a.attrelid = to_regclass(r.object) and a.attname = r.extra
              and a.attnum > 0 and not a.attisdropped)
        then has_column_privilege(to_regclass(r.object)::oid, r.extra, r.detail)
        end
    when 'sequence' then case when exists (
            select 1 from pg_attribute a
            where a.attrelid = to_regclass(r.object) and a.attname = r.detail
              and a.attnum > 0 and not a.attisdropped)
        then coalesce(has_sequence_privilege(pg_get_serial_sequence(r.object, r.detail), 'USAGE,UPDATE'), true)
        end
    when 'function' then has_function_privilege(to_regprocedure(r.object)::oid, r.detail)
    end
  from unnest($1::text[], $2::text[], $3::text[], $4::text[])
    with ordinality as r(kind, object, detail, extra, n)
  cross join (select exists (select 1 from pg_catalog.pg_trigger
      where tgrelid = to_regclass('participants') and tgname = 'pid_auto_unlock') as pid_lock) legacy
  order by r.n";

pub(crate) fn refusal_name(error: &anyhow::Error) -> String {
    if let Some(Refused(refusals)) = error.downcast_ref::<Refused>() {
        return refusals
            .first()
            .map_or_else(|| "deadline".to_owned(), Refusal::name);
    }
    if let Some(setting) = error.downcast_ref::<config::Setting>() {
        return setting.0.to_owned();
    }
    if let Some(key) = error.downcast_ref::<polis_auth::keys::LoadError>() {
        return key.setting().to_owned();
    }
    "POLIS_API_POST_VOTES".to_owned()
}
