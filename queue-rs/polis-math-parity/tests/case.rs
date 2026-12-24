//! The case format: its declared sign, the sign self-check that refuses a
//! flipped case, its other refusals, and the recording that names it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_math_parity::case::{
    Case, CaseError, CaseParts, CaseVote, CommentMeta, Cut, MODERATION, SelfCheck, Source,
    SourceAgree, Tier,
};
use polis_math_parity::recording::{Binding, CaseRef, OutputName, Recording, RecordingError};
use polis_math_parity::sha256_hex;
use polis_math_parity::votes::{
    SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE, StorageConvention, VoteChoice,
};
use serde_json::{Value, json};

use VoteChoice::{Agree, Disagree, Pass};

/// A made-up conversation: three participants, two comments. Comment 0 has
/// two agrees and one disagree.
fn choices() -> Vec<(i64, i32, i32, VoteChoice)> {
    vec![
        (1000, 0, 0, Agree),
        (2000, 1, 0, Agree),
        (3000, 2, 0, Disagree),
        (4000, 0, 1, Pass),
        (5000, 1, 1, Disagree),
    ]
}

/// The case file of `choices`, its rows written with `written_with` and
/// declared as `declared` (the two differ to make a flipped file).
fn file(declared: &str, written_with: StorageConvention) -> Value {
    let rows: Vec<Value> = choices()
        .into_iter()
        .map(|(t, pid, tid, c)| json!([t, pid, tid, written_with.encode(c)]))
        .collect();
    json!({
        "format": "polis-parity-case/1",
        "id": "made-up-small",
        "source": {"kind": "generated", "generator": "polis-math-parity/hand", "version": "1",
                   "seed": 7, "params": {"participants": 3}},
        "source_agree": declared,
        "votes": rows,
        "comments": [{"tid": 0, "moderated": 0, "is_meta": false},
                     {"tid": 1, "moderated": 1, "is_meta": true}],
        "schedule": [{"votes": 3}, {"votes": 5, "math_tick": 2}],
        "self_check": {"tid": 0, "agrees": 2, "disagrees": 1},
        "tier": "short"
    })
}

fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap()
}

fn export() -> StorageConvention {
    SourceAgree::Export.convention().unwrap()
}

#[test]
fn the_two_declarations_are_the_contracts_files() {
    assert_eq!(
        SourceAgree::parse(SOURCE_AGREE_EXPORT),
        Ok(SourceAgree::Export)
    );
    assert_eq!(SourceAgree::parse(SOURCE_AGREE_WIRE), Ok(SourceAgree::Wire));
    // The wire declaration's number is the storage convention's today.
    assert_eq!(
        SourceAgree::Wire.convention().unwrap().agree,
        StorageConvention::CURRENT.agree
    );
    // The export's agree is the opposite number.
    assert_eq!(
        export().encode(Agree),
        StorageConvention::CURRENT.encode(Disagree)
    );
    for not_one in ["1", "", "agree", "+0", " +1"] {
        assert!(SourceAgree::parse(not_one).is_err(), "{not_one:?}");
    }
}

#[test]
fn a_case_in_either_sign_reads_as_the_same_choices() {
    let from_export = Case::from_json(&bytes(&file(SOURCE_AGREE_EXPORT, export()))).unwrap();
    let from_storage =
        Case::from_json(&bytes(&file(SOURCE_AGREE_WIRE, StorageConvention::CURRENT))).unwrap();
    assert_eq!(from_export.case.votes, from_storage.case.votes);
    let expected: Vec<CaseVote> = choices()
        .into_iter()
        .map(|(created_ms, pid, tid, choice)| CaseVote {
            created_ms,
            pid,
            tid,
            choice,
        })
        .collect();
    assert_eq!(from_export.case.votes, expected);
    assert_eq!(from_export.case.source_agree, SourceAgree::Export);
    assert_eq!(from_storage.case.source_agree, SourceAgree::Wire);
}

#[test]
fn a_flipped_case_is_refused() {
    // Rows written in storage's sign but declared as an export: every agree
    // reads as a disagree. The self-check sees the counts swapped.
    let flipped = file(SOURCE_AGREE_EXPORT, StorageConvention::CURRENT);
    assert_eq!(
        Case::from_json(&bytes(&flipped)),
        Err(CaseError::SignFlipped {
            tid: 0,
            agrees: 2,
            disagrees: 1
        })
    );
    // And the other way round.
    let flipped = file(SOURCE_AGREE_WIRE, export());
    assert!(matches!(
        Case::from_json(&bytes(&flipped)),
        Err(CaseError::SignFlipped { .. })
    ));
    // Built in memory, the same refusal.
    let mut parts = parts();
    for v in &mut parts.votes {
        v.choice = match v.choice {
            Agree => Disagree,
            Disagree => Agree,
            Pass => Pass,
        };
    }
    assert!(matches!(
        Case::new(parts),
        Err(CaseError::SignFlipped { .. })
    ));
}

fn parts() -> CaseParts {
    let loaded = Case::from_json(&bytes(&file(SOURCE_AGREE_EXPORT, export()))).unwrap();
    let c = loaded.case;
    CaseParts {
        id: c.id,
        source: c.source,
        source_agree: c.source_agree,
        votes: c.votes,
        comments: c.comments,
        schedule: c.schedule,
        self_check: c.self_check,
        tier: c.tier,
    }
}

#[test]
fn a_self_check_that_cannot_tell_a_flip_or_does_not_match_is_refused() {
    let mut p = parts();
    p.self_check = Some(SelfCheck {
        tid: 1,
        agrees: 0,
        disagrees: 0,
    });
    assert!(matches!(Case::new(p), Err(CaseError::SelfCheckShape(_))));
    let mut p = parts();
    p.self_check = Some(SelfCheck {
        tid: 0,
        agrees: 3,
        disagrees: 1,
    });
    assert_eq!(
        Case::new(p),
        Err(CaseError::SelfCheckMismatch {
            tid: 0,
            expected: (3, 1),
            found: (2, 1)
        })
    );
    let mut p = parts();
    p.self_check = None;
    assert!(matches!(Case::new(p), Err(CaseError::SelfCheckShape(_))));
    // Only passes: no sign can change them, so no self-check is needed.
    let mut p = parts();
    p.self_check = None;
    for v in &mut p.votes {
        v.choice = Pass;
    }
    assert!(Case::new(p).is_ok());
    // No votes at all (the empty conversation).
    let mut p = parts();
    p.self_check = None;
    p.votes.clear();
    p.schedule = vec![Cut {
        votes: 0,
        math_tick: None,
        comments: None,
    }];
    assert!(Case::new(p).is_ok());
}

#[test]
fn a_row_the_declared_sign_does_not_hold_refuses_the_whole_case() {
    for cell in [
        json!(2),
        json!(null),
        json!(StorageConvention::CURRENT.agree * 3),
    ] {
        let mut f = file(SOURCE_AGREE_EXPORT, export());
        f["votes"][3][3] = cell.clone();
        assert!(
            matches!(
                Case::from_json(&bytes(&f)),
                Err(CaseError::Row { index: 3, .. })
            ),
            "{cell}"
        );
    }
    let mut f = file(SOURCE_AGREE_EXPORT, export());
    f["source_agree"] = json!("1");
    assert!(matches!(
        Case::from_json(&bytes(&f)),
        Err(CaseError::SourceAgree(_))
    ));
    let mut f = file(SOURCE_AGREE_EXPORT, export());
    f.as_object_mut().unwrap().remove("source_agree");
    assert!(matches!(
        Case::from_json(&bytes(&f)),
        Err(CaseError::Json(_))
    ));
}

#[test]
fn the_other_refusals() {
    let refused = |change: &dyn Fn(&mut Value)| {
        let mut f = file(SOURCE_AGREE_EXPORT, export());
        change(&mut f);
        Case::from_json(&bytes(&f)).unwrap_err()
    };
    assert!(matches!(
        refused(&|f| f["format"] = json!("polis-parity-case/2")),
        CaseError::Format(_)
    ));
    assert!(matches!(
        refused(&|f| f["id"] = json!("Made Up")),
        CaseError::Id(_)
    ));
    assert!(matches!(
        refused(&|f| f["extra"] = json!(1)),
        CaseError::Json(_)
    ));
    assert!(matches!(
        refused(
            &|f| f["source"] = json!({"kind": "public", "dataset": "made-up", "file": "votes.csv", "sha256": "abc"})
        ),
        CaseError::Source(_)
    ));
    assert!(matches!(
        refused(&|f| f["schedule"] = json!([])),
        CaseError::Schedule(_)
    ));
    assert!(matches!(
        refused(&|f| f["schedule"] = json!([{"votes": 4}, {"votes": 3}])),
        CaseError::Schedule(_)
    ));
    assert!(matches!(
        refused(&|f| f["schedule"] = json!([{"votes": 6}])),
        CaseError::Schedule(_)
    ));
    assert!(matches!(
        refused(&|f| f["comments"][1]["tid"] = json!(0)),
        CaseError::Comments(_)
    ));
    assert!(matches!(
        refused(&|f| f["comments"][1]["moderated"] = json!(2)),
        CaseError::Comments(_)
    ));
    assert!(matches!(
        refused(&|f| f["tier"] = json!("medium")),
        CaseError::Json(_)
    ));
}

#[test]
fn a_case_writes_the_bytes_it_reads() {
    let first =
        Case::from_json(&bytes(&file(SOURCE_AGREE_WIRE, StorageConvention::CURRENT))).unwrap();
    let text = first.case.to_json().unwrap();
    let again = Case::from_json(text.as_bytes()).unwrap();
    assert_eq!(again.case, first.case);
    assert_eq!(again.case.to_json().unwrap(), text);
    assert_eq!(again.sha256, sha256_hex(text.as_bytes()));
    // The rows are written back in the declared sign.
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["source_agree"], json!(SOURCE_AGREE_WIRE));
    assert_eq!(
        written["votes"][0][3],
        json!(StorageConvention::CURRENT.encode(Agree))
    );
}

#[test]
fn the_schedule_gives_each_updates_rows_and_comments() {
    let mut f = file(SOURCE_AGREE_EXPORT, export());
    f["schedule"] = json!([
        {"votes": 2},
        {"votes": 3, "comments": [{"tid": 0, "moderated": MODERATION[0], "is_meta": false}]},
        {"votes": 5}
    ]);
    let c = Case::from_json(&bytes(&f)).unwrap().case;
    assert_eq!(c.votes_at(0).unwrap().len(), 2);
    assert_eq!(c.votes_at(2).unwrap().len(), 5);
    assert!(c.votes_at(3).is_none());
    assert_eq!(c.comments_at(0).unwrap(), c.comments.as_slice());
    let out = [CommentMeta {
        tid: 0,
        moderated: MODERATION[0],
        is_meta: false,
    }];
    assert_eq!(c.comments_at(1).unwrap(), out.as_slice());
    assert_eq!(c.comments_at(2).unwrap(), out.as_slice());
}

#[test]
fn a_case_from_a_public_export_is_held_by_its_sha256() {
    // A made-up export: agree is the export's number for agree.
    let a = export().encode(Agree);
    let d = export().encode(Disagree);
    let csv = format!(
        "timestamp,datetime,comment-id,voter-id,vote\n20,x,0,2,{a}\n10,x,0,1,{a}\n10,x,1,1,{d}\n30,x,0,3,{d}\n"
    );
    let parts = polis_math_parity::case::ExportParts {
        id: "made-up-export".to_owned(),
        dataset: "made-up".to_owned(),
        file: "made-up-votes.csv".to_owned(),
        comments: vec![],
        schedule: vec![Cut {
            votes: 4,
            math_tick: None,
            comments: None,
        }],
        self_check: SelfCheck {
            tid: 0,
            agrees: 2,
            disagrees: 1,
        },
        tier: Tier::Short,
    };
    let c = Case::from_export_votes_csv(&csv, parts.clone()).unwrap();
    assert_eq!(c.source_agree, SourceAgree::Export);
    let Source::Public { sha256, .. } = &c.source else {
        panic!("not public")
    };
    assert_eq!(*sha256, sha256_hex(csv.as_bytes()));
    // Time order, equal times in file order; seconds become milliseconds.
    let order: Vec<(i64, i32, i32)> = c
        .votes
        .iter()
        .map(|v| (v.created_ms, v.pid, v.tid))
        .collect();
    assert_eq!(
        order,
        vec![
            (10_000, 1, 0),
            (10_000, 1, 1),
            (20_000, 2, 0),
            (30_000, 3, 0)
        ]
    );
    // The same export with its signs flipped is refused.
    let flipped = format!(
        "timestamp,datetime,comment-id,voter-id,vote\n20,x,0,2,{d}\n10,x,0,1,{d}\n10,x,1,1,{a}\n30,x,0,3,{a}\n"
    );
    assert!(matches!(
        Case::from_export_votes_csv(&flipped, parts),
        Err(CaseError::SignFlipped { .. })
    ));
}

fn binding() -> Binding {
    Binding {
        engine_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        lock_sha256: sha256_hex(b"a made-up lock file"),
        platform: "x86_64-linux".to_owned(),
        blas: "openblas 0.3.27 Haswell".to_owned(),
        threads: 1,
    }
}

#[test]
fn a_recording_names_its_case_and_its_binding() {
    let loaded = Case::from_json(&bytes(&file(SOURCE_AGREE_EXPORT, export()))).unwrap();
    let recording = Recording::new(
        OutputName::new("kmeans").unwrap(),
        CaseRef {
            id: loaded.case.id.clone(),
            sha256: loaded.sha256.clone(),
        },
        binding(),
        vec![json!({"in-conv": [0, 1]}), json!({"in-conv": [0, 1, 2]})],
    )
    .unwrap();
    recording.check_against(&loaded).unwrap();
    let text = recording.to_json().unwrap();
    assert_eq!(Recording::from_json(text.as_bytes()).unwrap(), recording);
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(written["format"], "polis-parity-recording/1");

    // Another case's file, or one update short, is not this recording's case.
    let mut other = recording.clone();
    other.case.sha256 = sha256_hex(b"another case file");
    assert!(matches!(
        other.check_against(&loaded),
        Err(RecordingError::NotOfCase(_))
    ));
    let mut short = recording.clone();
    short.updates.pop();
    assert!(matches!(
        short.check_against(&loaded),
        Err(RecordingError::NotOfCase(_))
    ));

    // A binding that does not say what made it is refused.
    let refused = |b: Binding| {
        Recording::new(
            OutputName::new("kmeans").unwrap(),
            recording.case.clone(),
            b,
            vec![],
        )
    };
    assert!(
        refused(Binding {
            engine_commit: "c8ebd86".to_owned(),
            ..binding()
        })
        .is_err()
    );
    assert!(
        refused(Binding {
            lock_sha256: "lock".to_owned(),
            ..binding()
        })
        .is_err()
    );
    assert!(
        refused(Binding {
            threads: 0,
            ..binding()
        })
        .is_err()
    );
    assert!(
        refused(Binding {
            blas: String::new(),
            ..binding()
        })
        .is_err()
    );
    assert!(OutputName::new("K-means").is_err());
    assert!(OutputName::new("comment-priorities").is_ok());
    let mut bad: Value = serde_json::from_str(&text).unwrap();
    bad["output"] = json!("Kmeans");
    assert!(Recording::from_json(&bytes(&bad)).is_err());
}
