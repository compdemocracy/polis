//! A capture to the routing plan's frames, through `polis-routing-plan`
//! (`Projection::parse`, then `frames`): a pure function over the capture
//! the admission stored. The run calls it; admission calls it too, so a
//! capture the plan crate refuses is recorded as the chain's refused capture
//! instead of being admitted.
//!
//! The capture carries every field the Python engine wrote that the math
//! steps or the weights read; the routing projection is the seven of them
//! the plan crate reads (`group-votes`, `pca` holding only
//! `comment-extremity`, `tids`, `meta-tids`, `comment-priorities`,
//! `group-clusters`, `base-clusters`), in the capture's canonical byte form.
//! The frames hold comment ids, counts and extremities, never a participant:
//! `base-clusters` is read only for the plan crate's membership check.
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::capture::Capture;
use polis_routing_plan::{
    FrameNeeds, Frames, Key, Limit, Projection, RowIdentity, RuleConfig, SourceLimits,
    SourceRefusal,
};
use serde_json::{Map, Value, json};

/// The keys of the routing projection, as the plan crate reads them.
pub const ROUTING_KEYS: [&str; 7] = [
    "group-votes",
    "pca",
    "tids",
    "meta-tids",
    "comment-priorities",
    "group-clusters",
    "base-clusters",
];

/// The routing projection of a capture, as canonical JSON bytes: the seven
/// keys, `pca` reduced to `comment-extremity`. A field the document lacks
/// is null, as the capture holds it.
pub fn routing_projection(capture: &Capture) -> Vec<u8> {
    let field = |name: &str| capture.field(name).cloned().unwrap_or(Value::Null);
    let mut out = Map::new();
    for key in ROUTING_KEYS {
        let value = if key == "pca" {
            json!({"comment-extremity": field("pca")["comment-extremity"].clone()})
        } else {
            field(key)
        };
        out.insert(key.to_owned(), value);
    }
    canonical_json(&Value::Object(out))
}

/// The row identity the plan crate names a read by: the conversation, the
/// label, the row's `math_tick` column and T. The database time is the
/// row's `modified` (0 when the row has none): it is not part of any id.
pub fn row_identity(capture: &Capture) -> RowIdentity {
    RowIdentity {
        zid: capture.zid(),
        math_env: capture.math_env().to_owned(),
        math_tick: capture.math_tick(),
        last_vote_timestamp: Some(capture.t()),
        db_now_ms: capture.modified().unwrap_or(0),
    }
}

/// The frames a rule reads from a capture, or the plan crate's refusal.
pub fn frames(
    capture: &Capture,
    rule: &RuleConfig,
    limits: &SourceLimits,
) -> Result<Frames, SourceRefusal> {
    frames_with(capture, rule.needs(), limits)
}

/// The frames named by `needs` from a capture, or the plan crate's refusal.
pub fn frames_with(
    capture: &Capture,
    needs: FrameNeeds,
    limits: &SourceLimits,
) -> Result<Frames, SourceRefusal> {
    let bytes = routing_projection(capture);
    let projection = Projection::parse(&bytes, row_identity(capture), limits)?;
    projection.frames(needs)
}

/// A refusal's stored name: what the chain record's `refused_reason` holds.
/// No comment id: the refusals carry none.
pub fn refusal_name(refusal: &SourceRefusal) -> String {
    let key = |k: &Key| k.name();
    match refusal {
        SourceRefusal::TooLarge { what } => format!("too_large:{}", limit_name(*what)),
        SourceRefusal::Malformed { key: k } => format!("malformed:{}", key(k)),
        SourceRefusal::DuplicateKey { key: k } => format!("duplicate_key:{}", key(k)),
        SourceRefusal::Missing { key: k } => format!("missing:{}", key(k)),
        SourceRefusal::SeenBelowVotes => "seen_below_votes".into(),
        SourceRefusal::SeenAboveMembers => "seen_above_members".into(),
        SourceRefusal::CountOverflow => "count_overflow".into(),
        SourceRefusal::EmptyGroup => "empty_group".into(),
        SourceRefusal::ExtremityLengthMismatch => "extremity_length_mismatch".into(),
        SourceRefusal::DuplicateComment { key: k } => format!("duplicate_comment:{}", key(k)),
        SourceRefusal::InvalidExtremity => "invalid_extremity".into(),
        SourceRefusal::UnknownBaseCluster => "unknown_base_cluster".into(),
        SourceRefusal::BaseClusterInTwoGroups => "base_cluster_in_two_groups".into(),
        SourceRefusal::MembersMismatch => "members_mismatch".into(),
        SourceRefusal::ArrayPriorities => "array_priorities".into(),
    }
}

fn limit_name(limit: Limit) -> &'static str {
    match limit {
        Limit::Bytes => "bytes",
        Limit::Depth => "depth",
        Limit::Comments => "comments",
        Limit::Groups => "groups",
        Limit::Cells => "cells",
        Limit::Memberships => "memberships",
        Limit::Reservation => "reservation",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document's projection as the capture statement builds it, with
    /// every field consistent: one group of three participants in one base
    /// cluster, three comments.
    fn capture_of(edit: impl FnOnce(&mut Value)) -> Capture {
        let mut p = json!({
            "mod-out": [7],
            "meta-tids": [1],
            "in-conv": [11, 12, 15],
            "tids": [3, 7, 1],
            "pca": {"center": [0.25, 0.5], "comps": [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    "comment-extremity": [0.5, 0.0, 1.25]},
            "base-clusters": {"x": [0.5], "y": [-0.5], "id": [0], "count": [3],
                              "members": [[11, 12, 15]]},
            "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
            "user-vote-counts": {"11": 2, "12": 1, "15": 3},
            "votes-base": null,
            "repness": {"0": []},
            "consensus": {"agree": [], "disagree": []},
            "comment-priorities": {"3": 1.5, "7": 0.25, "1": 2.0},
            "group-votes": {"0": {"n-members": 3, "votes": {
                "3": {"A": 1, "D": 1, "S": 3},
                "7": {"A": 0, "D": 0, "S": 1},
                "1": {"A": 2, "D": 0, "S": 2}}}}
        });
        edit(&mut p);
        match Capture::from_row(
            5,
            "prod",
            41,
            1_700_000_000_123,
            9,
            Some(77),
            &p.to_string(),
        ) {
            Ok(c) => c,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn the_routing_projection_is_the_seven_keys_with_extremity_alone() {
        let c = capture_of(|_| {});
        let text = String::from_utf8(routing_projection(&c)).unwrap_or_default();
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let keys: Vec<&str> = v
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let mut want = ROUTING_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys, want);
        assert_eq!(v["pca"], json!({"comment-extremity": [0.5, 0.0, 1.25]}));
        // Nothing of the participants' counts or the math steps' fields.
        for absent in [
            "in-conv",
            "user-vote-counts",
            "votes-base",
            "mod-out",
            "comps",
        ] {
            assert!(!text.contains(absent), "{absent}");
        }
        // The same capture gives the same bytes.
        assert_eq!(
            routing_projection(&c),
            routing_projection(&capture_of(|_| {}))
        );
    }

    #[test]
    fn a_capture_decodes_to_the_frames_its_rule_reads() {
        let c = capture_of(|_| {});
        let limits = SourceLimits::default();
        let stored = frames(&c, &RuleConfig::StoredWeights1, &limits);
        let stored = match stored {
            Ok(f) => f,
            Err(e) => panic!("{e:?}"),
        };
        assert!(stored.stored().is_some());
        assert_eq!(stored.stored_entries(), 3);
        assert!(stored.groups().is_none() && stored.extremity().is_none());
        let uniform = frames(&c, &RuleConfig::Uniform1, &limits);
        assert!(uniform.is_ok_and(|f| f.stored().is_none() && f.groups().is_none()));
        // Every frame, the group frame checked against both cluster lists.
        let all = frames_with(&c, FrameNeeds::all(), &limits);
        let all = match all {
            Ok(f) => f,
            Err(e) => panic!("{e:?}"),
        };
        assert!(all.groups().is_some() && all.extremity().is_some() && all.meta().is_some());
        assert_eq!(all.counts().groups, 1);
        assert_eq!(all.counts().cells, 3);
        // One source id for every rule: the update, not the rule.
        assert_eq!(stored.source(), all.source());
    }

    #[test]
    fn a_capture_the_plan_crate_refuses_has_a_stored_name() {
        let limits = SourceLimits::default();
        let array = capture_of(|p| p["comment-priorities"] = json!([1.0, 2.0]));
        let r = frames(&array, &RuleConfig::StoredWeights1, &limits);
        assert_eq!(
            r.err().map(|e| refusal_name(&e)).as_deref(),
            Some("array_priorities")
        );
        let no_votes = capture_of(|p| p["group-votes"] = Value::Null);
        let r = frames_with(&no_votes, FrameNeeds::all(), &limits);
        assert_eq!(
            r.err().map(|e| refusal_name(&e)).as_deref(),
            Some("missing:group-votes")
        );
        // A frame not needed is not read, so its key cannot refuse the read.
        assert!(frames(&no_votes, &RuleConfig::StoredWeights1, &limits).is_ok());
        let short = capture_of(|p| p["pca"]["comment-extremity"] = json!([0.5]));
        let r = frames_with(&short, FrameNeeds::all(), &limits);
        assert_eq!(
            r.err().map(|e| refusal_name(&e)).as_deref(),
            Some("extremity_length_mismatch")
        );
        let tiny = SourceLimits {
            max_bytes: 16,
            ..SourceLimits::default()
        };
        let r = frames(&capture_of(|_| {}), &RuleConfig::Uniform1, &tiny);
        assert_eq!(
            r.err().map(|e| refusal_name(&e)).as_deref(),
            Some("too_large:bytes")
        );
    }
}
