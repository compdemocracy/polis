//! The typed database boundary for this route: three read-only queries, each
//! returning a typed row, over the workspace's shared transport rules.
//!
//! The Node route issues exactly these reads (`conversation.ts`
//! `getZidFromConversationId`, `pca.ts` `getPca`, `pcaPresentation.ts`
//! `backfilledTids`). The math blob stays opaque text at this boundary: its
//! column is `jsonb`, and the route's own reshaping rules live in `pca.rs`.
//!
//! Connections are synchronous `postgres` clients (the transport this
//! workspace already certifies); each query runs on Tokio's blocking pool, and
//! a fixed-size pool bounds how many run at once. The pool slot belongs to
//! the blocking operation, not to the caller awaiting it: a caller that gives
//! up (a request deadline, a dropped connection) leaves the slot held until
//! the database work has really finished, so at most `size` operations ever
//! run and at most `size` clients are ever kept.

use anyhow::Result;
use polis_queue_adapter::jobs::transport::Connector;
use postgres::Client;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

pub fn zid_for_conversation_id(client: &mut Client, conversation_id: &str) -> Result<Option<i32>> {
    let rows = client.query(
        "select zid from zinvites where zinvite = ($1)",
        &[&conversation_id],
    )?;
    Ok(rows.first().map(|r| r.get::<_, i32>(0)))
}

/// Read the committed generation and transfer the JSONB text only when it
/// differs from a reusable body. Typed parameters let the client send parse,
/// bind and execute together, without preparing/closing a named statement.
pub fn math_main_refresh(
    client: &mut Client,
    zid: i32,
    math_env: &str,
    held_tick: Option<f64>,
) -> Result<Option<(i64, Option<String>)>> {
    use postgres::types::Type;
    let rows = client.query_typed(
        "select math_tick, case when math_tick::float8 = $3 then null else data::text end \
         from math_main where zid = $1 and math_env = $2",
        &[
            (&zid, Type::INT4),
            (&math_env, Type::TEXT),
            (&held_tick, Type::FLOAT8),
        ],
    )?;
    Ok(rows.first().map(|r| (r.get(0), r.get(1))))
}

/// `select tid from comments where zid = ($1) and mod >= 1 order by tid`
pub fn approved_tids(client: &mut Client, zid: i32) -> Result<Vec<i32>> {
    let rows = client.query(
        "select tid from comments where zid = ($1) and mod >= 1 order by tid",
        &[&zid],
    )?;
    Ok(rows.iter().map(|r| r.get::<_, i32>(0)).collect())
}

/// The database could not answer: no connection, no free pool slot in time,
/// a statement timeout, or any other query error. The route answers 502 for
/// this, so nginx asks the Node server instead of serving a wrong page.
#[derive(Debug)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "database unavailable: {}", self.0)
    }
}

impl std::error::Error for Unavailable {}

#[derive(Debug)]
pub(crate) struct DispatchedAcquireTimeout {
    pub waited: Duration,
}
impl std::fmt::Display for DispatchedAcquireTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dispatched pool acquire timeout")
    }
}
impl std::error::Error for DispatchedAcquireTimeout {}

/// True when `e` (or anything it wraps) is a database failure.
pub fn is_unavailable(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.is::<Unavailable>())
}

fn unavailable(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::Error::new(Unavailable(format!("{e:#}")))
}

/// What a pool says when no slot came free within its acquire timeout.
const ACQUIRE_TIMEOUT: &str = "pool acquire timeout";

/// True when `e` is a pool's refusal for want of a free slot within its
/// acquire timeout, and not a failure of the connection or of a statement.
pub(crate) fn is_acquire_timeout(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<Unavailable>()
            .is_some_and(|unavailable| unavailable.0 == ACQUIRE_TIMEOUT)
    })
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub size: usize,
    pub acquire_timeout: Duration,
    /// `statement_timeout` for every statement on a pooled connection.
    pub statement_timeout: Duration,
    /// A connection older than this is closed instead of reused.
    pub max_lifetime: Duration,
}

// Keepalive idle (2 s) plus three probes at one-second intervals. Recently
// used clients incur no checkout round trip; their first operation is bounded.
const IDLE_CHECK_AFTER: Duration = Duration::from_secs(5);

/// Connection bounds are local to each pool and independent of route timers.
/// Five seconds leaves room for a slow TLS/SCRAM setup without retaining slots
/// for minutes. Protocol operations also allow the existing statement timeout
/// plus one second for the server response; statement timeouts never change.
#[derive(Clone, Debug)]
pub struct ConnectionBounds {
    pub setup: Duration,
    pub io: Duration,
    pub dispatched_acquire: Duration,
}

impl Limits {
    pub fn connection_bounds(&self) -> ConnectionBounds {
        ConnectionBounds {
            setup: Duration::from_secs(5),
            io: Duration::from_secs(5).max(self.statement_timeout + Duration::from_secs(1)),
            dispatched_acquire: Duration::from_secs(5),
        }
    }
}

// Test-only observations preserve the production acquisition future and limits.
// A Pending poll is actual permit contention, unlike elapsed wall-clock time.
#[cfg(all(test, feature = "db-tests"))]
#[derive(Debug, Default)]
pub(crate) struct PoolEvidence {
    pub acquired: std::sync::atomic::AtomicUsize,
    pub pending: std::sync::atomic::AtomicUsize,
    pub acquire_timeouts: std::sync::atomic::AtomicUsize,
    pub completed: std::sync::atomic::AtomicUsize,
    pub errors: std::sync::atomic::AtomicUsize,
    pub deadlines: std::sync::atomic::AtomicUsize,
}

#[cfg(all(test, feature = "db-tests"))]
impl PoolEvidence {
    pub fn snapshot(&self) -> [usize; 6] {
        use std::sync::atomic::Ordering::SeqCst;
        [
            self.acquired.load(SeqCst),
            self.pending.load(SeqCst),
            self.acquire_timeouts.load(SeqCst),
            self.completed.load(SeqCst),
            self.errors.load(SeqCst),
            self.deadlines.load(SeqCst),
        ]
    }
}

/// Writer pools built by this process, for the tests that prove a mode builds
/// none.
#[cfg(test)]
pub(crate) static WRITER_POOLS_BUILT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Pools of either kind built by this process, for the tests that pin what a
/// startup builds.
#[cfg(test)]
pub(crate) static POOLS_BUILT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub struct Pool {
    connector: Connector,
    idle: Mutex<Vec<(Client, Instant, Instant)>>,
    permits: Arc<Semaphore>,
    limits: Limits,
    bounds: ConnectionBounds,
    writable: bool,
    lock_timeout: Option<Duration>,
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) evidence: PoolEvidence,
}

impl Drop for Pool {
    fn drop(&mut self) {
        let idle = std::mem::take(self.idle.get_mut().unwrap_or_else(|e| e.into_inner()));
        if idle.is_empty() {
            return;
        }
        // Synchronous postgres clients own a runtime. Their destructor cannot
        // run inside Tokio, including when the last App is released on SIGINT.
        // A plain thread works even while the outer runtime is shutting down.
        // Active operations retain an Arc, so the last drop cannot race them.
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::spawn(move || drop(idle)).join();
        } else {
            drop(idle);
        }
    }
}

impl Pool {
    /// Keep all connections occupied until a test releases the permit.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn hold_all_slots(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        Ok(self
            .permits
            .clone()
            .try_acquire_many_owned(self.limits.size as u32)?)
    }

    pub(crate) fn statement_timeout(&self) -> Duration {
        self.limits.statement_timeout
    }

    pub(crate) fn refresh_timeout(&self) -> Duration {
        self.limits
            .acquire_timeout
            .saturating_add(self.limits.statement_timeout)
    }

    pub(crate) fn health(&self, reachable: bool) -> crate::js::Js {
        let mut body = crate::js::Obj::new();
        body.set("readOnly", crate::js::Js::Bool(!self.writable));
        body.set("reachable", crate::js::Js::Bool(reachable));
        for (key, value) in [
            ("limit", self.limits.size as u128),
            ("available", self.permits.available_permits() as u128),
            ("acquireTimeoutMs", self.limits.acquire_timeout.as_millis()),
            (
                "statementTimeoutMs",
                self.limits.statement_timeout.as_millis(),
            ),
            ("maxLifetimeMs", self.limits.max_lifetime.as_millis()),
        ] {
            body.set(key, crate::js::Js::Num(value as f64));
        }
        crate::js::Js::Obj(body)
    }

    pub fn new(connector: Connector, limits: Limits) -> Arc<Self> {
        Self::configured(connector, limits, false, None)
    }

    /// Read-only admission pool whose lock waits are bounded below its
    /// statement timeout so table-level locks hand votes back promptly.
    pub(crate) fn read_bounded_lock(
        connector: Connector,
        limits: Limits,
        lock_timeout: Duration,
    ) -> Arc<Self> {
        Self::configured(connector, limits, false, Some(lock_timeout))
    }

    /// Only explicitly configured writers use independent instances of this pool.
    pub(crate) fn writer(connector: Connector, limits: Limits) -> Arc<Self> {
        #[cfg(test)]
        WRITER_POOLS_BUILT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self::configured(connector, limits, true, None)
    }

    fn configured(
        connector: Connector,
        limits: Limits,
        writable: bool,
        lock_timeout: Option<Duration>,
    ) -> Arc<Self> {
        #[cfg(test)]
        POOLS_BUILT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Arc::new(Self {
            connector,
            idle: Mutex::new(Vec::new()),
            permits: Arc::new(Semaphore::new(limits.size)),
            bounds: limits.connection_bounds(),
            limits,
            writable,
            lock_timeout,
            #[cfg(all(test, feature = "db-tests"))]
            evidence: PoolEvidence::default(),
        })
    }

    fn connect(&self) -> Result<Client> {
        self.connect_until(Instant::now() + self.bounds.setup)
    }

    fn connect_until(&self, deadline: Instant) -> Result<Client> {
        let mut client = self.connector.connect_bounded(deadline, self.bounds.io)?;
        // Read pools retain their session guard. The writer has independent
        // slots and bounds lock waits as well as statement execution.
        let mode = if self.writable { "WRITE" } else { "ONLY" };
        client.batch_execute(&format!(
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ {mode}; SET statement_timeout = {}",
            self.limits.statement_timeout.as_millis()
        ))?;
        if self.writable {
            client.batch_execute(
                "SET lock_timeout = 100; SET idle_in_transaction_session_timeout = 1000",
            )?;
        } else if let Some(lock_timeout) = self.lock_timeout {
            client.batch_execute(&format!("SET lock_timeout = {}", lock_timeout.as_millis()))?;
        }
        client.set_deadline(None);
        Ok(client)
    }

    async fn acquire_writer_permit(
        self: &Arc<Self>,
        alarm: Option<(Duration, Box<dyn FnOnce() + Send>)>,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let acquire = self.permits.clone().acquire_owned();
        #[cfg(all(test, feature = "db-tests"))]
        let acquire = {
            use std::{future::Future, sync::atomic::Ordering::SeqCst, task::Poll};
            let mut acquire = Box::pin(acquire);
            let mut observed_pending = false;
            std::future::poll_fn(move |cx| {
                let result = acquire.as_mut().poll(cx);
                if matches!(result, Poll::Pending) && !observed_pending {
                    observed_pending = true;
                    self.evidence.pending.fetch_add(1, SeqCst);
                }
                result
            })
        };
        let permit = if let Some((alarm_after, alarm)) = alarm {
            let started = Instant::now();
            let deadline = tokio::time::Instant::now() + self.bounds.dispatched_acquire;
            tokio::pin!(acquire);
            tokio::time::timeout_at(deadline, async {
                match tokio::time::timeout(alarm_after, &mut acquire).await {
                    Ok(result) => result,
                    Err(_) => {
                        alarm();
                        acquire.await
                    }
                }
            })
            .await
            .map_err(|_| {
                anyhow::Error::new(DispatchedAcquireTimeout {
                    waited: started.elapsed(),
                })
                .context(Unavailable("dispatched pool acquire timeout".into()))
            })?
        } else {
            tokio::time::timeout(self.limits.acquire_timeout, acquire)
                .await
                .map_err(|_| {
                    #[cfg(all(test, feature = "db-tests"))]
                    self.evidence
                        .acquire_timeouts
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    unavailable(ACQUIRE_TIMEOUT)
                })?
        }
        .map_err(unavailable)?;
        #[cfg(all(test, feature = "db-tests"))]
        self.evidence
            .acquired
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(permit)
    }

    fn pop_writer_cached(&self, setup_deadline: Instant) -> Result<Option<(Client, Instant)>> {
        let cached = self
            .idle
            .lock()
            .map_err(|_| unavailable("pool lock"))?
            .pop();
        Ok(match cached {
            Some((mut client, born, returned))
                if born.elapsed() < self.limits.max_lifetime && !client.is_closed() =>
            {
                if returned.elapsed() > IDLE_CHECK_AFTER {
                    client.set_deadline(Some(setup_deadline));
                    let check = client.check_connection();
                    client.set_deadline(None);
                    match check {
                        Ok(()) => Some((client, born)),
                        Err(error) => {
                            client.close_now();
                            drop(client);
                            if Instant::now() >= setup_deadline {
                                return Err(unavailable(error));
                            }
                            None
                        }
                    }
                } else {
                    Some((client, born))
                }
            }
            Some((mut client, _, _)) => {
                client.close_now();
                drop(client);
                None
            }
            None => None,
        })
    }

    fn connect_observed(
        &self,
        setup_deadline: Instant,
        observation: &Option<Arc<crate::db_connect::Observation>>,
    ) -> Result<(Client, Instant)> {
        let mut scope = observation.as_ref().map(|o| o.begin());
        let client = self.connect_until(setup_deadline).map_err(unavailable)?;
        if let Some(scope) = scope.as_mut() {
            scope.succeeded();
        }
        drop(scope);
        Ok((client, Instant::now()))
    }

    /// Run a transactional writer operation on a writer pool, recovering at most
    /// once from a stale cached idle socket strictly before any write statement
    /// is sent, and ending any failed `COMMIT` so a dead backend is discarded.
    ///
    /// Phase 1 (`BEGIN ISOLATION LEVEL READ COMMITTED` + `set_local`) runs
    /// before `write` is invoked and modifies no table data. If Phase 1 fails on
    /// a cached idle connection, that connection is discarded and one fresh
    /// connection is opened within the pool's single `setup` bound.
    ///
    /// Phase 2 (`write`) is `FnOnce` and consumed only after Phase 1 succeeds:
    /// it can execute at most once and is never retried regardless of failure.
    ///
    /// Confined to writer pools (`self.writable`); read routes stay on `with`.
    pub(crate) async fn with_writer_transaction<T, W>(
        self: &Arc<Self>,
        alarm: Option<(Duration, Box<dyn FnOnce() + Send>)>,
        set_local: &'static str,
        write: W,
    ) -> Result<T>
    where
        T: Send + 'static,
        W: FnOnce(&mut postgres::Transaction<'_>) -> Result<WriterTx<T>> + Send + 'static,
    {
        self.with_writer_transaction_until(alarm, set_local, None, write)
            .await
    }

    /// The optional absolute deadline spans acquisition, both setup attempts,
    /// every statement and the COMMIT or explicit ROLLBACK acknowledgement.
    pub(crate) async fn with_writer_transaction_until<T, W>(
        self: &Arc<Self>,
        alarm: Option<(Duration, Box<dyn FnOnce() + Send>)>,
        set_local: &'static str,
        until: Option<Instant>,
        write: W,
    ) -> Result<T>
    where
        T: Send + 'static,
        W: FnOnce(&mut postgres::Transaction<'_>) -> Result<WriterTx<T>> + Send + 'static,
    {
        debug_assert!(self.writable);
        let permit = match until {
            Some(end) => tokio::time::timeout_at(end.into(), self.acquire_writer_permit(alarm))
                .await
                .map_err(|_| unavailable("writer deadline"))??,
            None => self.acquire_writer_permit(alarm).await?,
        };
        let pool = self.clone();
        let observation = crate::db_connect::OBSERVATION.try_with(Arc::clone).ok();
        tokio::task::spawn_blocking(move || -> Result<T> {
            let _permit = permit;
            let setup = Instant::now() + pool.bounds.setup;
            let setup_deadline = until.map_or(setup, |end| end.min(setup));
            if Instant::now() >= setup_deadline {
                return Err(unavailable("writer deadline"));
            }
            #[cfg(all(test, feature = "db-tests"))]
            struct Completion<'a>(&'a PoolEvidence, bool);
            #[cfg(all(test, feature = "db-tests"))]
            impl Drop for Completion<'_> {
                fn drop(&mut self) {
                    use std::sync::atomic::Ordering::SeqCst;
                    if !self.1 {
                        self.0.errors.fetch_add(1, SeqCst);
                    }
                    self.0.completed.fetch_add(1, SeqCst);
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            let mut completion = Completion(&pool.evidence, false);
            let mut write = Some(write);
            let cached = pool.pop_writer_cached(setup_deadline)?;
            let (client, born, out) = match cached {
                Some((mut client, born)) => {
                    match run_writer_tx(
                        &mut client,
                        setup_deadline,
                        until,
                        set_local,
                        true,
                        &mut write,
                    ) {
                        WriterAttempt::Done(res) => (client, born, res.map_err(unavailable)),
                        WriterAttempt::RetryCached(first_err) => {
                            // Dead cached idle socket failed at BEGIN / SET LOCAL before
                            // any write statement ran. Discard it immediately without
                            // waiting for peer FIN and open at most one fresh connection
                            // within the remaining setup bound.
                            client.close_now();
                            drop(client);
                            if Instant::now() >= setup_deadline {
                                return Err(unavailable(first_err));
                            }
                            let (mut fresh, fresh_born) =
                                pool.connect_observed(setup_deadline, &observation)?;
                            let res = match run_writer_tx(
                                &mut fresh,
                                setup_deadline,
                                until,
                                set_local,
                                false,
                                &mut write,
                            ) {
                                WriterAttempt::Done(res) => res,
                                WriterAttempt::RetryCached(e) => Err(e),
                            };
                            (fresh, fresh_born, res.map_err(unavailable))
                        }
                    }
                }
                None => {
                    if Instant::now() >= setup_deadline {
                        return Err(unavailable("writer setup deadline expired"));
                    }
                    let (mut fresh, fresh_born) =
                        pool.connect_observed(setup_deadline, &observation)?;
                    let res = match run_writer_tx(
                        &mut fresh,
                        setup_deadline,
                        until,
                        set_local,
                        false,
                        &mut write,
                    ) {
                        WriterAttempt::Done(res) => res,
                        WriterAttempt::RetryCached(e) => Err(e),
                    };
                    (fresh, fresh_born, res.map_err(unavailable))
                }
            };
            let mut client = client;
            if until.is_some() {
                client.set_io_timeout(Some(pool.bounds.io));
                if out.is_err() || born.elapsed() >= pool.limits.max_lifetime {
                    client.close_now();
                }
            }
            if !client.is_closed() && born.elapsed() < pool.limits.max_lifetime {
                let mut idle = pool.idle.lock().map_err(|_| unavailable("pool lock"))?;
                if idle.len() < pool.limits.size {
                    idle.push((client, born, Instant::now()));
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            {
                completion.1 = out.is_ok();
            }
            out
        })
        .await
        .map_err(unavailable)?
    }

    /// Run a two-phase writer operation whose Phase 1 (`prepare`) is a pure
    /// read/pre-write step (e.g. reading `zinvites`) and whose Phase 2 (`write`)
    /// is `FnOnce` and runs at most once after Phase 1 proves the connection
    /// live. If Phase 1 fails on a cached idle connection, that dead client is
    /// discarded and one fresh connection is opened within the pool's single
    /// `setup` bound.
    ///
    /// Confined to writer pools (`self.writable`); read routes stay on `with`.
    pub(crate) async fn with_writer_prepared<S, T, P, W>(
        self: &Arc<Self>,
        alarm: Option<(Duration, Box<dyn FnOnce() + Send>)>,
        prepare: P,
        write: W,
    ) -> Result<T>
    where
        S: Send + 'static,
        T: Send + 'static,
        P: Fn(&mut Client) -> Result<S> + Send + 'static,
        W: FnOnce(&mut Client, S) -> Result<T> + Send + 'static,
    {
        debug_assert!(self.writable);
        let permit = self.acquire_writer_permit(alarm).await?;
        let pool = self.clone();
        let observation = crate::db_connect::OBSERVATION.try_with(Arc::clone).ok();
        tokio::task::spawn_blocking(move || -> Result<T> {
            let _permit = permit;
            let setup_deadline = Instant::now() + pool.bounds.setup;
            #[cfg(all(test, feature = "db-tests"))]
            struct Completion<'a>(&'a PoolEvidence, bool);
            #[cfg(all(test, feature = "db-tests"))]
            impl Drop for Completion<'_> {
                fn drop(&mut self) {
                    use std::sync::atomic::Ordering::SeqCst;
                    if !self.1 {
                        self.0.errors.fetch_add(1, SeqCst);
                    }
                    self.0.completed.fetch_add(1, SeqCst);
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            let mut completion = Completion(&pool.evidence, false);
            let cached = pool.pop_writer_cached(setup_deadline)?;
            let (mut client, born, prepared) = match cached {
                Some((mut client, born)) => {
                    client.set_deadline(Some(setup_deadline));
                    let prep = prepare(&mut client);
                    client.set_deadline(None);
                    match prep {
                        Ok(state) => (client, born, state),
                        Err(first_err) => {
                            let retryable = is_retryable_phase1_anyhow(&client, &first_err);
                            if !retryable || Instant::now() >= setup_deadline {
                                if !retryable
                                    && !client.is_closed()
                                    && born.elapsed() < pool.limits.max_lifetime
                                    && let Ok(mut idle) = pool.idle.lock()
                                    && idle.len() < pool.limits.size
                                {
                                    idle.push((client, born, Instant::now()));
                                } else {
                                    client.close_now();
                                }
                                return Err(unavailable(first_err));
                            }
                            client.close_now();
                            drop(client);
                            let (mut fresh, fresh_born) =
                                pool.connect_observed(setup_deadline, &observation)?;
                            fresh.set_deadline(Some(setup_deadline));
                            let prep = prepare(&mut fresh).map_err(unavailable)?;
                            fresh.set_deadline(None);
                            (fresh, fresh_born, prep)
                        }
                    }
                }
                None => {
                    if Instant::now() >= setup_deadline {
                        return Err(unavailable("writer setup deadline expired"));
                    }
                    let (mut fresh, fresh_born) =
                        pool.connect_observed(setup_deadline, &observation)?;
                    fresh.set_deadline(Some(setup_deadline));
                    let prep = prepare(&mut fresh).map_err(unavailable)?;
                    fresh.set_deadline(None);
                    (fresh, fresh_born, prep)
                }
            };
            let out = write(&mut client, prepared).map_err(unavailable);
            if !client.is_closed() && born.elapsed() < pool.limits.max_lifetime {
                let mut idle = pool.idle.lock().map_err(|_| unavailable("pool lock"))?;
                if idle.len() < pool.limits.size {
                    idle.push((client, born, Instant::now()));
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            {
                completion.1 = out.is_ok();
            }
            out
        })
        .await
        .map_err(unavailable)?
    }

    /// Runs `f` on a pooled connection on the blocking thread pool. Any
    /// failure is [`Unavailable`]. A client whose connection broke, or that
    /// has outlived `max_lifetime`, is discarded; the next call opens a fresh one.
    ///
    /// The slot is moved into the blocking closure and released only when
    /// that closure returns, after the client is back in `idle` or dropped.
    /// Cancelling the returned future (dropping it while the query or the
    /// connect is still running) therefore frees nothing early.
    pub async fn with<T, F>(self: &Arc<Self>, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Client) -> Result<T> + Send + 'static,
    {
        self.with_acquire_policy(None, None, f).await
    }

    /// Wait for an already dispatched write within its pool's acquisition
    /// bound, reporting the alarm once without losing queue position. Expiry
    /// is a dispatch error, never a pre-dispatch hand-back. No connection or
    /// blocking worker is held while waiting for the permit.
    pub(crate) async fn with_acquire_alarm<T, F>(
        self: &Arc<Self>,
        alarm_after: Duration,
        alarm: impl FnOnce() + Send + 'static,
        f: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Client) -> Result<T> + Send + 'static,
    {
        self.with_acquire_policy(Some((alarm_after, Box::new(alarm))), None, f)
            .await
    }

    /// Do not open a startup-check connection after its blocking-queue wait
    /// has consumed the whole process deadline.
    pub(crate) async fn with_startup_deadline<T, F>(
        self: &Arc<Self>,
        deadline: Instant,
        f: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Client) -> Result<T> + Send + 'static,
    {
        self.with_acquire_policy(None, Some(deadline), f).await
    }

    async fn with_acquire_policy<T, F>(
        self: &Arc<Self>,
        alarm: Option<(Duration, Box<dyn FnOnce() + Send>)>,
        startup_deadline: Option<Instant>,
        f: F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Client) -> Result<T> + Send + 'static,
    {
        // For a copy of a read that the shadow is observing, how long this
        // operation took, whether it ends or is dropped at a deadline. Every
        // other request has no record, and nothing is measured for it.
        struct Timed(Option<Instant>);
        impl Drop for Timed {
            fn drop(&mut self) {
                if let Some(started) = self.0 {
                    crate::shadow::reads::database_time(started.elapsed());
                }
            }
        }
        let _timed = Timed(crate::shadow::reads::observing().then(Instant::now));
        let acquire = self.permits.clone().acquire_owned();
        #[cfg(all(test, feature = "db-tests"))]
        let acquire = {
            use std::{future::Future, sync::atomic::Ordering::SeqCst, task::Poll};
            let mut acquire = Box::pin(acquire);
            let mut observed_pending = false;
            std::future::poll_fn(move |cx| {
                let result = acquire.as_mut().poll(cx);
                if matches!(result, Poll::Pending) && !observed_pending {
                    observed_pending = true;
                    self.evidence.pending.fetch_add(1, SeqCst);
                }
                result
            })
        };
        let permit = if let Some((alarm_after, alarm)) = alarm {
            let started = Instant::now();
            let deadline = tokio::time::Instant::now() + self.bounds.dispatched_acquire;
            tokio::pin!(acquire);
            tokio::time::timeout_at(deadline, async {
                match tokio::time::timeout(alarm_after, &mut acquire).await {
                    Ok(result) => result,
                    Err(_) => {
                        alarm();
                        acquire.await
                    }
                }
            })
            .await
            .map_err(|_| {
                anyhow::Error::new(DispatchedAcquireTimeout {
                    waited: started.elapsed(),
                })
                .context(Unavailable("dispatched pool acquire timeout".into()))
            })?
        } else {
            tokio::time::timeout(self.limits.acquire_timeout, acquire)
                .await
                .map_err(|_| {
                    #[cfg(all(test, feature = "db-tests"))]
                    self.evidence
                        .acquire_timeouts
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    unavailable(ACQUIRE_TIMEOUT)
                })?
        }
        .map_err(unavailable)?;
        #[cfg(all(test, feature = "db-tests"))]
        self.evidence
            .acquired
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let pool = self.clone();
        let observation = crate::db_connect::OBSERVATION.try_with(Arc::clone).ok();
        tokio::task::spawn_blocking(move || -> Result<T> {
            let _permit = permit;
            if startup_deadline.is_some_and(|until| Instant::now() >= until) {
                return Err(unavailable("startup deadline"));
            }
            #[cfg(all(test, feature = "db-tests"))]
            struct Completion<'a>(&'a PoolEvidence, bool);
            #[cfg(all(test, feature = "db-tests"))]
            impl Drop for Completion<'_> {
                fn drop(&mut self) {
                    use std::sync::atomic::Ordering::SeqCst;
                    if !self.1 {
                        self.0.errors.fetch_add(1, SeqCst);
                    }
                    self.0.completed.fetch_add(1, SeqCst);
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            let mut completion = Completion(&pool.evidence, false);
            let cached = pool
                .idle
                .lock()
                .map_err(|_| unavailable("pool lock"))?
                .pop();
            let cached = match cached {
                Some((mut client, born, returned))
                    if born.elapsed() < pool.limits.max_lifetime && !client.is_closed() =>
                {
                    // Idle sockets are not polled by the synchronous runtime.
                    // Only check after the keepalive detection window. A failed
                    // check discards the client without a second setup attempt.
                    if returned.elapsed() > IDLE_CHECK_AFTER {
                        client.check_connection().map_err(unavailable)?;
                    }
                    Some((client, born))
                }
                Some((client, _, _)) => {
                    // Close the old socket before starting its replacement;
                    // a discarded match value otherwise lives to scope end.
                    drop(client);
                    None
                }
                None => None,
            };
            let (mut client, born) = match cached {
                Some(cached) => cached,
                None => {
                    let mut scope = observation.as_ref().map(|o| o.begin());
                    let client = pool.connect().map_err(unavailable)?;
                    if let Some(scope) = scope.as_mut() {
                        scope.succeeded();
                    }
                    drop(scope);
                    (client, Instant::now())
                }
            };
            let out = f(&mut client).map_err(unavailable);
            if !client.is_closed() && born.elapsed() < pool.limits.max_lifetime {
                let mut idle = pool.idle.lock().map_err(|_| unavailable("pool lock"))?;
                if idle.len() < pool.limits.size {
                    idle.push((client, born, Instant::now()));
                }
            }
            #[cfg(all(test, feature = "db-tests"))]
            {
                completion.1 = out.is_ok();
            }
            out
        })
        .await
        .map_err(unavailable)?
    }

    /// Poisons the lock on the idle connections, as a thread that panics
    /// while holding it would: every operation then fails at that lock until
    /// `clear_idle_poison`.
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn poison_idle(&self) {
        std::thread::scope(|scope| {
            let _ = scope
                .spawn(|| {
                    let _held = self.idle.lock();
                    panic!("poisoning the idle connections' lock");
                })
                .join();
        });
    }

    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn clear_idle_poison(&self) {
        self.idle.clear_poison();
    }

    #[cfg(all(test, feature = "db-tests"))]
    fn idle_len(&self) -> usize {
        self.idle.lock().unwrap().len()
    }

    /// `select 1` through the pool, for `/health`.
    pub async fn ping(self: &Arc<Self>) -> bool {
        self.with(|c| Ok(c.query_one("select 1", &[])?.get::<_, i32>(0) == 1))
            .await
            .unwrap_or(false)
    }
}

/// Outcome returned by the single write-phase closure of
/// [`Pool::with_writer_transaction`].
pub(crate) enum WriterTx<T> {
    /// Commit the transaction; on a failed `COMMIT`, [`end_failed_commit`] runs
    /// so a dead backend is evicted from the pool and an aborted transaction is
    /// ended.
    Commit(T),
    /// Roll back the transaction (without committing) and return `T` as `Ok(T)`.
    Abort(T),
}

enum WriterAttempt<T> {
    Done(Result<T>),
    RetryCached(anyhow::Error),
}

/// Upper bound on sending `ROLLBACK` after a non-fatal `COMMIT` error.
#[cfg(all(test, feature = "db-tests"))]
const FAILED_COMMIT_ROLLBACK_BOUND: Duration = Duration::from_millis(50);

fn is_fatal_db_error(db: &postgres::error::DbError) -> bool {
    matches!(
        db.parsed_severity(),
        Some(postgres::error::Severity::Fatal | postgres::error::Severity::Panic)
    ) || matches!(db.severity(), "FATAL" | "PANIC")
}

/// Whether a Phase 1 error on a cached idle connection reflects a dead socket
/// or terminated backend session rather than a live server error (such as
/// `57014 query_canceled` under CPU load, lock contention, or row decoding).
fn is_retryable_phase1_error(client: &Client, error: &postgres::Error) -> bool {
    if client.is_closed() || error.is_closed() {
        return true;
    }
    if let Some(db) = error.as_db_error() {
        return is_fatal_db_error(db)
            || db.code().code().starts_with("08")
            || matches!(
                *db.code(),
                postgres::error::SqlState::ADMIN_SHUTDOWN
                    | postgres::error::SqlState::CRASH_SHUTDOWN
                    | postgres::error::SqlState::CANNOT_CONNECT_NOW
            );
    }
    std::error::Error::source(error)
        .is_some_and(|source| source.downcast_ref::<std::io::Error>().is_some())
}

fn is_retryable_phase1_anyhow(client: &Client, error: &anyhow::Error) -> bool {
    if client.is_closed() {
        return true;
    }
    error
        .downcast_ref::<postgres::Error>()
        .is_some_and(|pg| is_retryable_phase1_error(client, pg))
}

enum WriterTxFail {
    Phase1(postgres::Error),
    Commit(postgres::Error),
}

fn run_writer_tx<T, W>(
    client: &mut Client,
    setup_deadline: Instant,
    until: Option<Instant>,
    set_local: &str,
    cached: bool,
    write: &mut Option<W>,
) -> WriterAttempt<T>
where
    W: FnOnce(&mut postgres::Transaction<'_>) -> Result<WriterTx<T>>,
{
    client.set_deadline(Some(setup_deadline));
    // A real row wait may exceed the ordinary five-second I/O limit.
    // Setup is still capped above. Restore the session limit before reuse.
    if until.is_some() {
        client.set_io_timeout(None);
    }
    let outcome: std::result::Result<Result<T>, WriterTxFail> = match client
        .build_transaction()
        .isolation_level(postgres::IsolationLevel::ReadCommitted)
        .start()
    {
        Err(error) => Err(WriterTxFail::Phase1(error)),
        Ok(mut tx) => match tx.batch_execute(set_local) {
            Err(error) => {
                // Keep setup_deadline active across drop(tx)'s implicit ROLLBACK too.
                drop(tx);
                Err(WriterTxFail::Phase1(error))
            }
            Ok(()) => {
                tx.set_deadline(until);
                match write.take() {
                    None => Ok(Err(anyhow::anyhow!("writer closure already consumed"))),
                    Some(write) => match write(&mut tx) {
                        Ok(WriterTx::Commit(value)) => match tx.commit() {
                            Ok(()) => Ok(Ok(value)),
                            Err(error) => Err(WriterTxFail::Commit(error)),
                        },
                        // A caller may act on the abort only after PostgreSQL
                        // confirms it. A lost reply discards the socket.
                        Ok(WriterTx::Abort(value)) if until.is_some() => {
                            Ok(tx.rollback().map(|()| value).map_err(Into::into))
                        }
                        Ok(WriterTx::Abort(value)) => {
                            drop(tx);
                            Ok(Ok(value))
                        }
                        Err(error) => {
                            drop(tx);
                            Ok(Err(error))
                        }
                    },
                }
            }
        },
    };
    client.set_deadline(None);
    match outcome {
        Ok(res) => WriterAttempt::Done(res),
        Err(WriterTxFail::Phase1(error)) => {
            if is_retryable_phase1_error(client, &error) {
                client.close_now();
                if cached {
                    WriterAttempt::RetryCached(error.into())
                } else {
                    WriterAttempt::Done(Err(error.into()))
                }
            } else {
                WriterAttempt::Done(Err(error.into()))
            }
        }
        Err(WriterTxFail::Commit(error)) => {
            // Never wait on or reuse a writer-pool connection whose COMMIT failed:
            // drop the socket immediately without sending another statement.
            client.close_now();
            WriterAttempt::Done(Err(anyhow::anyhow!(
                "commit acknowledgement unavailable: {error}"
            )))
        }
    }
}

/// After a `COMMIT` that failed on a direct client outside a writer pool.
/// The driver counts a transaction as finished from the moment it sends
/// `COMMIT`, so `Transaction::drop` sends no `ROLLBACK`. Sends a tightly
/// bounded `ROLLBACK` so a healthy session leaves any aborted transaction block
/// while a dead or stalled socket closes promptly instead of blocking for the
/// full I/O timeout.
#[cfg(all(test, feature = "db-tests"))]
pub(crate) fn end_failed_commit(c: &mut Client) {
    if c.is_closed() {
        return;
    }
    c.set_deadline(Some(Instant::now() + FAILED_COMMIT_ROLLBACK_BOUND));
    if c.batch_execute("ROLLBACK").is_err() {
        c.close_now();
    }
    c.set_deadline(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    use postgres::Config as PgConfig;
    #[cfg(feature = "db-tests")]
    use postgres::NoTls;

    fn limits() -> Limits {
        Limits {
            size: 2,
            acquire_timeout: Duration::from_millis(500),
            statement_timeout: Duration::from_millis(300),
            max_lifetime: Duration::from_secs(60),
        }
    }

    #[test]
    fn health_uses_configured_limits_and_current_free_slots() {
        let pg: PgConfig = "postgresql://u@127.0.0.1:1/d".parse().unwrap();
        let pool = Pool::new(Connector::Plain(Box::new(pg)), limits());
        let held = pool.permits.try_acquire().unwrap();
        let body: serde_json::Value =
            serde_json::from_str(&crate::js::stringify(&pool.health(false))).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "readOnly": true, "reachable": false, "limit": 2, "available": 1,
                "acquireTimeoutMs": 500, "statementTimeoutMs": 300, "maxLifetimeMs": 60000
            })
        );
        drop(held);
        let body: serde_json::Value =
            serde_json::from_str(&crate::js::stringify(&pool.health(true))).unwrap();
        assert_eq!(body["available"], 2);
        assert_eq!(body["reachable"], true);
    }

    /// Nothing listens on port 1, so every call fails to connect.
    #[tokio::test]
    async fn a_refused_connection_is_unavailable() {
        let mut cfg: PgConfig = "postgresql://u@127.0.0.1:1/d".parse().unwrap();
        cfg.connect_timeout(Duration::from_secs(2));
        let pool = Pool::new(Connector::Plain(Box::new(cfg)), limits());
        let err = pool
            .with(|c| zid_for_conversation_id(c, "x"))
            .await
            .unwrap_err();
        assert!(is_unavailable(&err), "{err:#}");
        assert!(!pool.ping().await);
    }

    #[tokio::test]
    async fn a_full_pool_times_out_as_unavailable() {
        let mut cfg: PgConfig = "postgresql://u@127.0.0.1:1/d".parse().unwrap();
        cfg.connect_timeout(Duration::from_secs(2));
        let pool = Pool::new(
            Connector::Plain(Box::new(cfg)),
            Limits {
                size: 1,
                acquire_timeout: Duration::from_millis(50),
                ..limits()
            },
        );
        let _held = pool.permits.acquire().await.unwrap();
        let err = pool.with(|_| Ok(())).await.unwrap_err();
        assert!(
            is_unavailable(&err) && format!("{err}").contains("acquire"),
            "{err:#}"
        );
    }

    /// A caller that gives up while its connect is still stalled (a listener
    /// that accepts, says nothing for 600 ms, then hangs up) does not free its
    /// slot: with a pool of one, the next call waits for the slot and times
    /// out instead of starting a second connection alongside the first. The
    /// slot comes back once the stalled connect itself has ended.
    #[tokio::test]
    async fn a_cancelled_caller_keeps_its_slot_until_the_work_ends() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(600));
                    drop(stream);
                });
            }
        });
        let mut cfg: PgConfig = format!("postgresql://u@127.0.0.1:{port}/d")
            .parse()
            .unwrap();
        cfg.connect_timeout(Duration::from_millis(800));
        let pool = Pool::new(
            Connector::Plain(Box::new(cfg)),
            Limits {
                size: 1,
                acquire_timeout: Duration::from_millis(200),
                ..limits()
            },
        );
        let cancelled =
            tokio::time::timeout(Duration::from_millis(100), pool.with(|_| Ok(()))).await;
        assert!(cancelled.is_err(), "the first caller should have given up");
        let err = pool.with(|_| Ok(())).await.unwrap_err();
        assert!(
            is_unavailable(&err) && format!("{err}").contains("acquire"),
            "{err:#}"
        );
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Once the stalled connect has ended, the slot is free again.
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(pool.permits.available_permits(), 1);
    }

    /// Against a real Postgres (`--features db-tests`, `POLIS_API_TEST_DATABASE_URL`):
    /// the three queries on the schema's column types, the read-only session,
    /// the statement timeout and connection retirement.
    #[cfg(feature = "db-tests")]
    #[tokio::test]
    async fn the_three_queries_against_postgres() {
        let url = std::env::var("POLIS_API_TEST_DATABASE_URL")
            .expect("db-tests needs POLIS_API_TEST_DATABASE_URL");
        let schema = format!("polis_api_test_{}", std::process::id());
        let setup_url = url.clone();
        let setup_schema = schema.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = postgres::Client::connect(&setup_url, NoTls).unwrap();
            c.batch_execute(&format!(
                "DROP SCHEMA IF EXISTS {s} CASCADE; CREATE SCHEMA {s};
                 -- column types as in server/postgres/migrations/000000_initial.sql
                 CREATE TABLE {s}.zinvites (zid INTEGER NOT NULL, zinvite VARCHAR(300) NOT NULL, UNIQUE (zinvite));
                 CREATE TABLE {s}.math_main (zid INTEGER NOT NULL, math_env VARCHAR(999) NOT NULL, data jsonb NOT NULL,
                   last_vote_timestamp BIGINT NOT NULL, caching_tick BIGINT NOT NULL DEFAULT 0,
                   math_tick BIGINT NOT NULL DEFAULT -1, UNIQUE (zid, math_env));
                 CREATE TABLE {s}.comments (tid INTEGER NOT NULL, zid INTEGER NOT NULL, mod INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO {s}.zinvites VALUES (7, 'abc');
                 INSERT INTO {s}.math_main (zid, math_env, data, last_vote_timestamp, math_tick)
                   VALUES (7, 'p', '{{\"n\": 2, \"tids\": [1]}}', 0, 9), (7, 'q', '{{}}', 0, 1);
                 INSERT INTO {s}.comments VALUES (3, 7, 1), (1, 7, 0), (2, 7, 1), (4, 8, 1);",
                s = setup_schema
            ))
            .unwrap();
        })
        .await
        .unwrap();
        let mut cfg: PgConfig = url.parse().unwrap();
        cfg.options(&format!("-c search_path={schema}"));
        let pool = Pool::new(
            Connector::Plain(Box::new(cfg)),
            Limits {
                max_lifetime: Duration::from_millis(200),
                ..limits()
            },
        );
        assert_eq!(
            pool.with(|c| zid_for_conversation_id(c, "abc"))
                .await
                .unwrap(),
            Some(7)
        );
        assert_eq!(
            pool.with(|c| zid_for_conversation_id(c, "nope"))
                .await
                .unwrap(),
            None
        );
        let row = pool
            .with(|c| math_main_refresh(c, 7, "p", None))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.0, 9);
        assert_eq!(row.1.unwrap(), r#"{"n": 2, "tids": [1]}"#);
        assert!(
            pool.with(|c| math_main_refresh(c, 7, "r", None))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            pool.with(|c| approved_tids(c, 7)).await.unwrap(),
            vec![2, 3]
        );
        // Writes are refused by the session, and that is a database failure.
        let err = pool
            .with(|c| Ok(c.batch_execute("INSERT INTO zinvites VALUES (8, 'w')")?))
            .await
            .unwrap_err();
        assert!(
            is_unavailable(&err) && format!("{err:#}").contains("read-only"),
            "{err:#}"
        );
        // The statement timeout cancels a slow read.
        let err = pool
            .with(|c| Ok(c.batch_execute("SELECT pg_sleep(2)")?))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("statement timeout"), "{err:#}");
        // A connection past its lifetime is replaced, not reused.
        let first = pool
            .with(|c| {
                Ok(c.query_one("select pg_backend_pid()", &[])?
                    .get::<_, i32>(0))
            })
            .await
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let second = pool
            .with(|c| {
                Ok(c.query_one("select pg_backend_pid()", &[])?
                    .get::<_, i32>(0))
            })
            .await
            .unwrap();
        assert_ne!(first, second);
        // Cancellation: a caller abandons a running `pg_sleep`. Its slot stays
        // taken until the statement ends, so with a pool of one a second call
        // cannot run beside it, and no more than one client is ever kept.
        let mut one: PgConfig = url.parse().unwrap();
        one.options(&format!("-c search_path={schema}"));
        let single = Pool::new(
            Connector::Plain(Box::new(one)),
            Limits {
                size: 1,
                acquire_timeout: Duration::from_millis(100),
                statement_timeout: Duration::from_secs(5),
                max_lifetime: Duration::from_secs(60),
            },
        );
        assert_eq!(single.with(|_| Ok(())).await.unwrap(), ());
        let abandoned = tokio::time::timeout(
            Duration::from_millis(100),
            single.with(|c| Ok(c.batch_execute("SELECT pg_sleep(0.5)")?)),
        )
        .await;
        assert!(
            abandoned.is_err(),
            "the sleeping caller should have given up"
        );
        let err = single.with(|_| Ok(())).await.unwrap_err();
        assert!(format!("{err}").contains("acquire"), "{err:#}");
        tokio::time::sleep(Duration::from_millis(700)).await;
        single.with(|_| Ok(())).await.unwrap();
        assert_eq!(single.idle_len(), 1);
        tokio::task::spawn_blocking(move || drop(single))
            .await
            .unwrap();
        // Synchronous clients must be dropped off the async runtime.
        tokio::task::spawn_blocking(move || drop(pool))
            .await
            .unwrap();
        let cleanup = schema.clone();
        tokio::task::spawn_blocking(move || {
            let mut c = postgres::Client::connect(&url, NoTls).unwrap();
            c.batch_execute(&format!("DROP SCHEMA {cleanup} CASCADE"))
                .unwrap();
        })
        .await
        .unwrap();
    }
}

#[cfg(all(test, feature = "db-tests"))]
#[path = "connection_bounds_tests.rs"]
pub(crate) mod connection_bounds_tests;
