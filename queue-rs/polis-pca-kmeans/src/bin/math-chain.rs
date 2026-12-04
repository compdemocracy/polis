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

use std::collections::BTreeSet;
use std::io::{Read, Write};

#[cfg(test)]
use polis_pca_kmeans::axis::axis_factor;
use polis_pca_kmeans::axis::{emit_axis, emit_point};
use polis_pca_kmeans::kmeans::{
    KmeansInput, KmeansOutput, Point, kmeans_update, vote_counts_before_moderation,
};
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

    let matrix = fold(&carried.pca.order, &votes, &moderated_out);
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

    let blob = json!({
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
    let chosen_k = out.chosen_k;
    let next = Carried {
        pca: PcaOutput {
            pca: this_pca,
            order: matrix.into_order(),
        },
        kmeans: out,
    };
    Ok(json!({
        "format": FORMAT,
        "produced": PRODUCED,
        "blob": blob,
        "state": next.write()?,
        "chosen_k": chosen_k,
    }))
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

    #[test]
    fn the_carried_state_round_trips_to_the_bit() {
        let first = run(&input(Some("+1"), votes(), Value::Null)).unwrap();
        let state = Carried::read(&first["state"]).unwrap();
        assert_eq!(state.write().unwrap(), first["state"]);
        let second = run(&input(Some("+1"), votes(), first["state"].clone())).unwrap();
        assert_eq!(second["format"], FORMAT);
    }
}
