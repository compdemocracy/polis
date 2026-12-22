//! A routing capture to the routing plan's frames, through
//! `polis-routing-plan` (`Projection::parse`, then `frames`): a pure
//! function over the capture as stored. The run calls it; admission calls it
//! too, on the capture read back from the bytes it stores, so a capture the
//! plan crate refuses is recorded as the chain's refused capture instead of
//! being admitted.
//!
//! The capture holds only the seven keys the plan crate reads (`crate::capture`).
//! The frames hold comment ids, counts and extremities, never a participant:
//! `base-clusters` is read only for the plan crate's membership check, which
//! counts each base cluster's members and never reads one.
use crate::capture::RoutingCapture;
use polis_routing_plan::{
    FrameNeeds, Frames, Key, Limit, Projection, RowIdentity, RuleConfig, SourceLimits,
    SourceRefusal,
};

/// The row identity the plan crate names a read by: the conversation, the
/// label, the row's `math_tick` column and T. The database time is the
/// row's `modified` (0 when the row has none): it is not part of any id.
pub fn row_identity(capture: &RoutingCapture) -> RowIdentity {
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
    capture: &RoutingCapture,
    rule: &RuleConfig,
    limits: &SourceLimits,
) -> Result<Frames, SourceRefusal> {
    frames_with(capture, rule.needs(), limits)
}

/// The frames named by `needs` from a capture, or the plan crate's refusal.
pub fn frames_with(
    capture: &RoutingCapture,
    needs: FrameNeeds,
    limits: &SourceLimits,
) -> Result<Frames, SourceRefusal> {
    let bytes = capture.projection_bytes();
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
    use serde_json::{Value, json};

    /// A capture as the statement builds it, with every key consistent: one
    /// group of three participants in one base cluster (its members counted,
    /// never named), three comments.
    fn capture_of(edit: impl FnOnce(&mut Value)) -> RoutingCapture {
        let mut p = json!({
            "meta-tids": [1],
            "tids": [3, 7, 1],
            "pca": {"comment-extremity": [0.5, 0.0, 1.25]},
            "base-clusters": {"id": [0], "members": [[0, 0, 0]]},
            "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
            "comment-priorities": {"3": 1.5, "7": 0.25, "1": 2.0},
            "group-votes": {"0": {"n-members": 3, "votes": {
                "3": {"A": 1, "D": 1, "S": 3},
                "7": {"A": 0, "D": 0, "S": 1},
                "1": {"A": 2, "D": 0, "S": 2}}}}
        });
        edit(&mut p);
        match RoutingCapture::from_row(5, "prod", 41, 1_700_000_000_123, Some(77), &p.to_string()) {
            Ok(c) => c,
            Err(e) => panic!("{e}"),
        }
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
        // Every frame, the group frame checked against both cluster lists:
        // the members lists are counted, so zeros in place of ids pass.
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
        // The same capture read back from its stored bytes gives the same frames.
        let back = RoutingCapture::from_stored(&c.canonical_bytes());
        let back = match back {
            Ok(b) => b,
            Err(e) => panic!("{e}"),
        };
        let again = frames_with(&back, FrameNeeds::all(), &limits);
        assert!(again.is_ok_and(|f| f.source() == all.source()));
        // A member count that does not add up is still refused.
        let short = capture_of(|p| p["base-clusters"]["members"] = json!([[0, 0]]));
        let r = frames_with(&short, FrameNeeds::all(), &limits);
        assert_eq!(
            r.err().map(|e| refusal_name(&e)).as_deref(),
            Some("members_mismatch")
        );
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
