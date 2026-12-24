//! The moderation state against the Python poller.
//!
//! - `tests/fixtures/math-moderation/poller-moderation.json` (its PROVENANCE.txt says
//!   what made it): the unchanged Python functions, `poll_moderation` over the rows
//!   of each update and `update_moderation` on the result, then the recompute, as
//!   the service runs them, on the public vw comments export and on generated
//!   sequences. Every set exact, every flag and timestamp exact.
//! - `tests/fixtures/recorded/vw-moderation.json` (a copy of polis-pca-kmeans'): the moderated-out
//!   list each of its five updates was given and the set the engine then held.
//! - The public vw conversation's stored document, against its comments export.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::test_fixtures::text;
use serde_json::Value;

const RECORDING: &str = "math-moderation/poller-moderation.json";
const VW_MODERATION: &str = "recorded/vw-moderation.json";
const VW_DOCUMENT: &str = "real-data/r6vbnhffkxbd7ifmfbdrd_math_blob.json";
const VW_COMMENTS: &str = "real-data/2025-11-11-1704-r6vbnhffkxbd7ifmfbdrd-comments.csv";

fn tids(v: &Value) -> BTreeSet<Tid> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|t| Tid(i32::try_from(t.as_i64().unwrap()).unwrap()))
        .collect()
}

fn set(t: &[i32]) -> BTreeSet<Tid> {
    t.iter().map(|&x| Tid(x)).collect()
}

fn row(tid: i32, moderation: i32, is_meta: bool, modified: i64) -> CommentRow {
    CommentRow {
        tid: Tid(tid),
        moderation,
        is_meta,
        modified: Some(modified),
    }
}

fn rows(v: &Value) -> Vec<CommentRow> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| CommentRow {
            tid: Tid(i32::try_from(r["tid"].as_i64().unwrap()).unwrap()),
            moderation: i32::try_from(r["mod"].as_i64().unwrap()).unwrap(),
            is_meta: r["is_meta"].as_bool().unwrap(),
            modified: r["modified"].as_i64(),
        })
        .collect()
}

fn state(v: &Value) -> ModerationState {
    ModerationState {
        mod_out: tids(&v["mod_out"]),
        mod_in: tids(&v["mod_in"]),
        meta: tids(&v["meta"]),
        applied: v["applied"].as_bool().unwrap(),
        last_mod_timestamp: v["last_mod_timestamp"].as_i64(),
    }
}

fn polled(v: &Value) -> Polled {
    Polled {
        mod_out: tids(&v["mod_out_tids"]),
        mod_in: tids(&v["mod_in_tids"]),
        meta: tids(&v["meta_tids"]),
    }
}

fn recording() -> Value {
    serde_json::from_str(&text(RECORDING)).unwrap()
}

fn scenarios(doc: &Value) -> &Vec<Value> {
    doc["scenarios"].as_array().unwrap()
}

fn scenario<'a>(doc: &'a Value, name: &str) -> &'a Value {
    scenarios(doc)
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no scenario {name}"))
}

#[test]
fn every_recorded_update_equals_python_poll_and_state() {
    let doc = recording();
    let mut updates = 0;
    for s in scenarios(&doc) {
        let name = s["name"].as_str().unwrap();
        for (i, u) in s["updates"].as_array().unwrap().iter().enumerate() {
            let rows = rows(&u["rows"]);
            let previous = state(&u["previous"]);
            assert_eq!(
                poll(&rows, Cutoff::Every),
                polled(&u["poll"]),
                "{name} update {}",
                i + 1
            );
            assert_eq!(
                moderation_state(&rows, Cutoff::Every, &previous),
                state(&u["state"]),
                "{name} update {}",
                i + 1
            );
            updates += 1;
        }
    }
    assert_eq!(updates, 18);
}

/// The chain as the service runs it: each update's state, with the
/// recompute's last moderation timestamp, is the next update's previous. The
/// recompute touches nothing else this state holds.
#[test]
fn the_chain_carries_each_state_to_the_next_update() {
    let doc = recording();
    for s in scenarios(&doc) {
        let name = s["name"].as_str().unwrap();
        let updates = s["updates"].as_array().unwrap();
        let mut carried = state(&s["previous"]);
        for (i, u) in updates.iter().enumerate() {
            assert_eq!(carried, state(&u["previous"]), "{name} update {}", i + 1);
            carried = moderation_state(&rows(&u["rows"]), Cutoff::Every, &carried);
            carried.last_mod_timestamp = u["after_recompute_last_mod_timestamp"].as_i64();
        }
    }
}

/// A recompute with votes sets the timestamp to none (Python's
/// conversation.py, recompute); with no votes it returns before that and the
/// timestamp is kept. So the documents the poller writes for a conversation
/// with votes carry none.
#[test]
fn the_timestamp_is_kept_by_the_update_and_cleared_by_a_recompute_with_votes() {
    let doc = recording();
    let voted = scenario(&doc, "restored-with-votes");
    let first = &voted["updates"][0];
    assert_eq!(
        state(&first["previous"]).last_mod_timestamp,
        Some(1_700_000_000_789)
    );
    assert_eq!(
        state(&first["state"]).last_mod_timestamp,
        Some(1_700_000_000_789)
    );
    assert!(first["after_recompute_last_mod_timestamp"].is_null());
    let unvoted = scenario(&doc, "restored");
    for u in unvoted["updates"].as_array().unwrap() {
        assert_eq!(
            u["after_recompute_last_mod_timestamp"].as_i64(),
            Some(1_700_000_000_123)
        );
    }
}

/// Python's from_dict: applied when any restored set is not empty.
#[test]
fn a_restored_state_is_applied_only_when_a_set_is_not_empty() {
    let doc = recording();
    for name in ["restored", "restored-with-votes", "restored-empty"] {
        let previous = state(&scenario(&doc, name)["previous"]);
        let restored = ModerationState::restored(
            previous.mod_out.clone(),
            previous.mod_in.clone(),
            previous.meta.clone(),
            previous.last_mod_timestamp,
        );
        assert_eq!(restored, previous, "{name}");
    }
    assert!(!state(&scenario(&doc, "restored-empty")["previous"]).applied);
}

/// With the cutoff at the latest `modified` of an update's rows, comments
/// written after it (new ones, moderated out, in and meta) are left out and
/// the state is Python's.
#[test]
fn a_cutoff_leaves_out_rows_modified_after_it() {
    let doc = recording();
    for s in scenarios(&doc) {
        for u in s["updates"].as_array().unwrap() {
            let mut rows = rows(&u["rows"]);
            let Some(t) = rows.iter().filter_map(|r| r.modified).max() else {
                continue;
            };
            let after = t + 1;
            rows.extend([
                row(100_000, MODERATED_OUT, false, after),
                row(100_001, MODERATED_IN, true, after),
                row(100_002, 0, true, after),
            ]);
            let previous = state(&u["previous"]);
            assert_eq!(
                moderation_state(&rows, Cutoff::AtOrBefore(t), &previous),
                state(&u["state"])
            );
            assert_ne!(
                moderation_state(&rows, Cutoff::Every, &previous),
                state(&u["state"])
            );
        }
    }
}

#[test]
fn the_order_of_the_rows_does_not_matter() {
    let doc = recording();
    for s in scenarios(&doc) {
        for u in s["updates"].as_array().unwrap() {
            let mut rows = rows(&u["rows"]);
            rows.reverse();
            assert_eq!(
                moderation_state(&rows, Cutoff::Every, &state(&u["previous"])),
                state(&u["state"])
            );
        }
    }
}

/// The recording's own vw sequence gives the moderated-out sets the earlier
/// vw moderation recording held: [], [5, 19], [19], [19], [19].
#[test]
fn the_vw_sequence_holds_the_sets_of_the_vw_moderation_recording() {
    let earlier: Value = serde_json::from_str(&text(VW_MODERATION)).unwrap();
    let held: Vec<BTreeSet<Tid>> = earlier["ticks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| tids(&t["mod_out_effective"]))
        .collect();
    let doc = recording();
    let ours: Vec<BTreeSet<Tid>> = scenario(&doc, "vw-sequence")["updates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| state(&u["state"]).mod_out)
        .collect();
    assert_eq!(ours, held);
}

/// The earlier vw moderation recording: each update was given the poll's
/// moderated-out list; rows that poll to that list, chained from a new
/// conversation, give the set the engine held at each of its five updates.
#[test]
fn the_vw_moderation_recording_given_rows_that_poll_to_its_lists() {
    let earlier: Value = serde_json::from_str(&text(VW_MODERATION)).unwrap();
    let mut carried = ModerationState::default();
    for (i, tick) in earlier["ticks"].as_array().unwrap().iter().enumerate() {
        let given = tids(&tick["moderation_given"]);
        let rows: Vec<CommentRow> = given
            .iter()
            .map(|t| row(t.0, MODERATED_OUT, false, 1))
            .collect();
        assert_eq!(poll(&rows, Cutoff::Every).mod_out, given);
        carried = moderation_state(&rows, Cutoff::Every, &carried);
        assert_eq!(
            carried.mod_out,
            tids(&tick["mod_out_effective"]),
            "update {}",
            i + 1
        );
    }
}

/// The public vw conversation's stored document against its comments
/// export: every comment moderated in, none out, none meta. Which engine wrote
/// that document is not recorded; with no meta and no moderated-out comment
/// every engine's rule gives these sets.
#[test]
fn the_vw_comments_export_gives_the_stored_documents_sets() {
    let comments = text(VW_COMMENTS);
    let mut lines = comments.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (id, moderated, time) = (at("comment-id"), at("moderated"), at("timestamp"));
    // The three columns come before the comment's text, which may hold commas.
    let mut rows: Vec<CommentRow> = lines
        .map(|line| {
            let cells: Vec<&str> = line.splitn(header.len(), ',').collect();
            row(
                cells[id].parse().unwrap(),
                cells[moderated].parse().unwrap(),
                false,
                cells[time].parse::<i64>().unwrap() * 1000,
            )
        })
        .collect();
    assert_eq!(rows.len(), 125);
    rows.sort_by_key(|r| r.tid);
    let document: Value = serde_json::from_str(&text(VW_DOCUMENT)).unwrap();
    let ours = moderation_state(&rows, Cutoff::Every, &ModerationState::default());
    assert_eq!(ours.mod_in, tids(&document["mod-in"]));
    assert_eq!(ours.mod_out, tids(&document["mod-out"]));
    assert_eq!(ours.meta, tids(&document["meta-tids"]));
    let doc = recording();
    let update = &scenario(&doc, "vw-export")["updates"][0];
    assert_eq!(rows, self::rows(&update["rows"]));
    assert_eq!(ours, state(&update["state"]));
}

// Python's behaviours that look unintended, each reproduced on the smallest
// input that shows it.

/// Python's behaviour (the live poller): a meta comment is not moderated out,
/// so its votes stay in the PCA matrix. In the recording, only the
/// moderated-out comments' columns are zeroed; the meta comments 3 and 5 keep
/// their votes.
#[test]
fn python_keeps_a_meta_comment_in_the_matrix() {
    let s = moderation_state(
        &[row(0, 0, true, 1)],
        Cutoff::Every,
        &ModerationState::default(),
    );
    assert_eq!(s.meta, set(&[0]));
    assert!(s.mod_out.is_empty());
    let doc = recording();
    for u in scenario(&doc, "restored-with-votes")["updates"]
        .as_array()
        .unwrap()
    {
        assert_eq!(tids(&u["zeroed"]), state(&u["state"]).mod_out);
    }
    let first = &scenario(&doc, "restored-with-votes")["updates"][0];
    assert_eq!(state(&first["state"]).meta, set(&[3, 4, 5]));
    assert_eq!(tids(&first["zeroed"]), set(&[1, 4]));
}

/// Python's behaviour (the kept set): the last moderated-out comment
/// moderated back in stays moderated out, and its column stays zeroed.
#[test]
fn python_keeps_the_last_moderated_out_comment_out_after_it_is_moderated_back_in() {
    let previous = moderation_state(
        &[row(0, MODERATED_OUT, false, 1)],
        Cutoff::Every,
        &ModerationState::default(),
    );
    let back_in = moderation_state(&[row(0, MODERATED_IN, false, 2)], Cutoff::Every, &previous);
    assert_eq!(back_in.mod_out, set(&[0]));
    assert_eq!(back_in.mod_in, set(&[0]));
    // One of two moderated back in: the poll is not empty, so it replaces.
    let two = moderation_state(
        &[
            row(0, MODERATED_OUT, false, 1),
            row(1, MODERATED_OUT, false, 1),
        ],
        Cutoff::Every,
        &ModerationState::default(),
    );
    let one_back = moderation_state(
        &[row(0, 0, false, 2), row(1, MODERATED_OUT, false, 1)],
        Cutoff::Every,
        &two,
    );
    assert_eq!(one_back.mod_out, set(&[1]));
    let doc = recording();
    let voted = &scenario(&doc, "restored-with-votes")["updates"][1];
    assert!(polled(&voted["poll"]).mod_out.is_empty());
    assert_eq!(tids(&voted["zeroed"]), set(&[1, 4]));
}

/// Python's behaviour (the kept set, for meta and moderated in): the last
/// meta comment unmarked stays meta, and the last moderated-in comment
/// moderated back to 0 stays moderated in.
#[test]
fn python_keeps_the_last_meta_and_the_last_moderated_in_comment() {
    let previous = moderation_state(
        &[row(0, MODERATED_IN, true, 1)],
        Cutoff::Every,
        &ModerationState::default(),
    );
    let cleared = moderation_state(&[row(0, 0, false, 2)], Cutoff::Every, &previous);
    assert_eq!(cleared.meta, set(&[0]));
    assert_eq!(cleared.mod_in, set(&[0]));
    let doc = recording();
    let vw = &scenario(&doc, "vw-sequence")["updates"][2];
    assert!(polled(&vw["poll"]).meta.is_empty());
    assert_eq!(state(&vw["state"]).meta, set(&[7]));
}

/// Python's behaviour (strict moderation is not read): an unmoderated comment
/// is not moderated out, whether or not the conversation is strict, so in a
/// strict conversation its votes are counted though participants never see
/// it. The function takes no strict flag.
#[test]
fn python_counts_an_unmoderated_comment_of_a_strict_conversation() {
    let s = moderation_state(
        &[row(0, 0, false, 1)],
        Cutoff::Every,
        &ModerationState::default(),
    );
    assert!(s.mod_out.is_empty() && s.mod_in.is_empty());
}

#[test]
fn a_mod_other_than_minus_one_and_one_is_neither_out_nor_in() {
    let p = poll(
        &[
            row(0, 2, false, 1),
            row(1, 0, false, 1),
            row(2, -2, false, 1),
        ],
        Cutoff::Every,
    );
    assert_eq!(p, Polled::default());
}

/// A meta comment moderated out is in both sets.
#[test]
fn a_meta_comment_moderated_out_is_meta_and_moderated_out() {
    let p = poll(&[row(0, MODERATED_OUT, true, 1)], Cutoff::Every);
    assert_eq!(p.mod_out, set(&[0]));
    assert_eq!(p.meta, set(&[0]));
}

#[test]
fn an_empty_poll_applies_and_keeps_everything_else() {
    let previous = ModerationState::restored(set(&[1]), set(&[2]), set(&[3]), Some(42));
    let s = moderation_state(&[], Cutoff::Every, &previous);
    assert_eq!(s, previous);
    let s = moderation_state(&[], Cutoff::Every, &ModerationState::default());
    assert_eq!(
        s,
        ModerationState {
            applied: true,
            ..ModerationState::default()
        }
    );
}

/// The cutoff, not Python's: a comment moderated again after T is left out
/// whole (its row holds only its newest state), so a comment moderated out
/// before T and moderated in after it is in neither polled list.
#[test]
fn a_comment_moderated_again_after_the_cutoff_is_left_out() {
    let rows = [row(0, MODERATED_IN, false, 20)];
    assert_eq!(poll(&rows, Cutoff::AtOrBefore(10)), Polled::default());
    assert_eq!(poll(&rows, Cutoff::AtOrBefore(20)).mod_in, set(&[0]));
}

#[test]
fn a_row_with_no_modified_is_read_under_any_cutoff() {
    let rows = [CommentRow {
        tid: Tid(0),
        moderation: MODERATED_OUT,
        is_meta: false,
        modified: None,
    }];
    assert_eq!(poll(&rows, Cutoff::AtOrBefore(i64::MIN)).mod_out, set(&[0]));
}
