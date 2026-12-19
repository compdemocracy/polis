use super::*;
use polis_pca_kmeans::VoteChoice::{Agree, Disagree, Pass};
use serde_json::{Value, json};

const A: i32 = 876543210;
const B: i32 = 876543211;
const C: i32 = 876543212;
const OUTSIDE: i32 = 876543213;
const T: i64 = 100;

// Only standalone reducer tests serialize the fragment. Admission writes
// the redacted aggregates directly into the bounded envelope.
impl Captured {
    pub(crate) fn bytes(&self) -> Result<Vec<u8>> {
        Buffer::encode(&self.aggregates, 4096)
    }
}

fn stored(pid: i32, tid: i32, created: i64, choice: VoteChoice, marked: bool) -> Stored {
    Stored {
        pid,
        tid,
        created,
        raw: Some(StorageConvention::CURRENT.encode(choice) as i16),
        marked: Some(marked),
    }
}

fn responses() -> Vec<Stored> {
    vec![
        stored(A, 3, T, Agree, false),
        stored(A, 3, T, Agree, true),
        stored(A, 3, T, Agree, true),
        stored(A, 3, 90, Disagree, false),
        stored(A, 3, 90, Pass, true),
        stored(A, 3, T + 1, Disagree, true),
        stored(A, 4, 90, Pass, true),
        stored(A, 4, T, Pass, false),
        stored(A, 8, 95, Disagree, true), // hidden, counts in both V and U
        stored(B, 3, T, Disagree, true),
        stored(C, 4, T, Pass, true),
        stored(OUTSIDE, 3, T, Agree, true),
    ]
}

fn grouped() -> Value {
    json!({
        "base-clusters": {"id":[71, 23, 12], "members":[[C],[B],[A]], "extra":[A]},
        "group-clusters": [{"id":9,"members":[23,12],"extra":[B]}, {"id":5,"members":[71]}],
        "group-votes": {
            "5": {"n-members":1, "votes":{"4":{"A":0,"D":0,"S":1}}},
            "9": {"n-members":2, "extra":C, "votes":{
                "3":{"A":1,"D":1,"S":2}, "4":{"A":0,"D":0,"S":1},
                "7":{"A":0,"D":0,"S":0}, "8":{"A":0,"D":1,"S":1}
            }}
        },
        "meta-tids":[8], "user-vote-counts":[OUTSIDE]
    })
}

fn sample(projection: Value, history: History) -> Pending {
    Pending {
        row: RowIdentity {
            zid: 2,
            math_env: "example".into(),
            math_tick: 5,
            last_vote_timestamp: Some(T),
            db_now_ms: T,
        },
        projection: projection.to_string(),
        comments: Visible {
            tids: vec![7, 4, 3],
            metadata: vec![7],
        },
        history,
        limits: Limits {
            source: SourceLimits::default(),
            history_rows: 20,
            history_bytes: 2000,
        },
    }
}

// Check the exact arguments supplied to the equation using hand counts.
fn hand(v: u32, u: u32, d: u32) -> f64 {
    match (v, u, d) {
        (3, 2, 4) => 0.375,
        (1, 1, 4) => 0.25,
        other => panic!("unexpected counts {other:?}"),
    }
}

fn unused(_: u32, _: u32, _: u32) -> f64 {
    panic!("no dilution expected")
}

#[test]
fn latest_at_fence_prefers_true_and_redacts_every_member() -> Result<()> {
    let captured = sample(grouped(), Ok(responses())).finish(4, hand)?;
    assert!(!captured.aggregates.marks.is_empty());
    let bytes = captured.bytes()?;
    let v: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        v,
        json!({
            "base-clusters": {"id":[71,23,12], "members":[[0],[0],[0]]},
            "group-clusters": [{"id":9,"members":[23,12]}, {"id":5,"members":[71]}],
            "group-votes": {
                "5":{"n-members":1,"votes":{"4":{"A":0,"D":0,"S":1}}},
                "9":{"n-members":2,"votes":{
                    "3":{"A":1,"D":1,"S":2}, "4":{"A":0,"D":0,"S":1},
                    "7":{"A":0,"D":0,"S":0}, "8":{"A":0,"D":1,"S":1}
                }}
            },
            "history":"complete", "missing-flags":false, "marks":[[5,4,0.25],[9,3,0.625]],
            "pooled":null, "visible":[3,4,7], "metadata":[7]
        })
    );
    // The redacted keys still satisfy the existing plan membership check.
    let p = Projection::parse(&bytes, captured.row, &SourceLimits::default())
        .map_err(|_| anyhow!("unreadable projection"))?;
    assert!(
        p.frames(FrameNeeds {
            groups: true,
            ..Default::default()
        })
        .is_ok()
    );

    let text = std::str::from_utf8(&bytes)?;
    for pid in [A, B, C, OUTSIDE] {
        assert!(!text.contains(&pid.to_string()));
    }
    // Renaming the participants also catches stable hashes in the result.
    let mut renamed = grouped();
    renamed["base-clusters"]["members"] = json!([[C + 100], [B + 100], [A + 100]]);
    let mut rows = responses();
    for r in &mut rows {
        r.pid += 100;
    }
    rows.reverse();
    assert_eq!(sample(renamed, Ok(rows)).finish(4, hand)?.bytes()?, bytes);
    Ok(())
}

#[test]
fn ungrouped_history_includes_everyone_and_passes_but_no_marks() -> Result<()> {
    for groups in [
        json!({}),
        json!({"group-votes":null}),
        json!({"group-votes":{}}),
    ] {
        let captured = sample(groups, Ok(responses())).finish(4, unused)?;
        let value: Value = serde_json::from_slice(&captured.bytes()?)?;
        assert_eq!(
            value["pooled"],
            json!({"participants":4,"votes":{
                "3":{"A":2,"D":1,"S":3}, "4":{"A":0,"D":0,"S":2}
            }})
        );
        assert_eq!(value["marks"], json!([]));
        assert!(captured.aggregates.marks.is_empty());
    }
    Ok(())
}

#[test]
fn a_single_group_uses_math_and_never_dilutes() -> Result<()> {
    let mut groups = grouped();
    groups["group-votes"] = json!({"5":groups["group-votes"]["5"]});
    let capture = sample(groups, Ok(responses())).finish(4, unused)?;
    assert_eq!(capture.aggregates.history, Availability::Complete);
    assert!(capture.aggregates.marks.is_empty());
    assert!(serde_json::from_slice::<Value>(&capture.bytes()?)?["pooled"].is_null());
    Ok(())
}

#[test]
fn absent_flags_are_distinguishable_from_no_marks() -> Result<()> {
    for flag in [Some(false), None] {
        let mut rows = responses();
        for r in &mut rows {
            r.marked = flag;
        }
        let captured = sample(grouped(), Ok(rows)).finish(4, unused)?;
        let v: Value = serde_json::from_slice(&captured.bytes()?)?;
        assert_eq!(v["missing-flags"], flag.is_none());
        assert_eq!(v["history"], "complete");
        assert!(captured.aggregates.marks.is_empty());
    }
    Ok(())
}

#[test]
fn hidden_and_unassigned_marks_alone_cannot_trigger_a_vector_build() -> Result<()> {
    let mut rows = responses();
    for r in &mut rows {
        if r.tid != 8 && r.pid != OUTSIDE {
            r.marked = Some(false);
        }
    }
    let captured = sample(grouped(), Ok(rows)).finish(4, |_, _, _| 0.75)?;
    assert_eq!(captured.aggregates.history, Availability::Complete);
    assert!(captured.aggregates.marks.is_empty());
    Ok(())
}

#[test]
fn conflicting_latest_choices_are_refused_by_the_strict_reducer() {
    for reverse in [false, true] {
        let mut rows = responses();
        rows.push(stored(A, 3, T, Pass, true));
        if reverse {
            rows.reverse();
        }
        let result = sample(grouped(), Ok(rows)).finish(4, unused);
        assert_eq!(
            result.err().map(|e| e.to_string()).as_deref(),
            Some("conflicting latest responses")
        );
    }
}

#[test]
fn undecodable_vote_discards_the_entire_history_and_keeps_the_committed_counts() -> Result<()> {
    for raw in [None, Some(i16::MIN), Some(i16::MAX)] {
        for groups in [grouped(), json!({})] {
            let mut rows = responses();
            // Corrupt vote fixture: only values no storage convention can encode.
            rows[0].raw = raw;
            rows.reverse();
            let capture = sample(groups.clone(), Ok(rows)).finish(4, unused)?;
            assert_eq!(capture.aggregates.history, Availability::Undecodable);
            let expected = sample(groups, Err(Availability::Undecodable)).finish(4, unused)?;
            assert_eq!(capture.bytes()?, expected.bytes()?);
            let v: Value = serde_json::from_slice(&capture.bytes()?)?;
            assert_eq!(v["history"], "undecodable");
            assert_eq!(v["marks"], json!([]));
            assert!(v["pooled"].is_null());
        }
    }
    Ok(())
}

#[test]
fn duplicate_assignments_unknown_clusters_and_wrong_sizes_are_refused() {
    for (path, value) in [
        ("/base-clusters/members/1", json!([A])),
        ("/base-clusters/members/1", json!([B, B])),
        ("/base-clusters/id", json!([71, 23])),
        ("/base-clusters/id", json!([71, 23, 23])),
        ("/group-clusters/0/members", json!([23, 71])),
        ("/group-clusters/0/members", json!([23, 41])),
        ("/group-clusters/0/id", json!(5)),
        ("/group-votes/9/n-members", json!(3)),
    ] {
        let mut groups = grouped();
        if let Some(target) = groups.pointer_mut(path) {
            *target = value;
        }
        assert!(
            sample(groups, Ok(responses())).finish(4, hand).is_err(),
            "{path}"
        );
    }
}

#[test]
fn disagreeing_totals_drop_all_marks_and_leave_math_unchanged() -> Result<()> {
    for (tid, replacement) in [
        ("3", json!({"A":0,"D":2,"S":2})),
        ("7", json!({"A":0,"D":0,"S":1})),
        ("8", json!({"A":0,"D":0,"S":0})),
    ] {
        let mut groups = grouped();
        groups["group-votes"]["9"]["votes"][tid] = replacement.clone();
        let capture = sample(groups, Ok(responses())).finish(4, hand)?;
        assert_eq!(capture.aggregates.history, Availability::GroupMismatch);
        assert!(capture.aggregates.marks.is_empty());
        let v: Value = serde_json::from_slice(&capture.bytes()?)?;
        assert_eq!(v["group-votes"]["9"]["votes"][tid], replacement);
    }
    let mut rows = responses();
    rows.push(stored(B, 6, T, Pass, false));
    let capture = sample(grouped(), Ok(rows)).finish(4, |_, _, _| 0.25)?;
    assert_eq!(capture.aggregates.history, Availability::GroupMismatch);
    Ok(())
}

#[test]
fn history_caps_and_timeouts_never_publish_partial_counts() -> Result<()> {
    for reason in [Availability::Limited, Availability::Timeout] {
        for groups in [grouped(), json!({})] {
            let capture = sample(groups, Err(reason)).finish(4, unused)?;
            let v: Value = serde_json::from_slice(&capture.bytes()?)?;
            assert_eq!(capture.aggregates.history, reason);
            assert!(capture.aggregates.marks.is_empty());
            assert!(v["pooled"].is_null());
            assert_eq!(v["visible"], json!([3, 4, 7]));
        }
    }
    let mut limits = sample(grouped(), Ok(vec![])).limits;
    assert_eq!(limits.history_limit(), 20);
    limits.history_bytes = 3 * 46;
    assert_eq!(limits.history_limit(), 2);
    limits.history_bytes = 0;
    assert_eq!(limits.history_limit(), 0);
    Ok(())
}

#[test]
fn membership_raw_bytes_and_serialized_bytes_have_separate_limits() -> Result<()> {
    let pending = || sample(grouped(), Ok(responses()));
    let mut small = pending();
    small.limits.source.max_memberships = 4;
    assert!(small.finish(4, hand).is_err());
    let mut small = pending();
    small.limits.source.max_bytes = small.projection.len() as u64 - 1;
    assert!(small.finish(4, hand).is_err());
    let capture = pending().finish(4, hand)?;
    let len = capture.bytes()?.len();
    assert_eq!(Buffer::encode(&capture.aggregates, len)?.len(), len);
    assert!(Buffer::encode(&capture.aggregates, len - 1).is_err());
    assert!(pending().finish(0, unused).is_err());
    assert!(pending().finish(4, |_, _, _| f64::NAN).is_err());
    Ok(())
}

pub(crate) fn many_responses() -> Result<Captured> {
    let mut pending = sample(json!({}), Ok(Vec::new()));
    let mut rows = Vec::with_capacity(10_000);
    let mut cells = BTreeMap::new();
    for tid in 0..10 {
        cells.insert(tid, json!({"A":500,"D":0,"S":500}));
        for pid in 0..1000 {
            rows.push(stored(pid, tid, T, Agree, tid % 2 == 0));
        }
    }
    pending.projection = json!({
        "base-clusters":{"id":[8,9],"members":[(0..500).collect::<Vec<_>>(),(500..1000).collect::<Vec<_>>() ]},
        "group-clusters":[{"id":2,"members":[8]},{"id":3,"members":[9]}],
        "group-votes":{"2":{"n-members":500,"votes":cells},"3":{"n-members":500,"votes":cells}}
    }).to_string();
    pending.comments.tids = (0..10).collect();
    pending.limits.history_rows = 10_000;
    pending.limits.history_bytes = 10_001 * 46;
    pending.history = Ok(rows);
    pending.finish(4, |_, _, _| 0.5)
}

#[test]
fn many_participants_contribute_one_sorted_total_per_group_and_comment() -> Result<()> {
    let capture = many_responses()?;
    let v: Value = serde_json::from_slice(&capture.bytes()?)?;
    assert_eq!(
        v["marks"],
        json!([
            [2, 0, 250.0],
            [2, 2, 250.0],
            [2, 4, 250.0],
            [2, 6, 250.0],
            [2, 8, 250.0],
            [3, 0, 250.0],
            [3, 2, 250.0],
            [3, 4, 250.0],
            [3, 6, 250.0],
            [3, 8, 250.0]
        ])
    );
    Ok(())
}

#[test]
fn a_mark_counts_on_the_first_capture_with_a_group() -> Result<()> {
    let mut groups = grouped();
    let rows = || {
        let mut rows = responses();
        for r in &mut rows {
            r.marked = Some(r.pid == OUTSIDE);
        }
        rows
    };
    let before = sample(groups.clone(), Ok(rows())).finish(4, unused)?;
    assert!(before.aggregates.marks.is_empty());
    groups["base-clusters"]["members"][1] = json!([B, OUTSIDE]);
    groups["group-votes"]["9"]["n-members"] = json!(3);
    groups["group-votes"]["9"]["votes"]["3"] = json!({"A":2,"D":1,"S":3});
    let after = sample(groups, Ok(rows())).finish(4, hand)?;
    assert!(!after.aggregates.marks.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&after.bytes()?)?["marks"],
        json!([[9, 3, 0.25]])
    );
    Ok(())
}
