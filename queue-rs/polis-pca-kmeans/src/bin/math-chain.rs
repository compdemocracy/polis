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
//! contracts file); the components are written as computed. `state` holds
//! every float as its 64 bits, so a warm start gets its start vectors back
//! exactly.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};

use polis_pca_kmeans::kmeans::{
    BaseCluster, Cluster, ClusterId, GroupCluster, KmeansInput, KmeansState, Point, kmeans_update,
    vote_counts_before_moderation,
};
use polis_pca_kmeans::smoother::SmootherState;
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, SOURCE_AGREE_WIRE, StorageConvention};
use polis_pca_kmeans::{Order, Pid, Tid, Vote, VoteChoice, fold, pca, project};
use serde_json::{Map, Value, json};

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

type Fallible<T> = Result<T, String>;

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

    let matrix = fold(&carried.order, &votes, &moderated_out);
    let this_pca = pca(&matrix, &carried.comps);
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
        &carried.kmeans,
    );

    let axis = axis_factor();
    let blob = json!({
        "n": matrix.n_rows(),
        "n-cmts": matrix.n_cols(),
        "tids": matrix.cols().iter().map(|t| t.0).collect::<Vec<_>>(),
        "in-conv": out.state.in_conv.iter().map(|p| p.0).collect::<Vec<_>>(),
        "pca": {
            "center": this_pca.center.iter().map(|c| c * axis).collect::<Vec<_>>(),
            "comps": this_pca.comps,
        },
        "base-clusters": {
            "id": out.state.base_clusters.iter().map(|c| c.id).collect::<Vec<_>>(),
            "members": out.state.base_clusters.iter()
                .map(|c| c.members.iter().map(|p| p.0).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "x": out.state.base_clusters.iter().map(|c| c.center[0] * axis).collect::<Vec<_>>(),
            "y": out.state.base_clusters.iter().map(|c| c.center[1] * axis).collect::<Vec<_>>(),
            "count": out.state.base_clusters.iter().map(|c| c.members.len()).collect::<Vec<_>>(),
        },
        "group-clusters": out.group_clusters.iter().map(|g| json!({
            "id": g.id,
            "members": g.members,
            "center": [g.center[0] * axis, g.center[1] * axis],
        })).collect::<Vec<_>>(),
    });
    let next = Carried {
        order: matrix.into_order(),
        comps: this_pca.comps,
        kmeans: out.state,
    };
    Ok(json!({
        "format": FORMAT,
        "produced": PRODUCED,
        "blob": blob,
        "state": next.write(),
        "chosen_k": out.chosen_k,
    }))
}

/// The served axis: the wire's agree value times the math's semantic agree,
/// as the Python engine's `_axis_factor` makes it, both read from the
/// contracts file.
fn axis_factor() -> f64 {
    f64::from(VoteChoice::Agree.wire()) * VoteChoice::Agree.semantic_value()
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

fn int64(v: &Value, what: &str) -> Fallible<i64> {
    v.as_i64()
        .ok_or_else(|| format!("{what} {v} is not an integer"))
}

fn bits(x: f64) -> Value {
    Value::from(x.to_bits())
}

fn unbits(v: &Value, what: &str) -> Fallible<f64> {
    v.as_u64()
        .map(f64::from_bits)
        .ok_or_else(|| format!("{what} is not a float's bits"))
}

fn opt_k(v: Option<usize>) -> Value {
    v.map_or(Value::Null, Value::from)
}

fn read_opt_k(v: Option<&Value>, what: &str) -> Fallible<Option<usize>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|k| usize::try_from(k).ok())
            .map(Some)
            .ok_or_else(|| format!("{what} is not a k")),
    }
}

/// Everything one update hands the next: the fold's order, the PCA's
/// components (the next start vectors) and the k-means state.
#[derive(Default)]
struct Carried {
    order: Order,
    comps: Vec<Vec<f64>>,
    kmeans: KmeansState,
}

fn write_clusters<N>(cs: &[Cluster<N>], member: impl Fn(&N) -> Value) -> Value {
    Value::Array(
        cs.iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "members": c.members.iter().map(&member).collect::<Vec<_>>(),
                    "center": [bits(c.center[0]), bits(c.center[1])],
                })
            })
            .collect(),
    )
}

fn read_clusters<N>(
    v: Option<&Value>,
    what: &str,
    member: impl Fn(&Value) -> Fallible<N>,
) -> Fallible<Vec<Cluster<N>>> {
    v.and_then(Value::as_array)
        .ok_or_else(|| format!("{what} must be an array"))?
        .iter()
        .map(|c| {
            let center = c
                .get("center")
                .and_then(Value::as_array)
                .filter(|p| p.len() == 2)
                .ok_or_else(|| format!("{what}: a centre is not two floats"))?;
            Ok(Cluster {
                id: int64(c.get("id").unwrap_or(&Value::Null), "cluster id")?,
                members: c
                    .get("members")
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("{what}: members must be an array"))?
                    .iter()
                    .map(&member)
                    .collect::<Fallible<_>>()?,
                center: [unbits(&center[0], what)?, unbits(&center[1], what)?],
            })
        })
        .collect()
}

impl Carried {
    fn write(&self) -> Value {
        let groups: Map<String, Value> = self
            .kmeans
            .group_clusterings
            .iter()
            .map(|(k, cs)| (k.to_string(), write_clusters(cs, |m| Value::from(*m))))
            .collect();
        json!({
            "order": {
                "rows": self.order.rows.iter().map(|p| p.0).collect::<Vec<_>>(),
                "cols": self.order.cols.iter().map(|t| t.0).collect::<Vec<_>>(),
            },
            "comps": self.comps.iter()
                .map(|c| c.iter().copied().map(bits).collect::<Vec<_>>())
                .collect::<Vec<_>>(),
            "in_conv": self.kmeans.in_conv.iter().map(|p| p.0).collect::<Vec<_>>(),
            "base_clusters": write_clusters(&self.kmeans.base_clusters, |p| Value::from(p.0)),
            "group_clusterings": groups,
            "smoother": {
                "last_k": opt_k(self.kmeans.smoother.last_k),
                "last_k_count": self.kmeans.smoother.last_k_count,
                "smoothed_k": opt_k(self.kmeans.smoother.smoothed_k),
            },
        })
    }

    fn read(state: &Value) -> Fallible<Self> {
        let order = state.get("order").ok_or("state.order is missing")?;
        let ids = |key: &str| -> Fallible<Vec<i32>> {
            order
                .get(key)
                .and_then(Value::as_array)
                .ok_or_else(|| format!("state.order.{key} must be an array"))?
                .iter()
                .map(|v| int32(v, key))
                .collect()
        };
        let comps = array(state, "comps")?
            .iter()
            .map(|c| {
                c.as_array()
                    .ok_or("state.comps: a component is not an array")?
                    .iter()
                    .map(|x| unbits(x, "state.comps"))
                    .collect::<Fallible<Vec<f64>>>()
            })
            .collect::<Fallible<_>>()?;
        let in_conv = array(state, "in_conv")?
            .iter()
            .map(|v| int32(v, "in_conv").map(Pid))
            .collect::<Fallible<BTreeSet<Pid>>>()?;
        let base_clusters: Vec<BaseCluster> =
            read_clusters(state.get("base_clusters"), "base_clusters", |v| {
                int32(v, "member").map(Pid)
            })?;
        let mut group_clusterings: BTreeMap<usize, Vec<GroupCluster>> = BTreeMap::new();
        for (k, cs) in state
            .get("group_clusterings")
            .and_then(Value::as_object)
            .ok_or("state.group_clusterings must be an object")?
        {
            let k: usize = k.parse().map_err(|_| format!("group k {k:?}"))?;
            let groups = read_clusters(Some(cs), "group_clusterings", |v| {
                int64(v, "member").map(|m| m as ClusterId)
            })?;
            group_clusterings.insert(k, groups);
        }
        let smoother = state.get("smoother").ok_or("state.smoother is missing")?;
        Ok(Self {
            order: Order {
                rows: ids("rows")?.into_iter().map(Pid).collect(),
                cols: ids("cols")?.into_iter().map(Tid).collect(),
            },
            comps,
            kmeans: KmeansState {
                in_conv,
                base_clusters,
                group_clusterings,
                smoother: SmootherState {
                    last_k: read_opt_k(smoother.get("last_k"), "last_k")?,
                    last_k_count: smoother
                        .get("last_k_count")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or("state.smoother.last_k_count")?,
                    smoothed_k: read_opt_k(smoother.get("smoothed_k"), "smoothed_k")?,
                },
            },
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

    #[test]
    fn the_carried_state_round_trips_to_the_bit() {
        let first = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let state = Carried::read(&first["state"]).unwrap();
        assert_eq!(state.write(), first["state"]);
        let second = run(&input(Some("+1"), votes(), first["state"].clone())).unwrap();
        assert_eq!(second["format"], FORMAT);
    }
}
