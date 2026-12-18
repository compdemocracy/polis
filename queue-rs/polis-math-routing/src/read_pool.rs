//! The routing job's own read pool: two read-only sessions, one for the due
//! query and one for captures, reading as `polis_math_worker` (the role
//! migration 000051 grants `SELECT` on `math_main`, the math tables and
//! five columns of the queue's jobs), each statement bounded by a 2 s
//! statement timeout and a 1 s lock timeout.
//!
//! The due session is opened on the primary: it reads the chain records and
//! queue states the worker has just written there (a replica behind them
//! would hold a completed chain's next job back, or capture an update the
//! chain already took), and only small rows (`math_main`'s tick and
//! `modified`, never its document). The capture session reads the document
//! and is opened on the replica when one is configured. Each session's
//! connect function chooses its database.
//!
//! A session is checked by a round trip before each use and replaced if the
//! server ended it. Nothing is kept but the two connections.
use anyhow::{Result, ensure};
use postgres::Client;
use std::time::Duration;

/// What each session is set to when it opens: the role it reads as, read
/// only for every transaction, and the bounds on every statement (no parallel
/// query, so a statement never takes more than one of the database's CPUs).
pub const SESSION_SQL: &str = "SET ROLE polis_math_worker; \
     SET default_transaction_read_only = on; SET statement_timeout = '2s'; \
     SET lock_timeout = '1s'; SET idle_in_transaction_session_timeout = '2s'; \
     SET max_parallel_workers_per_gather = 0";

/// Which of the two sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// The due query.
    Due,
    /// The captures.
    Capture,
}

type Connect = Box<dyn FnMut() -> Result<Client> + Send>;

/// Two read-only sessions, opened when first used.
pub struct ReadPool {
    connect: [Connect; 2],
    sessions: [Option<Client>; 2],
}

impl ReadPool {
    /// A pool whose due session `due` opens (on the primary) and whose
    /// capture session `capture` opens (on the replica when one is
    /// configured, else on the primary), each as a login that holds
    /// `polis_math_worker`.
    pub fn new(
        due: impl FnMut() -> Result<Client> + Send + 'static,
        capture: impl FnMut() -> Result<Client> + Send + 'static,
    ) -> Self {
        Self {
            connect: [Box::new(due), Box::new(capture)],
            sessions: [None, None],
        }
    }

    /// One of the two sessions, opened or replaced if it is closed.
    pub fn session(&mut self, which: Session) -> Result<&mut Client> {
        let slot = match which {
            Session::Due => 0,
            Session::Capture => 1,
        };
        let alive = self.sessions[slot]
            .as_mut()
            .is_some_and(|c| !c.is_closed() && c.is_valid(Duration::from_secs(5)).is_ok());
        if !alive {
            self.sessions[slot] = None;
            let mut client = (self.connect[slot])()?;
            open(&mut client)?;
            self.sessions[slot] = Some(client);
        }
        match self.sessions[slot].as_mut() {
            Some(c) => Ok(c),
            None => anyhow::bail!("routing_read_pool_empty"),
        }
    }

    /// Closes both sessions (the next use opens them again).
    pub fn close(&mut self) {
        self.sessions = [None, None];
    }
}

/// Sets a new session up and checks that it took: a connection pooler that
/// drops a `SET` would leave a session that may write or wait unbounded.
fn open(client: &mut Client) -> Result<()> {
    client.batch_execute(SESSION_SQL)?;
    let row = client.query_one(
        "SELECT current_user::text, current_setting('default_transaction_read_only'), \
         current_setting('statement_timeout'), current_setting('lock_timeout')",
        &[],
    )?;
    let got: (String, String, String, String) = (
        row.try_get(0)?,
        row.try_get(1)?,
        row.try_get(2)?,
        row.try_get(3)?,
    );
    ensure!(
        got == (
            "polis_math_worker".into(),
            "on".into(),
            "2s".into(),
            "1s".into()
        ),
        "routing_read_session_unbounded: {got:?}"
    );
    Ok(())
}

impl ReadPool {
    /// One primary snapshot. End it before handing the unprocessed input
    /// back. Even a failed rollback cannot put a dirty session back in use.
    pub(crate) fn snapshot<T>(
        &mut self,
        deadline: std::time::Instant,
        read: impl FnOnce(&mut postgres::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let client = self.session(Session::Capture)?;
        client.set_deadline(Some(deadline));
        let result = (|| {
            let mut tx = client
                .build_transaction()
                .read_only(true)
                .isolation_level(postgres::IsolationLevel::RepeatableRead)
                .start()?;
            tx.batch_execute(
                "SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s';
                SET LOCAL max_parallel_workers_per_gather=0; SET LOCAL enable_seqscan=off",
            )?;
            let pending = read(&mut tx);
            tx.set_deadline(Some(deadline));
            match pending {
                Ok(value) => {
                    tx.commit()?;
                    Ok(value)
                }
                Err(error) => {
                    tx.rollback()?;
                    Err(error)
                }
            }
        })();
        client.set_deadline(None);
        if result.is_err() {
            self.sessions[1] = None;
        }
        result
    }
}
