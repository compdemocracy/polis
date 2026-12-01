//! Waiting for a connection, as Node's participation pools do, for the vote
//! writer and the comment writer.
//!
//! Without its switch a writer hands a request back to Node (502, marked, before
//! anything is written) when its admission read cannot get a connection within
//! 100 ms or does not finish within 250 ms, and the comment writer also when its
//! insert cannot get a connection within 100 ms. With its switch on, each of
//! those waits instead, on the writer's own pools only, for the bounds below.
//! The bounds keep the participant's answer inside the participation client's
//! 10 s request timeout: admission at most `ADMISSION`, then the reply at most
//! `VOTE_REPLY` or `COMMENT_REPLY`. Past a bound the writer does what it did
//! before (a hand-back before dispatch; after dispatch the unknown answer),
//! because Node is still there.
//!
//! Waiting holds no connection: a request waits for a permit of the writer's own
//! pool, and no other pool in the process is touched. A process that is stopping
//! still dispatches nothing new (`crate::shutdown`), and every bound here ends
//! inside the stop's drain (`shutdown::DRAIN_BOUND`).
use crate::db;
use anyhow::Result;
use std::time::Duration;

/// The participation client's request timeout (Node's participation pools
/// wait up to six times this, 60 s, for a connection).
pub(crate) const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long admission may take, its wait for a read connection included.
pub(crate) const ADMISSION: Duration = Duration::from_secs(3);
/// How long a dispatched vote's reply waits for the vote (the writer's own
/// wait for a connection is the pool's dispatched bound, five seconds).
pub(crate) const VOTE_REPLY: Duration = Duration::from_secs(4);
/// How long the comment insert waits for a writer connection.
pub(crate) const COMMENT_INSERT_ACQUIRE: Duration = Duration::from_secs(3);
/// How long a dispatched comment's reply waits: above the insert's wait for a
/// connection plus its one-second statement bound, so a comment that never got
/// a connection is still handed back, not answered "unknown".
pub(crate) const COMMENT_REPLY: Duration = Duration::from_millis(4500);

const fn ms(d: Duration) -> u128 {
    d.as_millis()
}
// The participant hears back inside the client's timeout, with a margin.
const _: () = assert!(ms(ADMISSION) + ms(VOTE_REPLY) + 2000 <= ms(CLIENT_TIMEOUT));
const _: () = assert!(ms(ADMISSION) + ms(COMMENT_REPLY) + 2000 <= ms(CLIENT_TIMEOUT));
// A comment that waited its whole bound is reported before the reply gives up.
const _: () = assert!(ms(COMMENT_INSERT_ACQUIRE) + 1000 < ms(COMMENT_REPLY));
// A request in flight when a stop begins ends inside the drain.
const _: () = assert!(ms(ADMISSION) < ms(crate::shutdown::DRAIN_BOUND));
const _: () = assert!(ms(VOTE_REPLY) < ms(crate::shutdown::DRAIN_BOUND));
const _: () = assert!(ms(COMMENT_REPLY) < ms(crate::shutdown::DRAIN_BOUND));

/// A writer's wait switch: unset, empty or `0` is off, `1` is on, anything
/// else is a startup error.
pub(crate) fn switch(name: &str) -> Result<bool> {
    match std::env::var(name).ok().as_deref() {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("{name} must be unset, 0 or 1"),
    }
}

/// An admission pool's limits, waiting: the same pool and statement bound,
/// with a wait for a connection as long as admission itself.
pub(crate) fn admission_reads(limits: db::Limits) -> db::Limits {
    db::Limits {
        acquire_timeout: ADMISSION,
        ..limits
    }
}

/// The comment insert pool's limits, waiting.
pub(crate) fn comment_insert(limits: db::Limits) -> db::Limits {
    db::Limits {
        acquire_timeout: COMMENT_INSERT_ACQUIRE,
        ..limits
    }
}
