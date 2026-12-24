//! The capture from the atoms against the unchanged Python engine, and
//! generated cases for the inputs the Python poller reads in its own way.
//!
//! The recordings are the document recordings of the document writer
//! (`tests/fixtures/document/`, its PROVENANCE.txt): the Python
//! poller's update run on public fixtures (the vw and biodiversity exports of
//! `delphi/real_data`) and on the generated conversations of
//! `tests/fixtures/degenerate`, the whole stored document kept per
//! update, with the moderation poll each update was given. They are read, never
//! changed. Each recording's votes are the export it names (checked by its
//! SHA-256), cut where it was cut, in the order its recorder handed them over
//! (time order, stable). Python's poll is given as lists; the comment rows here
//! are made to say the same thing (every comment of the conversation, mod and
//! is_meta as the poll lists them, all stamped at a polled update, untouched at
//! an update that polled nothing), and the capture polls them itself.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention, VoteChoice};
use polis_pca_kmeans::{Pid, Tid};
use serde_json::Value;

use super::*;
use crate::moderation::{MODERATED_IN, MODERATED_OUT};
use crate::test_fixtures::{sha256_hex, text};

/// The recordings and the export each was made from, as PROVENANCE.txt lists
/// them (set-orders.json carries no update and is not read).
const RECORDINGS: [(&str, &str); 12] = [
    ("vw-10", VW),
    ("vw-moderation-5", VW),
    ("biodiversity-6", BIODIVERSITY),
    ("battery-vw-single-cut", VW),
    ("battery-vw-every-vote-56", VW),
    ("zero-votes", "degenerate/zero-votes.csv"),
    ("zero-votes-comments-moderated", "degenerate/zero-votes.csv"),
    (
        "zero-then-two-base-clusters",
        "degenerate/two-base-clusters.csv",
    ),
    ("one-participant", "degenerate/one-participant.csv"),
    ("one-comment", "degenerate/one-comment.csv"),
    ("one-base-cluster", "degenerate/one-base-cluster.csv"),
    ("two-base-clusters", "degenerate/two-base-clusters.csv"),
];
/// The public vw and biodiversity exports, as copied into this crate
/// (tests/fixtures/vw/votes.csv and tests/fixtures/real-data/).
const VW: &str = "vw/votes.csv";
const BIODIVERSITY: &str = "real-data/2025-11-11-1704-r4tykwac8thvzv35jrn53-votes.csv";
const RECORDED: &str = "document";

/// A fixture under tests/fixtures/, read at run time.
fn read(relative: &str) -> String {
    text(relative)
}

/// An export's rows as stored vote rows, in time order (stable, as the
/// recorder sorts them). Public exports are agree = +1: the export's choice is
/// decoded with the export's declared agree value and stored through
/// `StorageConvention::CURRENT`, so no sign is converted by arithmetic.
fn export_rows(csv: &str) -> Vec<VoteRow> {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap().split(',').collect();
    let at = |name: &str| header.iter().position(|h| *h == name).unwrap();
    let (time, pid, tid, cell) = (
        at("timestamp"),
        at("voter-id"),
        at("comment-id"),
        at("vote"),
    );
    let mut rows: Vec<VoteRow> = lines
        .filter(|l| !l.is_empty())
        .map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            assert_eq!(cells.len(), header.len(), "a row with a comma inside");
            let choice = export.decode(Some(cells[cell].parse().unwrap())).unwrap();
            VoteRow {
                pid: Pid(cells[pid].parse().unwrap()),
                tid: Tid(cells[tid].parse().unwrap()),
                stored: Some(StorageConvention::CURRENT.encode(choice)),
                created: Some(cells[time].parse::<i64>().unwrap() * 1000),
            }
        })
        .collect();
    rows.sort_by_key(|r| r.created);
    rows
}

/// A recorded value: an object is {"o": [[key, value], ...]}, a float
/// {"f": its bits in hex}.
#[derive(Debug, PartialEq)]
enum Rec {
    Null,
    Int(i64),
    Float(f64),
    Other(String),
    Arr(Vec<Rec>),
    Obj(Vec<(String, Rec)>),
}

fn rec(v: &Value) -> Rec {
    match v {
        Value::Null => Rec::Null,
        Value::Number(n) => match n.as_i64() {
            Some(i) => Rec::Int(i),
            None => panic!("a recorded number that is not an integer: {n}"),
        },
        Value::Array(items) => Rec::Arr(items.iter().map(rec).collect()),
        Value::Object(o) if o.len() == 1 && o.contains_key("o") => Rec::Obj(
            o["o"]
                .as_array()
                .unwrap()
                .iter()
                .map(|pair| {
                    let pair = pair.as_array().unwrap();
                    assert_eq!(pair.len(), 2);
                    (pair[0].as_str().unwrap().to_owned(), rec(&pair[1]))
                })
                .collect(),
        ),
        Value::Object(o) if o.len() == 1 && o.contains_key("f") => Rec::Float(f64::from_bits(
            u64::from_str_radix(o["f"].as_str().unwrap(), 16).unwrap(),
        )),
        other => Rec::Other(other.to_string()),
    }
}

/// What the capture says of one field, in the document's terms.
#[derive(Debug)]
enum Said {
    Int(i64),
    Null,
    Set(BTreeSet<Tid>),
    List(Vec<Tid>),
}

fn said(fields: &DocumentFields) -> Vec<(&'static str, Said)> {
    let set = |s: &Option<BTreeSet<Tid>>| s.clone().map_or(Said::Null, Said::Set);
    vec![
        ("lastVoteTimestamp", Said::Int(fields.last_vote_timestamp)),
        ("mod-out", set(&fields.mod_out)),
        ("mod-in", set(&fields.mod_in)),
        ("meta-tids", Said::Set(fields.meta_tids.clone())),
        ("tids", Said::List(fields.tids.clone())),
        (
            "lastModTimestamp",
            fields.last_mod_timestamp.map_or(Said::Null, Said::Int),
        ),
    ]
}

/// A recorded integer id list: every element an integer, refused otherwise
/// (a float is refused, finite or not, before anything is compared).
fn ids(name: &str, items: &[Rec]) -> Result<Vec<Tid>, String> {
    items
        .iter()
        .map(|item| match item {
            Rec::Int(i) => i32::try_from(*i)
                .map(Tid)
                .map_err(|_| format!("{name}: {i} is not a comment id")),
            Rec::Float(f) if !f.is_finite() => Err(format!("{name}: a non-finite number {f}")),
            Rec::Other(text) => Err(format!("{name}: not an integer id: {text}")),
            other => Err(format!("{name}: not an integer id: {other:?}")),
        })
        .collect()
}

/// The differences between the capture's field and the recorded one; empty
/// when equal. Lengths and members both ways before values; an integer is
/// never equal to a float.
fn differences(name: &str, ours: &Said, theirs: &Rec) -> Vec<String> {
    match (ours, theirs) {
        (_, Rec::Float(f)) if !f.is_finite() => vec![format!("{name}: a non-finite number {f}")],
        (Said::Int(a), Rec::Int(b)) if a == b => vec![],
        (Said::Null, Rec::Null) => vec![],
        (Said::Set(set), Rec::Arr(items)) => {
            let listed = match ids(name, items) {
                Ok(listed) => listed,
                Err(e) => return vec![e],
            };
            let theirs: BTreeSet<Tid> = listed.iter().copied().collect();
            let mut out = vec![];
            if theirs.len() != listed.len() {
                out.push(format!("{name}: Python lists a comment twice: {listed:?}"));
            }
            if listed.len() != set.len() {
                out.push(format!(
                    "{name}: {} listed, {} captured",
                    listed.len(),
                    set.len()
                ));
            }
            let only_ours: Vec<_> = set.difference(&theirs).collect();
            let only_theirs: Vec<_> = theirs.difference(set).collect();
            if !only_ours.is_empty() || !only_theirs.is_empty() {
                out.push(format!(
                    "{name}: captured only {only_ours:?}, recorded only {only_theirs:?}"
                ));
            }
            out
        }
        (Said::List(list), Rec::Arr(items)) => {
            let listed = match ids(name, items) {
                Ok(listed) => listed,
                Err(e) => return vec![e],
            };
            if listed.len() != list.len() {
                return vec![format!(
                    "{name}: {} recorded, {} captured",
                    listed.len(),
                    list.len()
                )];
            }
            match listed.iter().zip(list).position(|(a, b)| a != b) {
                None => vec![],
                Some(i) => vec![format!(
                    "{name}[{i}]: recorded {:?}, captured {:?}",
                    listed[i], list[i]
                )],
            }
        }
        (ours, theirs) => vec![format!("{name}: captured {ours:?}, recorded {theirs:?}")],
    }
}

/// The comment rows of a conversation whose current moderation is `poll`'s
/// lists, every row stamped `stamp`: each comment of `universe` and of the lists.
fn rows_saying(poll: &Value, universe: &BTreeSet<Tid>, stamp: i64) -> Vec<CommentRow> {
    let list = |key: &str| -> BTreeSet<Tid> {
        poll[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| Tid(i32::try_from(t.as_i64().unwrap()).unwrap()))
            .collect()
    };
    let (out, inn, meta) = (list("mod_out_tids"), list("mod_in_tids"), list("meta_tids"));
    assert!(out.is_disjoint(&inn), "a comment both in and out");
    assert!(
        poll["mod_out_ptpts"].as_array().is_some_and(Vec::is_empty),
        "the poll names participants"
    );
    let every: BTreeSet<Tid> = universe
        .iter()
        .chain(&out)
        .chain(&inn)
        .chain(&meta)
        .copied()
        .collect();
    every
        .into_iter()
        .map(|tid| CommentRow {
            tid,
            moderation: if out.contains(&tid) {
                MODERATED_OUT
            } else if inn.contains(&tid) {
                MODERATED_IN
            } else {
                0
            },
            is_meta: meta.contains(&tid),
            modified: Some(stamp),
        })
        .collect()
}

#[derive(Default)]
struct Tally {
    recordings: usize,
    updates: usize,
    polled: usize,
    fields: usize,
    tids_compared: usize,
    zero_vote_updates: usize,
    cold: usize,
}

/// Every update of every recording: the capture's six fields equal the
/// recorded document's, and the capture polls exactly where Python's update
/// was given a poll.
#[test]
fn every_recorded_update_equals_the_pythons_document() {
    let mut tally = Tally::default();
    let mut failures = vec![];
    for (name, csv_path) in RECORDINGS {
        let recording: Value =
            serde_json::from_str(&read(&format!("{RECORDED}/{name}.json"))).unwrap();
        let csv = read(csv_path);
        assert_eq!(
            sha256_hex(csv.as_bytes()),
            recording["votes_csv_sha256"].as_str().unwrap(),
            "{name}: not the export it was recorded from"
        );
        let rows = export_rows(&csv);
        assert_eq!(
            rows.len() as u64,
            recording["n_votes"].as_u64().unwrap(),
            "{name}"
        );
        let cuts: Vec<usize> = recording["cuts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_u64().unwrap() as usize)
            .collect();
        let ticks = recording["ticks"].as_array().unwrap();
        assert_eq!(ticks.len(), cuts.len(), "{name}: updates and cuts");
        let universe: BTreeSet<Tid> = rows.iter().map(|r| r.tid).collect();
        let mut carried = Carried::default();
        let mut comments: Vec<CommentRow> = vec![];
        let mut from = 0usize;
        for (i, tick) in ticks.iter().enumerate() {
            let u = i + 1;
            assert_eq!(tick["tick"].as_u64(), Some(u as u64), "{name}");
            assert_eq!(tick["n_votes_so_far"].as_u64(), Some(cuts[i] as u64));
            assert!(tick.get("refused").is_none(), "{name} {u}: refused");
            let poll = &tick["poll"];
            if !poll.is_null() {
                comments = rows_saying(poll, &universe, u as i64);
            }
            // A poll of a conversation with no comment row: no row changed,
            // so only the cold rebuild polls it (the zero-vote recordings).
            let read = if !poll.is_null() && comments.is_empty() {
                tally.cold += 1;
                ModerationRead::Always
            } else {
                ModerationRead::WhenChanged
            };
            let got = capture(
                &carried,
                &rows[from..cuts[i]],
                &comments,
                Cutoff::Every,
                read,
            )
            .unwrap_or_else(|e| panic!("{name} {u}: {e}"));
            from = cuts[i];
            if got.polled == poll.is_null() {
                failures.push(format!(
                    "{name} {u}: polled {}, Python polled {}",
                    got.polled,
                    !poll.is_null()
                ));
            }
            tally.polled += usize::from(got.polled);
            let Rec::Obj(document) = rec(&tick["document"]) else {
                panic!("{name} {u}: the document is not an object");
            };
            let fields = said(&got.fields);
            // The fields compared are exactly the ones the capture names, and
            // each is a key the document has, once.
            let names: Vec<&str> = fields.iter().map(|(n, _)| *n).collect();
            assert_eq!(names, DOCUMENT_FIELDS);
            for (field, ours) in &fields {
                let found: Vec<&Rec> = document
                    .iter()
                    .filter(|(k, _)| k == field)
                    .map(|(_, v)| v)
                    .collect();
                assert_eq!(found.len(), 1, "{name} {u}: {field} in the document");
                for d in differences(field, ours, found[0]) {
                    failures.push(format!("{name} {u}: {d}"));
                }
                tally.fields += 1;
            }
            tally.tids_compared += got.fields.tids.len();
            tally.zero_vote_updates += usize::from(got.next.tid_order.is_empty());
            tally.updates += 1;
            carried = got.next;
        }
        // A recording may cover a prefix of its export (the every-vote one).
        assert!(from <= rows.len(), "{name}: more votes than the export");
        tally.recordings += 1;
    }
    println!(
        "capture from the atoms: {} recordings, {} updates ({} polled, {} of them read as the cold rebuild; {} with no vote), {} fields compared, {} tids positions; {} differences",
        tally.recordings,
        tally.updates,
        tally.polled,
        tally.cold,
        tally.zero_vote_updates,
        tally.fields,
        tally.tids_compared,
        failures.len()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert_eq!(tally.recordings, RECORDINGS.len());
    assert_eq!(tally.updates, 91);
    assert_eq!(tally.fields, 91 * DOCUMENT_FIELDS.len());
}

// ---- generated cases ----

fn stored(choice: VoteChoice) -> Option<i32> {
    Some(StorageConvention::CURRENT.encode(choice))
}

fn vote(pid: i32, tid: i32, choice: VoteChoice, created: i64) -> VoteRow {
    VoteRow {
        pid: Pid(pid),
        tid: Tid(tid),
        stored: stored(choice),
        created: Some(created),
    }
}

/// The one place a test row carries a stored value outside the convention: a
/// value no convention can express (never agree, disagree or pass), for the
/// refusal tests. Every valid value is made through `stored` above.
fn undecodable_vote(pid: i32, tid: i32, raw: i32, created: i64) -> VoteRow {
    assert!(
        StorageConvention::CURRENT.decode(Some(raw)).is_none(),
        "{raw} decodes: make it with vote()"
    );
    VoteRow {
        pid: Pid(pid),
        tid: Tid(tid),
        stored: Some(raw),
        created: Some(created),
    }
}

fn comment(tid: i32, moderation: i32, is_meta: bool, modified: Option<i64>) -> CommentRow {
    CommentRow {
        tid: Tid(tid),
        moderation,
        is_meta,
        modified,
    }
}

fn tids(ids: &[i32]) -> Vec<Tid> {
    ids.iter().copied().map(Tid).collect()
}

fn set(ids: &[i32]) -> BTreeSet<Tid> {
    ids.iter().copied().map(Tid).collect()
}

fn step(previous: &Carried, votes: &[VoteRow], comments: &[CommentRow]) -> AtomCapture {
    capture(
        previous,
        votes,
        comments,
        Cutoff::Every,
        ModerationRead::WhenChanged,
    )
    .unwrap()
}

/// Python's kept set (a poll whose list is empty keeps the previous set):
/// comment 5 moderated out, then back in, polls an empty list and stays
/// moderated out; a later poll naming comment 6 replaces the set. The same for
/// an empty conversation's lists.
#[test]
fn an_empty_poll_keeps_the_moderated_out_set() {
    use VoteChoice::*;
    let first = step(
        &Carried::default(),
        &[vote(1, 5, Agree, 100), vote(2, 6, Disagree, 110)],
        &[
            comment(5, MODERATED_OUT, false, Some(100)),
            comment(6, 0, false, Some(100)),
        ],
    );
    assert!(first.polled);
    assert_eq!(first.fields.mod_out, Some(set(&[5])));
    // Back in: the poll's list is empty, and the set is kept.
    let back = step(
        &first.next,
        &[vote(3, 5, Pass, 200)],
        &[
            comment(5, MODERATED_IN, false, Some(200)),
            comment(6, 0, false, Some(100)),
        ],
    );
    assert!(back.polled);
    assert_eq!(back.fields.mod_out, Some(set(&[5])));
    assert_eq!(back.fields.mod_in, Some(set(&[5])));
    assert_eq!(back.fields.tids, tids(&[5, 6]));
    // A poll naming comment 6 replaces it.
    let other = step(
        &back.next,
        &[],
        &[
            comment(5, MODERATED_IN, false, Some(200)),
            comment(6, MODERATED_OUT, false, Some(300)),
        ],
    );
    assert!(other.polled);
    assert_eq!(other.fields.mod_out, Some(set(&[6])));
    // With no vote yet the lists are written whatever their state; the kept
    // set too.
    let none = step(
        &Carried::default(),
        &[],
        &[comment(4, MODERATED_OUT, true, Some(10))],
    );
    let kept = step(&none.next, &[], &[comment(4, 0, false, Some(20))]);
    assert_eq!(kept.fields.mod_out, Some(set(&[4])));
    assert_eq!(kept.fields.meta_tids, set(&[4]));
    assert_eq!(kept.fields.tids, tids(&[]));
}

/// Equal-time votes: T and the order of `tids` follow the rows as
/// handed over; two votes at the same millisecond on two new comments come in
/// the order given, and a participant's two votes on one comment at the same
/// millisecond leave every field as it is, whichever wins. An older vote
/// handed over later still comes after.
#[test]
fn equal_time_votes_keep_the_order_they_are_handed_over_in() {
    use VoteChoice::*;
    let a = step(
        &Carried::default(),
        &[
            vote(1, 7, Agree, 100),
            vote(2, 3, Agree, 100),
            vote(1, 7, Disagree, 100),
        ],
        &[],
    );
    assert_eq!(a.fields.tids, tids(&[7, 3]));
    assert_eq!(a.fields.last_vote_timestamp, 100);
    let b = step(
        &Carried::default(),
        &[
            vote(2, 3, Agree, 100),
            vote(1, 7, Disagree, 100),
            vote(1, 7, Agree, 100),
        ],
        &[],
    );
    assert_eq!(b.fields.tids, tids(&[3, 7]));
    assert_eq!(b.fields.last_vote_timestamp, 100);
    // The value of an equal-time duplicate changes no field.
    let c = step(
        &Carried::default(),
        &[
            vote(1, 7, Pass, 100),
            vote(2, 3, Agree, 100),
            vote(1, 7, Pass, 100),
        ],
        &[],
    );
    assert_eq!(c.fields, a.fields);
    // An older vote handed over later: after, and T does not fall.
    let d = step(
        &Carried::default(),
        &[vote(1, 1, Agree, 200), vote(1, 2, Agree, 50)],
        &[],
    );
    assert_eq!(d.fields.tids, tids(&[1, 2]));
    assert_eq!(d.fields.last_vote_timestamp, 200);
    let e = step(
        &d.next,
        &[vote(2, 9, Agree, 150), vote(2, 1, Agree, 150)],
        &[],
    );
    assert_eq!(e.fields.tids, tids(&[1, 2, 9]));
    assert_eq!(e.fields.last_vote_timestamp, 200);
    // The Python poll's order: comment, then participant, then time.
    let mut rows = vec![
        vote(2, 7, Agree, 100),
        vote(1, 3, Agree, 300),
        vote(1, 7, Agree, 50),
    ];
    poll_order(&mut rows);
    assert_eq!(
        rows.iter().map(|r| r.tid).collect::<Vec<_>>(),
        tids(&[3, 7, 7])
    );
    assert_eq!(rows[1].pid, Pid(1));
    assert_eq!(
        step(&Carried::default(), &rows, &[]).fields.tids,
        tids(&[3, 7])
    );
}

/// A NULL vote refuses the update, as the Python poll fails on it; so does a
/// value the convention cannot decode, alone or beside a NULL. Each kind is
/// counted apart.
#[test]
fn a_null_vote_refuses_the_update() {
    use VoteChoice::*;
    let good = [vote(1, 1, Agree, 100), vote(2, 2, Disagree, 110)];
    let mut null = good.to_vec();
    null.push(VoteRow {
        pid: Pid(3),
        tid: Tid(3),
        stored: None,
        created: Some(120),
    });
    let refuse = |rows: &[VoteRow]| {
        capture(
            &Carried::default(),
            rows,
            &[],
            Cutoff::Every,
            ModerationRead::Always,
        )
    };
    assert_eq!(
        refuse(&null),
        Err(AtomsError::Undecodable {
            null: 1,
            invalid: 0
        })
    );
    // An undecodable value with no NULL beside it.
    let mut invalid = good.to_vec();
    invalid.push(undecodable_vote(4, 1, 2, 130));
    assert_eq!(
        refuse(&invalid),
        Err(AtomsError::Undecodable {
            null: 0,
            invalid: 1
        })
    );
    let mut both = null.clone();
    both.push(undecodable_vote(4, 1, 2, 130));
    assert_eq!(
        refuse(&both),
        Err(AtomsError::Undecodable {
            null: 1,
            invalid: 1
        })
    );
    assert_eq!(
        AtomsError::Undecodable {
            null: 1,
            invalid: 1
        }
        .to_string(),
        "math_atoms_undecodable: 1 null, 1 out of range"
    );
    assert!(refuse(&good).is_ok());
}

/// No vote yet is the empty contract: T 0, no tids, the moderation lists
/// written (never null), and the last moderation timestamp kept from a
/// restored state; the first vote clears it and, with no poll applied, the
/// lists are null.
#[test]
fn no_vote_is_the_empty_contract() {
    let restored = Carried {
        moderation: ModerationState::restored(set(&[]), set(&[]), set(&[]), Some(55)),
        ..Carried::default()
    };
    let empty = step(&restored, &[], &[]);
    assert!(!empty.polled);
    assert_eq!(
        empty.fields,
        DocumentFields {
            last_vote_timestamp: 0,
            mod_out: Some(set(&[])),
            mod_in: Some(set(&[])),
            meta_tids: set(&[]),
            tids: vec![],
            last_mod_timestamp: Some(55),
        }
    );
    let voted = step(&empty.next, &[vote(1, 4, VoteChoice::Agree, 700)], &[]);
    assert_eq!(
        voted.fields,
        DocumentFields {
            last_vote_timestamp: 700,
            mod_out: None,
            mod_in: None,
            meta_tids: set(&[]),
            tids: tids(&[4]),
            last_mod_timestamp: None,
        }
    );
    assert_eq!(voted.next.moderation.last_mod_timestamp, None);
    // An update with no vote row keeps T and the order.
    let quiet = step(&voted.next, &[], &[]);
    assert_eq!(quiet.fields, voted.fields);
}

/// When moderation is polled: a stamp that rises, never a NULL one, always
/// on the cold rebuild; a moderation change with no vote is an update of its
/// own, with T unchanged; a cutoff leaves later rows out of the stamp.
#[test]
fn the_poll_follows_the_moderation_stamp() {
    let start = step(
        &Carried::default(),
        &[vote(1, 2, VoteChoice::Agree, 50)],
        &[],
    );
    assert!(!start.polled);
    // A row with no stamp starts no poll, but a poll that runs reads it.
    let unstamped = [comment(2, MODERATED_OUT, false, None)];
    let quiet = step(&start.next, &[], &unstamped);
    assert!(!quiet.polled);
    assert_eq!(quiet.fields.mod_out, None);
    let cold = capture(
        &start.next,
        &[],
        &unstamped,
        Cutoff::Every,
        ModerationRead::Always,
    )
    .unwrap();
    assert!(cold.polled);
    assert_eq!(cold.fields.mod_out, Some(set(&[2])));
    // A stamp polls; the same stamp again does not; a higher one does.
    let rows = [comment(2, MODERATED_OUT, false, Some(60))];
    let polled = step(&start.next, &[], &rows);
    assert!(polled.polled);
    assert_eq!(polled.fields.mod_out, Some(set(&[2])));
    assert_eq!(polled.fields.last_vote_timestamp, 50);
    assert_eq!(polled.next.moderation_stamp, Some(60));
    assert!(!step(&polled.next, &[], &rows).polled);
    let later = [comment(2, 0, true, Some(61))];
    let again = step(&polled.next, &[], &later);
    assert!(again.polled);
    assert_eq!(again.fields.meta_tids, set(&[2]));
    // Under a cutoff a row modified after it is not read, stamp included.
    let cut = capture(
        &polled.next,
        &[],
        &later,
        Cutoff::AtOrBefore(60),
        ModerationRead::WhenChanged,
    )
    .unwrap();
    assert!(!cut.polled);
    assert_eq!(moderation_stamp(&later, Cutoff::AtOrBefore(60)), None);
    assert_eq!(moderation_stamp(&later, Cutoff::Every), Some(61));
}

/// A comment marked meta at the same millisecond as the last moderation poll
/// (the moderating transaction began at that millisecond, or before the poll
/// and committed after it): Python's poll reads it again inside its overlap,
/// its key (comment, `modified`, `mod`, `is_meta`) is new, so the change is
/// delivered and the conversation's meta becomes {11}. The newest stamp does
/// not rise (1000 both times), so a rule on the stamp alone would poll
/// nothing.
#[test]
fn a_meta_mark_at_the_same_millisecond_as_the_last_poll_is_polled() {
    // Update 1: a vote on each of comments 3 and 11, both comments fresh.
    let first = step(
        &Carried::default(),
        &[
            vote(1, 3, VoteChoice::Agree, 1000),
            vote(2, 11, VoteChoice::Agree, 1000),
        ],
        &[
            comment(3, 0, false, Some(1000)),
            comment(11, 0, false, Some(1000)),
        ],
    );
    assert!(first.polled);
    assert_eq!(first.fields.meta_tids, set(&[]));
    assert_eq!(first.next.moderation_stamp, Some(1000));
    // A moderator marks comment 11 meta, stamped at the same millisecond. No
    // new vote.
    let marked = step(
        &first.next,
        &[],
        &[
            comment(3, 0, false, Some(1000)),
            comment(11, 0, true, Some(1000)),
        ],
    );
    assert!(
        marked.polled,
        "the meta mark is a change Python's poll delivers"
    );
    assert_eq!(marked.fields.meta_tids, set(&[11]));
    assert_eq!(marked.next.moderation_stamp, Some(1000));
    // The same rows read again are not a change.
    let again = step(
        &marked.next,
        &[],
        &[
            comment(3, 0, false, Some(1000)),
            comment(11, 0, true, Some(1000)),
        ],
    );
    assert!(!again.polled);
    assert_eq!(again.fields.meta_tids, set(&[11]));
}

/// A change committed late, stamped below the watermark but inside the
/// overlap, is read and delivered, as Python's window reads it; one stamped at
/// or below the window's lower bound (the watermark less the overlap) is not
/// read, as Python's poll does not read it.
#[test]
fn a_late_change_inside_the_overlap_is_polled_and_one_below_it_is_not() {
    let watermark = 200_000;
    let polled = step(
        &Carried::default(),
        &[vote(1, 3, VoteChoice::Agree, 10)],
        &[
            comment(3, 0, false, Some(watermark)),
            comment(4, 0, false, Some(watermark)),
        ],
    );
    assert!(polled.polled);
    assert_eq!(
        polled.next.moderation_lower,
        Some(watermark - MODERATION_OVERLAP_MS)
    );
    // Comment 4 moderated out by a transaction stamped a second before the
    // watermark: inside the overlap.
    let late = step(
        &polled.next,
        &[],
        &[
            comment(3, 0, false, Some(watermark)),
            comment(4, MODERATED_OUT, false, Some(watermark - 1000)),
        ],
    );
    assert!(late.polled);
    assert_eq!(late.fields.mod_out, Some(set(&[4])));
    assert_eq!(late.next.moderation_stamp, Some(watermark));
    // Stamped at the lower bound: not read, so not polled.
    let lower = watermark - MODERATION_OVERLAP_MS;
    let too_late = step(
        &polled.next,
        &[],
        &[
            comment(3, 0, false, Some(watermark)),
            comment(4, MODERATED_OUT, false, Some(lower)),
        ],
    );
    assert!(!too_late.polled);
    assert_eq!(too_late.fields.mod_out, Some(set(&[])));
}

/// A vote whose `created` is NULL (the column allows it) raises nothing in
/// T but has a comment in `tids`, as Python's update reads such a row. (The
/// Rust votes reader leaves such rows out.)
#[test]
fn a_null_created_is_left_out_of_t_and_kept_in_tids() {
    let rows = [
        vote(1, 1, VoteChoice::Agree, 100),
        VoteRow {
            pid: Pid(2),
            tid: Tid(8),
            stored: stored(VoteChoice::Disagree),
            created: None,
        },
    ];
    let got = step(&Carried::default(), &rows, &[]);
    assert_eq!(got.fields.last_vote_timestamp, 100);
    assert_eq!(got.fields.tids, tids(&[1, 8]));
}
