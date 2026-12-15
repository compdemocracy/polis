//! One primary-backed, read-only connection for background revocation refresh.
use crate::{config, db, route::App};
use anyhow::{Context, Result};
use polis_auth::revocation::{REFRESH_PERIOD, Revocations, Snapshot};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

pub(crate) struct Refresh {
    pool: Arc<db::Pool>,
    pub(crate) snapshot: Arc<Revocations>,
    successes: AtomicU64,
    failures: AtomicU64,
}
impl Refresh {
    #[cfg(all(test, feature = "db-tests"))]
    pub(crate) fn startup_pools(&self) -> [&Arc<db::Pool>; 1] {
        // No rest pattern: new fields must be classified for this inventory.
        let Self {
            pool,
            snapshot: _,
            successes: _,
            failures: _,
        } = self;
        [pool]
    }

    pub(crate) async fn load(pool: Arc<db::Pool>) -> Result<Arc<Self>> {
        let snapshot = pool
            .with(|c| {
                Snapshot::load(c).map_err(|_| anyhow::anyhow!("revocation snapshot unavailable"))
            })
            .await?;
        Ok(Arc::new(Self {
            pool,
            snapshot: Revocations::new(snapshot),
            successes: AtomicU64::new(1),
            failures: AtomicU64::new(0),
        }))
    }
    pub(crate) async fn refresh(&self) {
        match self
            .pool
            .with(|c| {
                Snapshot::load(c).map_err(|_| anyhow::anyhow!("revocation snapshot unavailable"))
            })
            .await
        {
            Ok(snapshot) => {
                self.snapshot.replace(snapshot);
                self.successes.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.failures.fetch_add(1, Ordering::Relaxed);
                // One attempt and fixed warning per period; never log SQL,
                // connection strings, participant IDs or credential material.
                eprintln!(
                    "{{\"event\":\"{}treevite_revocation_refresh_failed\"}}",
                    crate::shadow::event_prefix()
                );
            }
        }
    }
    pub(crate) async fn run(self: Arc<Self>) {
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + REFRESH_PERIOD, REFRESH_PERIOD);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticks.tick().await;
            self.refresh().await;
        }
    }
}
pub(crate) fn limits() -> db::Limits {
    db::Limits {
        size: 1,
        acquire_timeout: Duration::from_millis(100),
        statement_timeout: Duration::from_secs(5),
        max_lifetime: Duration::from_secs(300),
    }
}
pub(crate) async fn configure(app: &mut App) -> Result<Option<tokio::task::JoinHandle<()>>> {
    if app.comment_participant_verifier.is_none()
        && app.participant_verifier.is_none()
        && app.post_votes.is_none()
        && app.post_votes_observe.is_none()
        && app.topic_selection_writer.is_none()
        && app.post_comments.is_none()
        && app.post_comments_observe.is_none()
    {
        return Ok(None);
    }
    // A replica's unbounded lag cannot meet the revocation deadline.
    let dsn = std::env::var("POLIS_API_REVOCATION_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .context("participant routes require a primary revocation database")?;
    let refresh = Refresh::load(db::Pool::new(
        config::connector_for_dsn(&dsn, "polis-api-revocations/1")?,
        limits(),
    ))
    .await?;
    if let Some(verifier) = &mut app.comment_participant_verifier {
        Arc::get_mut(verifier)
            .context("comment participant verifier already shared at boot")?
            .set_revocations(refresh.snapshot.clone());
    }
    if let Some(verifier) = &mut app.participant_verifier {
        Arc::get_mut(verifier)
            .context("participant verifier already shared at boot")?
            .set_revocations(refresh.snapshot.clone());
    }
    if let Some(writer) = &mut app.post_votes {
        writer.set_revocations(refresh.snapshot.clone());
    }
    if let Some(observer) = &mut app.post_votes_observe {
        observer.set_revocations(refresh.snapshot.clone());
    }
    if let Some(writer) = &mut app.topic_selection_writer {
        writer.set_revocations(refresh.snapshot.clone());
    }
    if let Some(writer) = &mut app.post_comments {
        writer.set_revocations(refresh.snapshot.clone());
    }
    if let Some(observer) = &mut app.post_comments_observe {
        observer.set_revocations(refresh.snapshot.clone());
    }
    app.revocations = Some(refresh.clone());
    Ok(Some(tokio::spawn(refresh.run())))
}

/// Read-only view of the participant verifiers that carry the revocation
/// snapshot, without borrowing any writable service handle or database pool.
pub(crate) struct Checker<'a> {
    verifiers: [Option<&'a polis_auth::participant::Verifier>; 2],
}

impl<'a> Checker<'a> {
    pub(crate) fn for_vote_writer(
        app: &'a App,
        writer: &'a polis_auth::participant::Verifier,
    ) -> Self {
        Self {
            verifiers: [app.participant_verifier.as_deref(), Some(writer)],
        }
    }

    pub(crate) fn refusal(&self, raw: &str, now: u64) -> Option<polis_auth::Refusal> {
        self.verifiers
            .into_iter()
            .flatten()
            .find_map(|v| v.check_revocation(raw, now).err())
    }
}

/// Revocation check for `req`. The verifier installed by
/// `POLIS_API_PARTICIPANT_READS=1` (`comment_participant_verifier`) applies
/// exclusively to `GET`/`HEAD /api/v3/comments` so other routes keep their
/// off-switch behavior, while independent writer/observer verifiers continue
/// enforcing revocation unchanged.
pub(crate) fn refusal_for_request(
    app: &App,
    req: &crate::http::Request,
    raw: &str,
    now: u64,
) -> Option<polis_auth::Refusal> {
    let comment_list =
        req.path() == crate::comments::PATH && matches!(req.method.as_str(), "GET" | "HEAD");
    comment_list
        .then_some(app.comment_participant_verifier.as_ref())
        .flatten()
        .and_then(|v| v.check_revocation(raw, now).err())
        .or_else(|| refusal(app, raw, now))
}

pub(crate) fn refusal(app: &App, raw: &str, now: u64) -> Option<polis_auth::Refusal> {
    app.participant_verifier
        .as_ref()
        .and_then(|v| v.check_revocation(raw, now).err())
        .or_else(|| {
            app.post_votes
                .as_ref()
                .and_then(|w| w.check_revocation(raw, now).err())
        })
        .or_else(|| {
            app.post_votes_observe
                .as_ref()
                .and_then(|o| o.check_revocation(raw, now).err())
        })
        .or_else(|| {
            app.topic_selection_writer
                .as_ref()
                .and_then(|w| w.check_revocation(raw, now).err())
        })
        .or_else(|| {
            app.post_comments
                .as_ref()
                .and_then(|w| w.check_revocation(raw, now).err())
        })
        .or_else(|| {
            app.post_comments_observe
                .as_ref()
                .and_then(|o| o.check_revocation(raw, now).err())
        })
}
pub(crate) fn health(app: &App) -> crate::js::Js {
    let mut out = crate::js::Obj::new();
    out.set("loaded", crate::js::Js::Bool(app.revocations.is_some()));
    if let Some(r) = &app.revocations {
        let snapshot = r.snapshot.snapshot();
        for (key, value) in [
            ("revoked", snapshot.len() as u64),
            ("bytes", snapshot.bytes() as u64),
            ("refreshSuccesses", r.successes.load(Ordering::Relaxed)),
            ("refreshFailures", r.failures.load(Ordering::Relaxed)),
        ] {
            out.set(key, crate::js::Js::Num(value as f64));
        }
    }
    crate::js::Js::Obj(out)
}
