//! polis-pca-kmeans' `math-chain` with the further outputs of this crate
//! (`outputs`, below); with none asked for it writes the same bytes as
//! `math-chain` (tests/math_chain_legacy.rs).
//!
//! One update of the main math's chain, for the certification harness: the
//! fold, the PCA and the projections, the in-conversation set, the base and
//! group clusters, the silhouette and the k-smoother, in this crate's order.
//!
//! It reads one JSON document on standard input and writes one on standard
//! output. No database, no network, no files. The harness calls it once per
//! recorded update, in order, and hands each call the state the call before
//! it wrote.
//!
//! Input (`polis-math-chain/1`):
//!
//! ```json
//! {"format": "polis-math-chain/1",
//!  "source_agree": "+1",
//!  "votes": [[created_ms, pid, tid, vote], ...],
//!  "moderated_out": [tid, ...],
//!  "state": null}
//! ```
//!
//! `votes` is every vote up to this update, in the recording's time order.
//! `source_agree` declares the number agree takes in `votes` and is
//! required: `SOURCE_AGREE_EXPORT` for the public exports, `SOURCE_AGREE_WIRE`
//! for storage (the contracts file's two declarations). Each vote is
//! decoded by the contracts file's own conversion with that declared value;
//! a value outside agree, disagree and pass (or a null) is refused, and the
//! whole update fails: a vote is never skipped. `state` is null for the
//! first update and otherwise the `state` the previous update wrote.
//!
//! Output: `{"format": ..., "produced": [...], "blob": {...}, "state":
//! {...}}`. `blob` holds only what this chain computes, in the served
//! document's shape and axis: `n`, `n-cmts`, `tids` (column order),
//! `in-conv`, `pca` (`center` and `comps` only), `base-clusters` (folded:
//! `id`, `members`, `x`, `y`, `count`) and `group-clusters`. The served axis
//! is the Python engine's (`emit_axis`): the centre, the base clusters' `x`
//! and `y` and the group centres are multiplied by the axis factor (the
//! wire's agree value times the math's semantic agree, both from the
//! contracts file, through the library's `axis` module); the components
//! are written as computed. `state` holds the library's two stored forms
//! (`polis_pca_kmeans::state`, schema `polis-math-state/1`): `pca` and
//! `kmeans`, every float as its 64 bits, so a warm start gets its start
//! vectors back exactly.
//!
//! More outputs, only when asked: the input may carry `"outputs"`, a list
//! of any of `"tallies"`, `"comment-geometry"`, `"comment-priorities"` and
//! `"companions"` (each once), and, for the priorities, `"meta"`, the
//! meta comments' ids (none when absent). With no `outputs` (or an empty
//! list) the output is the one above, byte for byte. Each output asked for
//! adds, in the served document's shape and axis:
//!
//! - `tallies`: `group-votes` (the served copy), `group-aware-consensus`
//!   (group-informed consensus), `votes-base` and `user-vote-counts`
//!   (`polis_math_outputs::tallies`, on the matrix before moderation);
//! - `comment-geometry`: `pca.comment-projection` (component-major, served
//!   axis) and `pca.comment-extremity` (`pca::project_comments`);
//! - `comment-priorities`: `comment-priorities`, left out when there is
//!   none, as the engine leaves it out (`polis_math_outputs::priorities`). Its
//!   "previous group votes" are the priorities' copy of the update before,
//!   carried in `state` under `comment-priorities-previous` (integers only;
//!   null until an update has computed priorities; kept as it was when an
//!   update computes none, as the engine keeps it);
//! - `companions`: a top-level `companions` object (not in `blob`: the
//!   engine writes them as their own documents) holding `bidToPid` and
//!   `ptptstats` (`polis_math_outputs::companions`; `ptptstats` is `{}`
//!   when it has no row, as the engine writes it).
//!
//! `produced` then lists the seven keys above, followed by the blob keys
//! added (`pca.comment-projection` and `pca.comment-extremity` as dotted
//! paths). The vote values are read exactly as above; no output reads a
//! stored sign.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

use polis_math_outputs::comment_geometry::project_comments;
use polis_math_outputs::companions::{BidToPid, PTPTSTATS_KEYS, Ptptstats, bid_to_pid, ptptstats};
use polis_math_outputs::priorities::comment_priorities_of;
use polis_math_outputs::raw::fold_raw;
use polis_math_outputs::tallies::{Ads, GroupVotes, tallies};
#[cfg(test)]
use polis_pca_kmeans::axis::axis_factor;
use polis_pca_kmeans::axis::{emit_axis, emit_point};
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, Point, kmeans_update, vote_counts_before_moderation,
};
use polis_pca_kmeans::repness::GroupId;
use polis_pca_kmeans::state::{
    PcaOutput, cold_kmeans, read_kmeans, read_pca, write_kmeans, write_pca,
};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, Vote, fold, pca, project};
use serde_json::{Value, json};

const FORMAT: &str = "polis-math-chain/1";

/// The keys of the served document this chain computes.
const PRODUCED: [&str; 7] = [
    "n",
    "n-cmts",
    "tids",
    "in-conv",
    "pca",
    "base-clusters",
    "group-clusters",
];

/// The outputs an input may ask for, in the order `produced` lists them.
const OUTPUTS: [&str; 4] = [
    "tallies",
    "comment-geometry",
    "comment-priorities",
    "companions",
];

/// The blob keys each output adds (`companions` adds none: it is written
/// beside the blob).
const TALLY_KEYS: [&str; 4] = [
    "group-votes",
    "group-aware-consensus",
    "votes-base",
    "user-vote-counts",
];
const GEOMETRY_KEYS: [&str; 2] = ["pca.comment-projection", "pca.comment-extremity"];
const PRIORITY_KEYS: [&str; 1] = ["comment-priorities"];

/// The state key carrying the priorities' copy of the group votes.
const PREVIOUS_KEY: &str = "comment-priorities-previous";

type Fallible<T> = Result<T, String>;

/// Which of the further outputs the input asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Asked {
    tallies: bool,
    geometry: bool,
    priorities: bool,
    companions: bool,
}

impl Asked {
    fn read(doc: &Value) -> Fallible<Self> {
        let mut asked = Self::default();
        let names = match doc.get("outputs") {
            None | Some(Value::Null) => return Ok(asked),
            Some(Value::Array(names)) => names,
            Some(_) => return Err("outputs must be a list".into()),
        };
        for name in names {
            let flag = match name.as_str() {
                Some("tallies") => &mut asked.tallies,
                Some("comment-geometry") => &mut asked.geometry,
                Some("comment-priorities") => &mut asked.priorities,
                Some("companions") => &mut asked.companions,
                _ => return Err(format!("outputs: {name} is not one of {OUTPUTS:?}")),
            };
            if *flag {
                return Err(format!("outputs: {name} is named twice"));
            }
            *flag = true;
        }
        Ok(asked)
    }

    fn any(self) -> bool {
        self.tallies || self.geometry || self.priorities || self.companions
    }

    /// `produced`: the seven, then the blob keys asked for.
    fn produced(self) -> Vec<&'static str> {
        let mut keys = PRODUCED.to_vec();
        if self.tallies {
            keys.extend(TALLY_KEYS);
        }
        if self.geometry {
            keys.extend(GEOMETRY_KEYS);
        }
        if self.priorities {
            keys.extend(PRIORITY_KEYS);
        }
        keys
    }
}

fn main() {
    let mut text = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut text) {
        fail(&format!("standard input: {e}"));
    }
    match run(&text) {
        Ok(out) => {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{out}").is_err() {
                fail("standard output");
            }
        }
        Err(e) => fail(&e),
    }
}

fn fail(reason: &str) -> ! {
    eprintln!("math-chain: refused: {reason}");
    std::process::exit(2)
}

fn run(text: &str) -> Fallible<Value> {
    let doc: Value = serde_json::from_str(text).map_err(|e| format!("input is not JSON: {e}"))?;
    if doc.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(format!("input format must be {FORMAT}"));
    }
    let convention = declared(&doc)?;
    let votes = decode_votes(&doc, convention)?;
    let moderated_out: BTreeSet<Tid> = array(&doc, "moderated_out")?
        .iter()
        .map(|v| int32(v, "moderated_out").map(Tid))
        .collect::<Fallible<_>>()?;
    let carried = match doc.get("state") {
        None | Some(Value::Null) => Carried::default(),
        Some(state) => Carried::read(state)?,
    };
    let asked = Asked::read(&doc)?;

    // The matrix before moderation, only when a further output is asked
    // for; its moderated matrix equals the fold's (`RawMatrix::moderated`).
    let raw = asked.any().then(|| fold_raw(&carried.pca.order, &votes));
    let matrix = match &raw {
        Some(raw) => raw.moderated(&moderated_out),
        None => fold(&carried.pca.order, &votes, &moderated_out),
    };
    let this_pca = pca(&matrix, &carried.pca.pca.comps);
    let proj: Vec<(Pid, Point)> = matrix
        .rows()
        .iter()
        .copied()
        .zip(project(&matrix, &this_pca))
        .collect();
    // Before moderation, from the votes: never from the matrix the PCA read.
    let counts = vote_counts_before_moderation(matrix.rows(), &votes);
    let out = kmeans_update(
        &KmeansInput {
            proj: &proj,
            vote_counts: &counts,
            n_comments: matrix.n_cols(),
        },
        &carried.kmeans.state,
    );

    let mut blob = json!({
        "n": matrix.n_rows(),
        "n-cmts": matrix.n_cols(),
        "tids": matrix.cols().iter().map(|t| t.0).collect::<Vec<_>>(),
        "in-conv": out.state.in_conv.iter().map(|p| p.0).collect::<Vec<_>>(),
        "pca": {
            "center": this_pca.center.iter().map(|c| emit_axis(*c)).collect::<Vec<_>>(),
            "comps": this_pca.comps,
        },
        "base-clusters": {
            "id": out.state.base_clusters.iter().map(|c| c.id).collect::<Vec<_>>(),
            "members": out.state.base_clusters.iter()
                .map(|c| c.members.iter().map(|p| p.0).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "x": out.state.base_clusters.iter().map(|c| emit_axis(c.center[0])).collect::<Vec<_>>(),
            "y": out.state.base_clusters.iter().map(|c| emit_axis(c.center[1])).collect::<Vec<_>>(),
            "count": out.state.base_clusters.iter().map(|c| c.members.len()).collect::<Vec<_>>(),
        },
        "group-clusters": out.group_clusters.iter().map(|g| json!({
            "id": g.id,
            "members": g.members,
            "center": emit_point(g.center),
        })).collect::<Vec<_>>(),
    });
    let mut further = None;
    if let Some(raw) = &raw {
        further = Some(further_outputs(
            asked,
            &Inputs {
                raw,
                matrix: &matrix,
                pca: &this_pca,
                proj: &proj,
                kmeans: &out,
                meta: &meta_tids(&doc)?,
                previous: previous_priority_votes(doc.get("state"))?,
            },
            &mut blob,
        )?);
    }
    let chosen_k = out.chosen_k;
    let next = Carried {
        pca: PcaOutput {
            pca: this_pca,
            order: matrix.into_order(),
        },
        kmeans: out,
    };
    let mut state = next.write()?;
    let Some(further) = further else {
        return Ok(json!({
            "format": FORMAT,
            "produced": PRODUCED,
            "blob": blob,
            "state": state,
            "chosen_k": chosen_k,
        }));
    };
    if asked.priorities {
        state[PREVIOUS_KEY] = further
            .previous
            .as_ref()
            .map_or(Value::Null, write_group_votes_exact);
    }
    let mut result = json!({
        "format": FORMAT,
        "produced": asked.produced(),
        "blob": blob,
        "state": state,
        "chosen_k": chosen_k,
    });
    if let Some(companions) = further.companions {
        result["companions"] = companions;
    }
    Ok(result)
}

/// What the further outputs are computed from.
struct Inputs<'a> {
    raw: &'a polis_math_outputs::raw::RawMatrix,
    matrix: &'a polis_pca_kmeans::Matrix,
    pca: &'a polis_pca_kmeans::Pca,
    proj: &'a [(Pid, Point)],
    kmeans: &'a KmeansOutput,
    meta: &'a BTreeSet<Tid>,
    /// The priorities' copy of the group votes the update before kept.
    previous: Option<BTreeMap<GroupId, GroupVotes>>,
}

/// What the further outputs give besides the blob keys.
struct Further {
    /// The priorities' copy to carry to the next update.
    previous: Option<BTreeMap<GroupId, GroupVotes>>,
    companions: Option<Value>,
}

/// Computes what `asked` names and writes its blob keys into `blob`. The
/// tallies are computed whenever the priorities or the companions need them
/// (the priorities' copy, the user vote counts), written only when asked.
fn further_outputs(asked: Asked, inputs: &Inputs, blob: &mut Value) -> Fallible<Further> {
    let tallies = tallies(inputs.raw, inputs.kmeans).map_err(|e| format!("tallies: {e}"))?;
    if asked.tallies {
        blob["group-votes"] = write_group_votes(&tallies.group_votes);
        blob["group-aware-consensus"] = Value::Object(
            tallies
                .gac
                .iter()
                .map(|(t, v)| (t.0.to_string(), Value::from(*v)))
                .collect(),
        );
        blob["votes-base"] = Value::Object(
            tallies
                .votes_base
                .iter()
                .map(|(t, b)| {
                    (
                        t.0.to_string(),
                        json!({"A": b.agree, "D": b.disagree, "S": b.seen}),
                    )
                })
                .collect(),
        );
        blob["user-vote-counts"] = Value::Object(
            tallies
                .user_vote_counts
                .iter()
                .map(|(p, n)| (p.0.to_string(), Value::from(*n)))
                .collect(),
        );
    }
    let mut previous = inputs.previous.clone();
    if asked.geometry || asked.priorities {
        let geometry =
            project_comments(inputs.pca).map_err(|e| format!("comment geometry: {e:?}"))?;
        if asked.geometry {
            blob["pca"]["comment-projection"] = json!(geometry.served_projection());
            blob["pca"]["comment-extremity"] = json!(geometry.extremity);
        }
        if asked.priorities {
            let priorities = comment_priorities_of(
                inputs.previous.as_ref(),
                &geometry.extremity,
                inputs.meta,
                inputs.matrix.cols(),
                inputs.matrix.n_rows(),
            );
            if let Some(values) = priorities.written() {
                blob["comment-priorities"] = Value::Object(
                    values
                        .iter()
                        .map(|(t, v)| (t.0.to_string(), Value::from(*v)))
                        .collect(),
                );
            }
            if priorities.keeps_this_update_s_group_votes() {
                previous = Some(tallies.priority_group_votes.clone());
            }
        }
    }
    let companions = if asked.companions {
        let stats = ptptstats(inputs.proj, inputs.kmeans, &tallies.user_vote_counts)
            .map_err(|e| format!("ptptstats: {e}"))?;
        Some(json!({
            "bidToPid": write_bid_to_pid(&bid_to_pid(inputs.kmeans)),
            "ptptstats": write_ptptstats(&stats),
        }))
    } else {
        None
    };
    Ok(Further {
        previous,
        companions,
    })
}

/// The served `group-votes`: `{"<gid>": {"n-members": n, "votes": {"<tid>":
/// {"A": a, "D": d, "S": s}}}}`.
fn write_group_votes(groups: &BTreeMap<GroupId, GroupVotes>) -> Value {
    Value::Object(
        groups
            .iter()
            .map(|(gid, g)| {
                let votes: serde_json::Map<String, Value> = g
                    .votes
                    .iter()
                    .map(|(t, a)| {
                        (
                            t.0.to_string(),
                            json!({"A": a.agree, "D": a.disagree, "S": a.seen}),
                        )
                    })
                    .collect();
                (
                    gid.to_string(),
                    json!({"n-members": g.n_members, "votes": votes}),
                )
            })
            .collect(),
    )
}

/// The priorities' copy as the state carries it: `[[gid, n_members, [[tid,
/// A, D, S], ...]], ...]`, every value an integer, groups and comments in
/// ascending id.
fn write_group_votes_exact(groups: &BTreeMap<GroupId, GroupVotes>) -> Value {
    Value::Array(
        groups
            .iter()
            .map(|(gid, g)| {
                let votes: Vec<Value> = g
                    .votes
                    .iter()
                    .map(|(t, a)| json!([t.0, a.agree, a.disagree, a.seen]))
                    .collect();
                json!([gid, g.n_members, votes])
            })
            .collect(),
    )
}

/// The state's `comment-priorities-previous`, read back: absent or null is
/// none (a first update, or a state written without the priorities).
fn previous_priority_votes(
    state: Option<&Value>,
) -> Fallible<Option<BTreeMap<GroupId, GroupVotes>>> {
    let what = || format!("state.{PREVIOUS_KEY} is not [[gid, n, [[tid, A, D, S], ...]], ...]");
    let groups = match state.and_then(|s| s.get(PREVIOUS_KEY)) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(groups)) => groups,
        Some(_) => return Err(what()),
    };
    let count = |v: &Value| v.as_u64().ok_or_else(what);
    let mut out = BTreeMap::new();
    for g in groups {
        let parts = g.as_array().filter(|p| p.len() == 3).ok_or_else(what)?;
        let gid: GroupId = parts[0].as_i64().ok_or_else(what)?;
        let n_members = usize::try_from(count(&parts[1])?).map_err(|_| what())?;
        let mut votes = BTreeMap::new();
        for e in parts[2].as_array().ok_or_else(what)? {
            let e = e.as_array().filter(|e| e.len() == 4).ok_or_else(what)?;
            let ads = Ads {
                agree: count(&e[1])?,
                disagree: count(&e[2])?,
                seen: count(&e[3])?,
            };
            if votes.insert(Tid(int32(&e[0], "tid")?), ads).is_some() {
                return Err(what());
            }
        }
        if out.insert(gid, GroupVotes { n_members, votes }).is_some() {
            return Err(what());
        }
    }
    Ok(Some(out))
}

/// The input's `meta`: the meta comments' ids, none when absent.
fn meta_tids(doc: &Value) -> Fallible<BTreeSet<Tid>> {
    match doc.get("meta") {
        None | Some(Value::Null) => Ok(BTreeSet::new()),
        Some(_) => array(doc, "meta")?
            .iter()
            .map(|v| int32(v, "meta").map(Tid))
            .collect(),
    }
}

fn write_bid_to_pid(bid_to_pid: &BidToPid) -> Value {
    json!(
        bid_to_pid
            .0
            .iter()
            .map(|members| members.iter().map(|p| p.0).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    )
}

/// `ptptstats` columnar, under the engine's keys; `{}` when it has no row.
fn write_ptptstats(stats: &Ptptstats) -> Value {
    if stats.is_empty() {
        return json!({});
    }
    let columns: [Value; 6] = [
        json!(stats.pid.iter().map(|p| p.0).collect::<Vec<_>>()),
        json!(stats.gid),
        json!(stats.n_votes),
        json!(stats.centricness),
        json!(stats.coreness),
        json!(stats.extremeness),
    ];
    Value::Object(
        PTPTSTATS_KEYS
            .iter()
            .map(|k| (*k).to_string())
            .zip(columns)
            .collect(),
    )
}

/// The declared number agree takes in the input's votes: one of the two the
/// contracts file names, never a default.
fn declared(doc: &Value) -> Fallible<StorageConvention> {
    let source = doc
        .get("source_agree")
        .and_then(Value::as_str)
        .ok_or("source_agree is required (+1 for an export, -1 for storage)")?;
    if source != SOURCE_AGREE_EXPORT && source != SOURCE_AGREE_WIRE {
        return Err(format!("source_agree {source:?} is neither +1 nor -1"));
    }
    let agree = source
        .parse::<i32>()
        .map_err(|_| format!("source_agree {source:?} is not a number"))?;
    Ok(StorageConvention { agree })
}

fn decode_votes(doc: &Value, convention: StorageConvention) -> Fallible<Vec<Vote>> {
    array(doc, "votes")?
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let cells = row
                .as_array()
                .filter(|c| c.len() == 4)
                .ok_or_else(|| format!("vote {i} is not [created, pid, tid, vote]"))?;
            let created = cells[0]
                .as_i64()
                .ok_or_else(|| format!("vote {i}: created is not an integer"))?;
            let raw = match &cells[3] {
                Value::Null => None,
                v => Some(int32(v, "vote")?),
            };
            let choice = convention.decode(raw).ok_or_else(|| {
                format!("vote {i}: {raw:?} is not agree, disagree or pass under the declaration")
            })?;
            Ok(Vote {
                pid: Pid(int32(&cells[1], "pid")?),
                tid: Tid(int32(&cells[2], "tid")?),
                choice,
                created,
            })
        })
        .collect()
}

fn array<'a>(doc: &'a Value, key: &str) -> Fallible<&'a Vec<Value>> {
    doc.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{key} must be an array"))
}

fn int32(v: &Value, what: &str) -> Fallible<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .ok_or_else(|| format!("{what} {v} is not a 32-bit integer"))
}

/// Everything one update hands the next, in the library's stored form
/// (`polis_pca_kmeans::state`): the PCA step's output (the fold's order, the
/// centre and the components, the next start vectors) and the k-means
/// step's output (its state, silhouettes and chosen k). The state the
/// binary writes holds the two stored forms as JSON values; every float in
/// them is its 64 bits, so a warm start gets its start vectors back exactly.
struct Carried {
    pca: PcaOutput,
    kmeans: KmeansOutput,
}

impl Default for Carried {
    fn default() -> Self {
        Self {
            pca: PcaOutput::cold(),
            kmeans: cold_kmeans(),
        }
    }
}

fn stored(bytes: Fallible<Vec<u8>>) -> Fallible<Value> {
    serde_json::from_slice(&bytes?).map_err(|e| format!("state: {e}"))
}

fn unstored(state: &Value, key: &str) -> Fallible<Vec<u8>> {
    let value = state
        .get(key)
        .ok_or_else(|| format!("state.{key} is missing"))?;
    serde_json::to_vec(value).map_err(|e| format!("state.{key}: {e}"))
}

impl Carried {
    fn write(&self) -> Fallible<Value> {
        Ok(json!({
            "pca": stored(write_pca(&self.pca).map_err(|e| e.to_string()))?,
            "kmeans": stored(write_kmeans(&self.kmeans).map_err(|e| e.to_string()))?,
        }))
    }

    fn read(state: &Value) -> Fallible<Self> {
        Ok(Self {
            pca: read_pca(&unstored(state, "pca")?).map_err(|e| e.to_string())?,
            kmeans: read_kmeans(&unstored(state, "kmeans")?).map_err(|e| e.to_string())?,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    fn input(source: Option<&str>, votes: Value, state: Value) -> String {
        let mut doc =
            json!({"format": FORMAT, "votes": votes, "moderated_out": [], "state": state});
        if let Some(s) = source {
            doc["source_agree"] = Value::from(s);
        }
        doc.to_string()
    }

    fn votes() -> Value {
        let mut rows = vec![];
        let mut t = 0;
        for pid in 0..12 {
            for tid in 0..8 {
                t += 1;
                // An export value: +1, -1 or 0, varied by participant.
                let v = [1, -1, 0][((pid * 7 + tid * 3) % 5 % 3) as usize];
                rows.push(json!([t, pid, tid, v]));
            }
        }
        Value::Array(rows)
    }

    #[test]
    fn a_missing_or_unknown_declaration_is_refused() {
        assert!(run(&input(None, votes(), Value::Null)).is_err());
        assert!(run(&input(Some("1"), votes(), Value::Null)).is_err());
        assert!(run(&input(Some("+1"), votes(), Value::Null)).is_ok());
    }

    #[test]
    fn a_vote_outside_the_three_choices_is_refused_never_skipped() {
        for bad in [json!(2), json!(-2), Value::Null] {
            let mut rows = votes();
            rows.as_array_mut().unwrap().push(json!([1000, 1, 1, bad]));
            assert!(run(&input(Some("+1"), rows, Value::Null)).is_err());
        }
    }

    #[test]
    fn the_axis_is_the_served_one() {
        assert_eq!(axis_factor(), -1.0);
    }

    #[test]
    fn a_declared_flip_mirrors_the_centre_and_keeps_the_groups() {
        let export = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let wire = run(&input(Some(SOURCE_AGREE_WIRE), votes(), Value::Null)).unwrap();
        let centre = |d: &Value| d["blob"]["pca"]["center"].as_array().unwrap().clone();
        for (a, b) in centre(&export).iter().zip(centre(&wire)) {
            assert_eq!(a.as_f64().unwrap(), -b.as_f64().unwrap());
        }
        assert_eq!(export["blob"]["in-conv"], wire["blob"]["in-conv"]);
    }

    const ALL: [&str; 4] = OUTPUTS;

    fn asking(outputs: &[&str], meta: &[i32], state: Value) -> String {
        let mut doc: Value = serde_json::from_str(&input(Some("+1"), votes(), state)).unwrap();
        doc["outputs"] = json!(outputs);
        doc["meta"] = json!(meta);
        doc.to_string()
    }

    #[test]
    fn with_no_further_output_asked_for_the_output_is_unchanged() {
        let plain = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let empty = run(&asking(&[], &[], Value::Null)).unwrap();
        assert_eq!(plain.to_string(), empty.to_string());
        let keys: Vec<&str> = plain
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["blob", "chosen_k", "format", "produced", "state"]);
        assert_eq!(plain["produced"], json!(PRODUCED));
        let state: Vec<&str> = plain["state"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(state, ["kmeans", "pca"]);
        let pca: Vec<&str> = plain["blob"]["pca"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(pca, ["center", "comps"]);
    }

    #[test]
    fn the_further_outputs_add_keys_and_change_none() {
        let plain = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let all = run(&asking(&ALL, &[], Value::Null)).unwrap();
        let mut blob = all["blob"].clone();
        for key in TALLY_KEYS.iter().chain(&PRIORITY_KEYS) {
            assert!(
                blob.as_object_mut().unwrap().remove(*key).is_some(),
                "{key}"
            );
        }
        for key in ["comment-projection", "comment-extremity"] {
            assert!(
                blob["pca"].as_object_mut().unwrap().remove(key).is_some(),
                "{key}"
            );
        }
        assert_eq!(blob, plain["blob"]);
        assert_eq!(all["state"]["pca"], plain["state"]["pca"]);
        assert_eq!(all["state"]["kmeans"], plain["state"]["kmeans"]);
        assert_eq!(all["chosen_k"], plain["chosen_k"]);
        let produced: Vec<&str> = all["produced"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let mut expected = PRODUCED.to_vec();
        expected.extend(
            TALLY_KEYS
                .iter()
                .chain(&GEOMETRY_KEYS)
                .chain(&PRIORITY_KEYS),
        );
        assert_eq!(produced, expected);
    }

    #[test]
    fn an_unknown_repeated_or_malformed_output_is_refused() {
        assert!(run(&asking(&["repness"], &[], Value::Null)).is_err());
        assert!(run(&asking(&["tallies", "tallies"], &[], Value::Null)).is_err());
        let mut doc: Value =
            serde_json::from_str(&input(Some("+1"), votes(), Value::Null)).unwrap();
        doc["outputs"] = json!("tallies");
        assert!(run(&doc.to_string()).is_err());
        doc["outputs"] = json!(["comment-priorities"]);
        doc["meta"] = json!([1.5]);
        assert!(run(&doc.to_string()).is_err());
    }

    #[test]
    fn the_tallies_count_every_vote_once() {
        let all = run(&asking(&["tallies"], &[], Value::Null)).unwrap();
        let blob = &all["blob"];
        // 12 participants each voted on all 8 comments.
        let counts = blob["user-vote-counts"].as_object().unwrap();
        assert_eq!(counts.len(), 12);
        assert!(counts.values().all(|n| n.as_u64() == Some(8)));
        let seen: u64 = blob["votes-base"]
            .as_object()
            .unwrap()
            .values()
            .flat_map(|b| {
                b["S"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|s| s.as_u64().unwrap())
            })
            .sum();
        let in_clusters: u64 = blob["base-clusters"]["count"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_u64().unwrap())
            .sum();
        assert_eq!(seen, in_clusters * 8);
        assert_eq!(
            blob["group-aware-consensus"].as_object().unwrap().len(),
            if blob["group-votes"].as_object().unwrap().is_empty() {
                0
            } else {
                8
            }
        );
        assert!(all.get("companions").is_none());
        assert!(all["state"].get(PREVIOUS_KEY).is_none());
    }

    #[test]
    fn the_priorities_carry_their_copy_and_a_meta_comment_is_49() {
        let first = run(&asking(&["comment-priorities"], &[3], Value::Null)).unwrap();
        let priorities = first["blob"]["comment-priorities"].as_object().unwrap();
        assert_eq!(priorities.len(), 8);
        assert_eq!(priorities["3"].as_f64(), Some(49.0));
        // The first update reads no previous votes, and keeps this update's.
        let carried = previous_priority_votes(Some(&first["state"]))
            .unwrap()
            .unwrap();
        assert_eq!(
            write_group_votes_exact(&carried),
            first["state"][PREVIOUS_KEY]
        );
        assert!(!carried.is_empty());
        // The second update reads them: the same votes, now seen.
        let second = run(&asking(
            &["comment-priorities"],
            &[],
            first["state"].clone(),
        ))
        .unwrap();
        let again = second["blob"]["comment-priorities"].as_object().unwrap();
        assert_ne!(priorities["0"], again["0"]);
        assert!(previous_priority_votes(None).unwrap().is_none());
        let broken = json!({PREVIOUS_KEY: [[0, 1, [[0, 1, 0]]]]});
        assert!(previous_priority_votes(Some(&broken)).is_err());
    }

    #[test]
    fn the_companions_follow_the_clusters() {
        let all = run(&asking(&["companions"], &[], Value::Null)).unwrap();
        let ids = all["blob"]["base-clusters"]["members"].clone();
        assert_eq!(all["companions"]["bidToPid"], ids);
        let stats = all["companions"]["ptptstats"].as_object().unwrap();
        let keys: BTreeSet<&str> = stats.keys().map(String::as_str).collect();
        assert_eq!(keys, PTPTSTATS_KEYS.into_iter().collect());
        let n = stats["pid"].as_array().unwrap().len();
        assert!(n > 0);
        assert!(
            PTPTSTATS_KEYS
                .iter()
                .all(|k| stats[*k].as_array().unwrap().len() == n)
        );
        assert!(all["blob"].get("group-votes").is_none());
    }

    #[test]
    fn the_carried_state_round_trips_to_the_bit() {
        let first = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let state = Carried::read(&first["state"]).unwrap();
        assert_eq!(state.write().unwrap(), first["state"]);
        let second = run(&input(Some("+1"), votes(), first["state"].clone())).unwrap();
        assert_eq!(second["format"], FORMAT);
    }
}
