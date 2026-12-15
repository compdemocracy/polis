//! Every writer path answers before nginx gives up on it.
//!
//! nginx sends a vote to the vote writer from `location @polis_api_vote_write`
//! and a comment to the comment writer from `location @polis_api_comment_write`
//! (`file-server/nginx/rust-api/postVotes.location.conf.template` and
//! `postComments.location.conf.template`). Once polis-api has received the
//! request, a reply that has not begun within that location's
//! `proxy_read_timeout` is nginx's own 504: nginx does not give the request to
//! Node (it may have been stored), and the participant loses the answer. For a
//! first vote or a first comment that answer carries the new participant's
//! token, so a 504 for a stored first contact makes the next action create a
//! second participant.
//!
//! So each path's worst case, from the moment polis-api has the request to the
//! moment it answers, is computed here from the constants the writers use and
//! checked against the timeout read from the template nginx renders; and that
//! timeout is checked to end before the participation client's own. A branch
//! that adds a path (a switch, a writer) adds its row to `paths`.
use std::time::Duration;

/// The participation client's request timeout.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(10);
/// nginx answers at least this long before the client gives up: the client's
/// clock also covers sending the body and the network both ways.
const CLIENT_MARGIN: Duration = Duration::from_secs(1);
/// What a request spends outside the writers' own bounds: verifying the token,
/// parsing, scheduling the task, signing a new token, writing the answer.
const OUTSIDE_BOUNDS: Duration = Duration::from_secs(1);

/// The `proxy_read_timeout` of `location <name> {` in a template under
/// file-server/nginx/rust-api.
fn read_timeout(template: &str, name: &str) -> Duration {
    let path = format!(
        "{}/../../file-server/nginx/rust-api/{template}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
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
    if let Some(n) = value.strip_suffix("ms") {
        Duration::from_millis(n.parse().unwrap())
    } else if let Some(n) = value.strip_suffix('s') {
        Duration::from_secs(n.parse().unwrap())
    } else {
        panic!("proxy_read_timeout {value}: not in ms or s")
    }
}

const VOTE: (&str, &str) = ("postVotes.location.conf.template", "@polis_api_vote_write");
const COMMENT: (&str, &str) = (
    "postComments.location.conf.template",
    "@polis_api_comment_write",
);

/// Each writer path on this branch: its name, its location, and its worst case.
fn paths() -> Vec<(&'static str, (&'static str, &'static str), Duration)> {
    use crate::{post_comments, post_votes, post_votes::wait as writer_wait};
    // A first contact's COMMIT, once the worker has claimed it, is waited for
    // whatever it takes. Every statement sent after the claim is counted here,
    // and there is one: the claim is `admit_then_claimed`'s last hook, run after
    // the transaction id is read, so only COMMIT follows it (pinned in
    // polis-auth's `admission_then` tests). The COMMIT is bounded by the
    // connection's protocol bound (a client-side socket timeout, so it holds
    // for a server that freezes as well as one that is slow); then the second
    // look after a lost acknowledgement. The claim itself happens before the
    // request's wait ends or not at all: the request's abandonment and the
    // claim are decided under one lock.
    //
    // A server that freezes after receiving COMMIT and later recovers may
    // still make it durable after polis-api has answered. polis-api has then
    // answered inside this bound either way (a 200 when the second look sees
    // it committed; Node's 500 for a failed write when it cannot tell, never a
    // hand-back, since the write had begun), so nginx's own 504 does not happen
    // on this path. The second look asks until the end of this same bound
    // (`post_votes::look_until`).
    let claimed_commit =
        post_votes::first_contact_limits().connection_bounds().io + post_votes::SECOND_LOOK_BOUND;
    vec![
        (
            "a member's vote",
            VOTE,
            // A confirmed lock abort extends even the ordinary dispatch.
            writer_wait::VOTE_REPLY + Duration::from_millis(100),
        ),
        (
            "a first vote (POLIS_API_POST_VOTES_FIRST_CONTACT), claimed at the end of its wait",
            VOTE,
            post_votes::ADMISSION_DEADLINE
                + post_votes::FIRST_CONTACT_WAIT
                + claimed_commit
                + OUTSIDE_BOUNDS,
        ),
        (
            "a member's comment",
            COMMENT,
            post_comments::ADMISSION_DEADLINE + post_comments::DISPATCH_DEADLINE + OUTSIDE_BOUNDS,
        ),
        (
            "a member's vote with POLIS_API_POST_VOTES_WAIT",
            VOTE,
            // Includes admission, parsing and verification from ingress.
            writer_wait::VOTE_REPLY + Duration::from_millis(100),
        ),
        (
            "a first vote with POLIS_API_POST_VOTES_WAIT, admission at its longest, claimed at the end of its wait",
            VOTE,
            first_vote_wait_after(writer_wait::ADMISSION) + claimed_commit + OUTSIDE_BOUNDS,
        ),
        (
            "a member's comment with POLIS_API_POST_COMMENTS_WAIT",
            COMMENT,
            writer_wait::ADMISSION + writer_wait::COMMENT_REPLY + OUTSIDE_BOUNDS,
        ),
        (
            "a first comment (POLIS_API_POST_COMMENTS_FIRST_CONTACT), claimed at the end of its wait",
            COMMENT,
            post_comments::ADMISSION_DEADLINE
                + post_votes::FIRST_CONTACT_WAIT
                + claimed_commit
                + OUTSIDE_BOUNDS,
        ),
        (
            "a first comment with POLIS_API_POST_COMMENTS_WAIT, admission at its longest, claimed at the end of its wait",
            COMMENT,
            writer_wait::ADMISSION
                + post_comments::first_contact_wait_after(
                    post_votes::FIRST_CONTACT_WAIT,
                    writer_wait::ADMISSION,
                )
                + claimed_commit
                + OUTSIDE_BOUNDS,
        ),
    ]
}

/// From the start of a first vote's admission to the end of its wait, when
/// admission took `admission`: read from the writer's own anchoring
/// (`post_votes::first_contact_wait_until`), not restated here.
fn first_vote_wait_after(admission: Duration) -> Duration {
    let started = tokio::time::Instant::now();
    crate::post_votes::first_contact_wait_until(started, started + admission) - started
}

#[test]
fn a_first_votes_wait_is_anchored_to_admission() {
    use crate::post_votes::{ADMISSION_DEADLINE, FIRST_CONTACT_WAIT};
    // Inside the ordinary admission bound the wait is the whole wait, from
    // the moment admission ends.
    for admission in [
        Duration::ZERO,
        Duration::from_millis(100),
        ADMISSION_DEADLINE,
    ] {
        assert_eq!(
            first_vote_wait_after(admission),
            admission + FIRST_CONTACT_WAIT,
            "admission {admission:?}"
        );
    }
    // A slower admission (the wait switch's) shortens it by as much: the
    // first vote's worst case is the same with the switch on or off.
    for admission in [
        Duration::from_millis(300),
        Duration::from_secs(1),
        crate::post_votes::wait::ADMISSION,
    ] {
        assert_eq!(
            first_vote_wait_after(admission),
            ADMISSION_DEADLINE + FIRST_CONTACT_WAIT,
            "admission {admission:?}"
        );
    }
}

#[test]
fn a_first_comments_wait_is_anchored_to_admission() {
    use crate::post_comments::{ADMISSION_DEADLINE, first_contact_wait_after};
    use crate::post_votes::FIRST_CONTACT_WAIT;
    // Inside the ordinary admission bound the wait is the whole wait.
    for admission in [
        Duration::ZERO,
        Duration::from_millis(100),
        ADMISSION_DEADLINE,
    ] {
        assert_eq!(
            first_contact_wait_after(FIRST_CONTACT_WAIT, admission),
            FIRST_CONTACT_WAIT,
            "admission {admission:?}"
        );
    }
    // A slower admission (the wait switch's) shortens it by as much: the
    // first comment's worst case is the same with the switch on or off.
    for admission in [
        Duration::from_millis(300),
        Duration::from_secs(1),
        crate::post_votes::wait::ADMISSION,
    ] {
        assert_eq!(
            admission + first_contact_wait_after(FIRST_CONTACT_WAIT, admission),
            ADMISSION_DEADLINE + FIRST_CONTACT_WAIT,
            "admission {admission:?}"
        );
    }
}

#[test]
fn every_writer_path_answers_inside_its_locations_read_timeout() {
    let mut over = Vec::new();
    for (name, (template, location), worst) in paths() {
        let timeout = read_timeout(template, location);
        assert!(
            timeout + CLIENT_MARGIN <= CLIENT_TIMEOUT,
            "{location} in {template}: {timeout:?} leaves the client less than {CLIENT_MARGIN:?}"
        );
        if worst > timeout {
            over.push(format!("{name}: {worst:?} > {location} {timeout:?}"));
        }
    }
    assert!(over.is_empty(), "past nginx's read timeout: {over:#?}");
}

#[test]
fn the_first_comment_waits_as_a_first_vote_does() {
    // The comment writer's first contact writes on a pool built with the vote
    // writer's first-contact limits, and waits the vote writer's
    // FIRST_CONTACT_WAIT, so the first vote's claimed COMMIT is the first
    // comment's too. A change to either is a new row above.
    let source = include_str!("post_comments.rs");
    assert!(source.contains("post_votes::first_contact_limits(),"));
    assert!(source.contains("let wait = post_votes::FIRST_CONTACT_WAIT;"));
    // Every statement after the comment's claim is counted in its row, as the
    // vote's: one, the COMMIT. The claim is `admit_then_claimed`'s last hook
    // (after the transaction id is read), and the hook itself sends nothing
    // from the claim to its end.
    assert!(source.contains("join::admit_then_claimed("));
    assert!(!source.contains("join::admit_then("));
    let claim = source
        .find("if !claim.commit()")
        .expect("the comment's first contact claims its COMMIT");
    let hook = &source[claim..];
    let hook = &hook[..hook.find("Ok(())").expect("the claim hook ends")];
    for statement in ["tx.", ".query", ".execute", ".batch_execute", ".prepare"] {
        assert!(
            !hook.contains(statement),
            "a statement after the comment's claim: {statement}"
        );
    }
}

#[test]
fn the_first_contact_worst_case_is_what_the_writer_waits_for() {
    // The protocol bound the claimed COMMIT waits for is the pool's, not the
    // connection's silence bound: a server that is slow but alive keeps
    // acknowledging the connection, so only the protocol bound ends the wait.
    assert_eq!(
        crate::post_votes::first_contact_limits()
            .connection_bounds()
            .io,
        Duration::from_secs(5)
    );
}
