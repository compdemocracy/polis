//! Waiting for a connection, as Node's participation pools do, for the vote
//! writer and the comment writer.
//!
//! Without its switch a writer hands a request back to Node (502, marked, before
//! anything is written) when its admission read cannot get a connection within
//! 100 ms or does not finish within 250 ms, and the comment writer also when its
//! insert cannot get a connection within 100 ms. With its switch on, each of
//! those waits instead, on the writer's own pools only, for the bounds below.
//! A member vote charges admission, both permit queues, connection setup
//! and SQL to one clock, from the first HTTP byte at the writer. Only a
//! confirmed pre-commit lock abort can move it to the single wait slot.
//! Admission can still hand back. After dispatch a known abort fails and
//! uncertain I/O gives the existing unknown reply. A stop drains both slots.
//! The comment and first-contact budgets remain independent.
use crate::db;
use anyhow::Result;
use std::time::Duration;

/// The participation client's request timeout (Node's participation pools
/// wait up to six times this, 60 s, for a connection).
pub(crate) const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
/// `proxy_read_timeout` of `location @polis_api_vote_write` in
/// `file-server/nginx/rust-api/postVotes.location.conf.template`.
pub(crate) const NGINX_VOTE_READ_TIMEOUT: Duration = Duration::from_secs(9);
/// `proxy_read_timeout` of `location @polis_api_comment_write` in
/// `file-server/nginx/rust-api/postComments.location.conf.template`.
pub(crate) const NGINX_COMMENT_READ_TIMEOUT: Duration = Duration::from_secs(9);
/// What a request spends outside admission and the reply deadline.
pub(crate) const OUTSIDE_BOUNDS: Duration = Duration::from_secs(1);
/// How long admission may take, its wait for a read connection included.
pub(crate) const ADMISSION: Duration = Duration::from_millis(1500);
/// From ingress to the last decision to commit. Of the remaining 300 ms
/// before nginx, allow 150 for COMMIT or ROLLBACK, 50 to publish the
/// result, and 100 for serialization and delivery to the proxy.
pub(crate) const VOTE_BOUND: Duration =
    NGINX_VOTE_READ_TIMEOUT.saturating_sub(Duration::from_millis(300));
pub(crate) const VOTE_IO: Duration = VOTE_BOUND.saturating_add(Duration::from_millis(150));
pub(crate) const VOTE_REPLY: Duration = VOTE_IO.saturating_add(Duration::from_millis(50));
/// How long the comment insert waits for a writer connection.
pub(crate) const COMMENT_INSERT_ACQUIRE: Duration = Duration::from_secs(1);
/// How long a dispatched comment's reply waits: above the insert's wait for a
/// connection plus its one-second statement bound, so a comment that never got
/// a connection is still handed back, not answered "unknown".
pub(crate) const COMMENT_REPLY: Duration = Duration::from_millis(2500);

const fn ms(d: Duration) -> u128 {
    d.as_millis()
}
// The writer answers before nginx gives up on it, with a margin.
const _: () =
    assert!(ms(ADMISSION) < ms(VOTE_BOUND) && ms(VOTE_REPLY) + 100 <= ms(NGINX_VOTE_READ_TIMEOUT));
const _: () = assert!(
    ms(ADMISSION) + ms(COMMENT_REPLY) + ms(OUTSIDE_BOUNDS) <= ms(NGINX_COMMENT_READ_TIMEOUT)
);
// nginx answers before the participation client gives up.
const _: () = assert!(ms(NGINX_VOTE_READ_TIMEOUT) < ms(CLIENT_TIMEOUT));
const _: () = assert!(ms(NGINX_COMMENT_READ_TIMEOUT) < ms(CLIENT_TIMEOUT));
// A comment that waited its whole bound is reported before the reply gives up.
const _: () = assert!(ms(COMMENT_INSERT_ACQUIRE) + 1000 < ms(COMMENT_REPLY));

/// A dispatched write on a pool with `limits`, at its longest: the wait for a
/// connection, a new connection's setup, and the protocol bound on its
/// statement.
pub(crate) fn dispatched_worst(limits: &db::Limits) -> Duration {
    let bounds = limits.connection_bounds();
    limits.acquire_timeout + bounds.setup + bounds.io
}

/// Whether a stop's drain of `drain` covers a dispatched write on a pool with
/// `limits`.
pub(crate) fn fits_drain(limits: &db::Limits, drain: Duration) -> bool {
    dispatched_worst(limits) <= drain
}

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

#[cfg(test)]
mod tests {
    use super::*;

    /// The `proxy_read_timeout` of `location <name> {` in a template under
    /// file-server/nginx/rust-api, or None when the template does not exist.
    fn read_timeout(template: &str, name: &str) -> Option<Duration> {
        let path = format!(
            "{}/../../file-server/nginx/rust-api/{template}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).ok()?;
        let start = text
            .find(&format!("location {name} {{"))
            .unwrap_or_else(|| panic!("{path} has no location {name}"));
        let block = &text[start..];
        let block = &block[..block.find("\n}").expect("the location block ends")];
        let value = block
            .lines()
            .map(str::trim)
            .find_map(|l| l.strip_prefix("proxy_read_timeout "))
            .unwrap_or_else(|| panic!("location {name} in {path} has no proxy_read_timeout"))
            .trim_end_matches(';');
        Some(if let Some(n) = value.strip_suffix("ms") {
            Duration::from_millis(n.parse().unwrap())
        } else if let Some(n) = value.strip_suffix('s') {
            Duration::from_secs(n.parse().unwrap())
        } else {
            panic!("proxy_read_timeout {value}: not in ms or s")
        })
    }

    #[test]
    fn the_vote_bounds_are_checked_against_the_vote_locations_read_timeout() {
        let template = read_timeout("postVotes.location.conf.template", "@polis_api_vote_write")
            .expect("the vote writer's location template exists");
        assert_eq!(template, NGINX_VOTE_READ_TIMEOUT);
        assert!(VOTE_REPLY + Duration::from_millis(100) <= template);
    }

    #[test]
    fn the_comment_bounds_are_checked_against_the_comment_locations_read_timeout() {
        // The comment writer's location is not on this branch yet; once it is,
        // its timeout is held to the same rule.
        if let Some(template) = read_timeout(
            "postComments.location.conf.template",
            "@polis_api_comment_write",
        ) {
            assert_eq!(template, NGINX_COMMENT_READ_TIMEOUT);
            assert!(ADMISSION + COMMENT_REPLY + OUTSIDE_BOUNDS <= template);
        }
    }

    #[test]
    fn a_drain_covers_a_dispatched_write_only_at_its_longest() {
        let limits = comment_insert(db::Limits {
            size: 1,
            acquire_timeout: Duration::from_millis(100),
            statement_timeout: Duration::from_secs(1),
            max_lifetime: Duration::from_secs(60),
        });
        // 1 s for a connection, 5 s to set one up, 5 s protocol bound.
        assert_eq!(dispatched_worst(&limits), Duration::from_secs(11));
        assert!(!fits_drain(&limits, Duration::from_secs(5)));
        assert!(fits_drain(&limits, Duration::from_millis(14_500)));
    }
}
