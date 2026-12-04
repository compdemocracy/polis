//! The stored form of the representativeness step's output: what
//! [`crate::repness::repness`] returns (each group's list, one row per
//! group and comment, the consensus lists, and the comment order), in the
//! same schema as the PCA and k-means outputs ([`super::SCHEMA`], step
//! `"repness"`), with the same promises: deterministic bytes (the fields in
//! the order the wire types below declare them, every list in the order
//! the value holds it), every float as the unsigned 64-bit integer of its
//! bits, and refusals of another schema, the other steps, an unknown or a
//! missing field and of values that break the rules below, on writing and
//! on reading alike.
//!
//! Nothing here recomputes anything: the stored form is the value, so a job
//! that reads it back gets exactly what the step computed. The served
//! shape (`Repness::to_document`) is made from the value at the boundary
//! that serves it.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{SCHEMA, StateError, malformed, probe, to_bytes, unique};
use crate::Tid;
use crate::repness::{
    CONSENSUS_CAP, CommentRepness, CommentStats, Consensus, ConsensusEntry, GroupId, REP_CAP,
    RepEntry, Repness, Side,
};

/// The step name of a stored representativeness output.
pub const STEP_REPNESS: &str = "repness";

/// The fields every stored representativeness output has, in their order.
pub(super) const FIELDS: [&str; 6] = [
    "schema",
    "step",
    "comment_ids",
    "groups",
    "comment_repness",
    "consensus",
];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepnessWire {
    schema: String,
    step: String,
    comment_ids: Vec<i32>,
    groups: Vec<GroupWire>,
    /// None when there are no groups (the engine then writes no
    /// `comment_repness`); always written, as null then.
    comment_repness: Option<Vec<CommentRepnessWire>>,
    consensus: ConsensusWire,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupWire {
    id: GroupId,
    entries: Vec<EntryWire>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryWire {
    tid: i32,
    group_id: GroupId,
    na: u64,
    nd: u64,
    ns: u64,
    pa: u64,
    pd: u64,
    pat: u64,
    pdt: u64,
    ra: u64,
    rd: u64,
    rat: u64,
    rdt: u64,
    agree_metric: u64,
    disagree_metric: u64,
    repful: String,
    best_agree: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommentRepnessWire {
    tid: i32,
    gid: GroupId,
    repness: u64,
    pa: u64,
    pd: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsensusWire {
    agree: Vec<ConsensusEntryWire>,
    disagree: Vec<ConsensusEntryWire>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsensusEntryWire {
    tid: i32,
    n_success: u64,
    n_trials: u64,
    p_success: u64,
    p_test: u64,
}

fn side(name: &str) -> Result<Side, StateError> {
    match name {
        "agree" => Ok(Side::Agree),
        "disagree" => Ok(Side::Disagree),
        other => Err(malformed(format!(
            "a representativeness side {other:?}; only \"agree\" or \"disagree\""
        ))),
    }
}

/// The rules a representativeness output keeps, checked on writing and on
/// reading: the comment order names each comment once; each group once;
/// each entry belongs to its group, names a comment of the order once in
/// its group, and a group has at most `REP_CAP` entries and one best-agree
/// entry; the rows per group and comment exist exactly when there are
/// groups, name a group and a comment that are there, and name each (group,
/// comment) pair once; consensus lists
/// hold at most `CONSENSUS_CAP` comments of the order, each once, and are
/// empty when there are no groups.
fn check_repness(out: &Repness) -> Result<(), StateError> {
    unique(&out.comment_ids, "the comment order")?;
    let comments: BTreeSet<Tid> = out.comment_ids.iter().copied().collect();
    let ids: Vec<GroupId> = out.group_repness.iter().map(|(g, _)| *g).collect();
    unique(&ids, "the groups")?;
    for (g, entries) in &out.group_repness {
        if entries.len() > REP_CAP {
            return Err(malformed(format!(
                "group {g} has {} entries; at most {REP_CAP}",
                entries.len()
            )));
        }
        if entries.iter().filter(|e| e.best_agree).count() > 1 {
            return Err(malformed(format!("group {g} has two best-agree entries")));
        }
        let tids: Vec<Tid> = entries.iter().map(|e| e.stats.tid).collect();
        unique(&tids, &format!("group {g}'s entries"))?;
        for e in entries {
            if e.stats.group_id != *g {
                return Err(malformed(format!(
                    "an entry of group {} is in group {g}'s list",
                    e.stats.group_id
                )));
            }
            if !comments.contains(&e.stats.tid) {
                return Err(malformed(format!(
                    "group {g}'s entry names comment {}, which is not in the comment order",
                    e.stats.tid.0
                )));
            }
        }
    }
    match (&out.comment_repness, ids.is_empty()) {
        (None, false) => {
            return Err(malformed("groups without their rows per group and comment"));
        }
        (Some(_), true) => {
            return Err(malformed("rows per group and comment without a group"));
        }
        _ => {}
    }
    let mut pairs = BTreeSet::new();
    for row in out.comment_repness.iter().flatten() {
        if !ids.contains(&row.gid) || !comments.contains(&row.tid) {
            return Err(malformed(format!(
                "a row for group {} and comment {}, which are not both there",
                row.gid, row.tid.0
            )));
        }
        if !pairs.insert((row.gid, row.tid)) {
            return Err(malformed(format!(
                "two rows for group {} and comment {}",
                row.gid, row.tid.0
            )));
        }
    }
    let lists = [
        ("agree", &out.consensus.agree),
        ("disagree", &out.consensus.disagree),
    ];
    for (name, list) in lists {
        if list.len() > CONSENSUS_CAP {
            return Err(malformed(format!(
                "{} {name} consensus comments; at most {CONSENSUS_CAP}",
                list.len()
            )));
        }
        if ids.is_empty() && !list.is_empty() {
            return Err(malformed(format!("{name} consensus without a group")));
        }
        let tids: Vec<Tid> = list.iter().map(|e| e.tid).collect();
        unique(&tids, &format!("the {name} consensus"))?;
        if let Some(e) = list.iter().find(|e| !comments.contains(&e.tid)) {
            return Err(malformed(format!(
                "the {name} consensus names comment {}, which is not in the comment order",
                e.tid.0
            )));
        }
    }
    Ok(())
}

fn entry_wire(e: &RepEntry) -> EntryWire {
    let s = &e.stats;
    EntryWire {
        tid: s.tid.0,
        group_id: s.group_id,
        na: s.na,
        nd: s.nd,
        ns: s.ns,
        pa: s.pa.to_bits(),
        pd: s.pd.to_bits(),
        pat: s.pat.to_bits(),
        pdt: s.pdt.to_bits(),
        ra: s.ra.to_bits(),
        rd: s.rd.to_bits(),
        rat: s.rat.to_bits(),
        rdt: s.rdt.to_bits(),
        agree_metric: s.agree_metric.to_bits(),
        disagree_metric: s.disagree_metric.to_bits(),
        repful: s.repful.as_str().to_owned(),
        best_agree: e.best_agree,
    }
}

fn entry_from(w: EntryWire) -> Result<RepEntry, StateError> {
    Ok(RepEntry {
        stats: CommentStats {
            tid: Tid(w.tid),
            group_id: w.group_id,
            na: w.na,
            nd: w.nd,
            ns: w.ns,
            pa: f64::from_bits(w.pa),
            pd: f64::from_bits(w.pd),
            pat: f64::from_bits(w.pat),
            pdt: f64::from_bits(w.pdt),
            ra: f64::from_bits(w.ra),
            rd: f64::from_bits(w.rd),
            rat: f64::from_bits(w.rat),
            rdt: f64::from_bits(w.rdt),
            agree_metric: f64::from_bits(w.agree_metric),
            disagree_metric: f64::from_bits(w.disagree_metric),
            repful: side(&w.repful)?,
        },
        best_agree: w.best_agree,
    })
}

fn consensus_wire(list: &[ConsensusEntry]) -> Vec<ConsensusEntryWire> {
    list.iter()
        .map(|e| ConsensusEntryWire {
            tid: e.tid.0,
            n_success: e.n_success,
            n_trials: e.n_trials,
            p_success: e.p_success.to_bits(),
            p_test: e.p_test.to_bits(),
        })
        .collect()
}

fn consensus_from(list: Vec<ConsensusEntryWire>) -> Vec<ConsensusEntry> {
    list.into_iter()
        .map(|w| ConsensusEntry {
            tid: Tid(w.tid),
            n_success: w.n_success,
            n_trials: w.n_trials,
            p_success: f64::from_bits(w.p_success),
            p_test: f64::from_bits(w.p_test),
        })
        .collect()
}

/// The representativeness output's stored bytes.
pub fn write_repness(out: &Repness) -> Result<Vec<u8>, StateError> {
    check_repness(out)?;
    repness_bytes(out)
}

/// The bytes of a representativeness output, its rules not checked:
/// `write_repness` checks them first, and the tests make bytes that break
/// them with it.
fn repness_bytes(out: &Repness) -> Result<Vec<u8>, StateError> {
    to_bytes(&RepnessWire {
        schema: SCHEMA.to_owned(),
        step: STEP_REPNESS.to_owned(),
        comment_ids: out.comment_ids.iter().map(|t| t.0).collect(),
        groups: out
            .group_repness
            .iter()
            .map(|(g, entries)| GroupWire {
                id: *g,
                entries: entries.iter().map(entry_wire).collect(),
            })
            .collect(),
        comment_repness: out.comment_repness.as_ref().map(|rows| {
            rows.iter()
                .map(|r| CommentRepnessWire {
                    tid: r.tid.0,
                    gid: r.gid,
                    repness: r.repness.to_bits(),
                    pa: r.pa.to_bits(),
                    pd: r.pd.to_bits(),
                })
                .collect()
        }),
        consensus: ConsensusWire {
            agree: consensus_wire(&out.consensus.agree),
            disagree: consensus_wire(&out.consensus.disagree),
        },
    })
}

/// A representativeness output from its stored bytes, exactly as written.
pub fn read_repness(bytes: &[u8]) -> Result<Repness, StateError> {
    probe(bytes, STEP_REPNESS)?;
    let wire: RepnessWire = serde_json::from_slice(bytes).map_err(|e| malformed(e.to_string()))?;
    let group_repness = wire
        .groups
        .into_iter()
        .map(|g| {
            let entries = g
                .entries
                .into_iter()
                .map(entry_from)
                .collect::<Result<Vec<_>, _>>()?;
            Ok((g.id, entries))
        })
        .collect::<Result<Vec<_>, StateError>>()?;
    let out = Repness {
        comment_ids: wire.comment_ids.into_iter().map(Tid).collect(),
        group_repness,
        comment_repness: wire.comment_repness.map(|rows| {
            rows.into_iter()
                .map(|r| CommentRepness {
                    tid: Tid(r.tid),
                    gid: r.gid,
                    repness: f64::from_bits(r.repness),
                    pa: f64::from_bits(r.pa),
                    pd: f64::from_bits(r.pd),
                })
                .collect()
        }),
        consensus: Consensus {
            agree: consensus_from(wire.consensus.agree),
            disagree: consensus_from(wire.consensus.disagree),
        },
    };
    check_repness(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests;
