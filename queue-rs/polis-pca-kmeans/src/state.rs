//! The stored form of what one update hands the next: the PCA step's output
//! and the k-means step's output, as bytes a job can keep in Postgres and
//! read back exactly.
//!
//! **Versioned.** Every stored form names its schema, [`SCHEMA`]
//! (`polis-math-state/1`), and its step (`"pca"`, `"kmeans"` or
//! `"repness"`, the representativeness output, in `state/repness.rs`), in
//! its bytes. A reader refuses any other schema, the other step, an unknown
//! field and a missing one: a change of layout is a new schema, never a
//! silent reading of old bytes. A stored form is read whole or refused.
//!
//! **Deterministic bytes.** The bytes are compact JSON (no spaces) with the
//! fields in one fixed order, the order the private wire types below
//! declare them; every list is in the order its value holds (rows and
//! columns in matrix order, clusters by id, members in the order k-means
//! gave them, the k values ascending). Nothing is a map with keys whose
//! order a library chooses, so the bytes do not depend on serde_json's
//! features. The same value always gives the same bytes.
//!
//! **Exact floats.** Every float is written as the unsigned 64-bit integer
//! of its IEEE-754 bits (`f64::to_bits`), and read back with
//! `f64::from_bits`. JSON integers below 2^64 are read back exactly, so
//! every float returns to the bit: the sign of zero, subnormals and a NaN
//! (a silhouette can be one) included. That matters: the next update's PCA
//! starts from these components, and one bit of difference in a start
//! vector can change the step at which the power iteration stops
//! (`pca.rs`, [`crate::Pca`]).
//!
//! **Read back exactly.** `read` then `write` gives the bytes that were
//! read, for any bytes `write` made; `write`, `read`, `write` gives
//! equal bytes. Both directions check the same rules (ids sorted, no
//! participant twice, lengths that agree), so nothing written is ever
//! refused on reading.
//!
//! **Kept as bytes, never as jsonb.** A job keeps the bytes `write_*`
//! gives as `bytea` or `text` and digests exactly those bytes. A `jsonb`
//! column would reorder the keys (shorter keys first, so `step` before
//! `schema`), and the bytes read back would no longer be the ones whose
//! digest names the state; a reader outside Rust or Python would also lose
//! the integers above 2^53 that the floats are written as.
//!
//! The geometry is stored on the engine's axis (agree = +1), as computed:
//! this is the engine's own state, not the served document. Putting it on
//! the served axis is [`crate::axis`]'s, at the boundary that serves it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kmeans::{BaseCluster, Cluster, ClusterId, GroupCluster, KmeansOutput, KmeansState};
use crate::pca::N_COMPS;
use crate::smoother::SmootherState;
use crate::{Order, Pca, Pid, Tid};

mod repness;
pub use repness::{STEP_REPNESS, read_repness, write_repness};

/// The schema every stored form names in its bytes.
pub const SCHEMA: &str = "polis-math-state/1";
/// The step name of a stored PCA output.
pub const STEP_PCA: &str = "pca";
/// The step name of a stored k-means output.
pub const STEP_KMEANS: &str = "kmeans";

/// The PCA step's output: the centre and the components ([`Pca`]) and the
/// fold's row and column order they belong to ([`Order`]), which the next
/// fold starts from. The components are the next update's start vectors.
#[derive(Clone, Debug, PartialEq)]
pub struct PcaOutput {
    pub pca: Pca,
    pub order: Order,
}

impl PcaOutput {
    /// Nothing computed yet: no order, no centre, no components (the next
    /// PCA starts cold).
    pub fn cold() -> Self {
        Self {
            pca: Pca {
                center: Vec::new(),
                comps: Vec::new(),
            },
            order: Order::default(),
        }
    }
}

/// Nothing computed yet: the k-means output a chain's first update reads
/// when it starts cold.
pub fn cold_kmeans() -> KmeansOutput {
    KmeansOutput {
        state: KmeansState::default(),
        silhouettes: BTreeMap::new(),
        chosen_k: None,
        group_clusters: Vec::new(),
    }
}

/// Why bytes were not read, or a value not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateError {
    /// The bytes are not a JSON object.
    NotJson(String),
    /// The schema is not [`SCHEMA`] (what was found, if anything).
    Schema(Option<String>),
    /// The stored step is not the one asked for.
    Step {
        expected: &'static str,
        found: Option<String>,
    },
    /// The layout or the values break a rule of the schema.
    Malformed(String),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotJson(e) => write!(f, "the stored state is not a JSON object: {e}"),
            Self::Schema(found) => write!(
                f,
                "the stored state's schema is {found:?}; this reader knows only {SCHEMA:?}"
            ),
            Self::Step { expected, found } => write!(
                f,
                "the stored state is the {found:?} step's; {expected:?} was asked for"
            ),
            Self::Malformed(e) => write!(f, "the stored state breaks the schema: {e}"),
        }
    }
}

impl std::error::Error for StateError {}

fn malformed(what: impl Into<String>) -> StateError {
    StateError::Malformed(what.into())
}

// The wire types: the field order here is the byte order of the stored form.

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PcaWire {
    schema: String,
    step: String,
    rows: Vec<i32>,
    cols: Vec<i32>,
    center: Vec<u64>,
    comps: Vec<Vec<u64>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterWire<N> {
    id: ClusterId,
    members: Vec<N>,
    center: [u64; 2],
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupingWire {
    k: usize,
    clusters: Vec<ClusterWire<ClusterId>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SilhouetteWire {
    k: usize,
    score: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SmootherWire {
    last_k: Option<usize>,
    last_k_count: u32,
    smoothed_k: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KmeansWire {
    schema: String,
    step: String,
    in_conv: Vec<i32>,
    base_clusters: Vec<ClusterWire<i32>>,
    group_clusterings: Vec<GroupingWire>,
    silhouettes: Vec<SilhouetteWire>,
    smoother: SmootherWire,
    chosen_k: Option<usize>,
}

/// The fields every stored PCA output has, in their order.
const PCA_FIELDS: [&str; 6] = ["schema", "step", "rows", "cols", "center", "comps"];
/// The fields every stored k-means output has, in their order.
const KMEANS_FIELDS: [&str; 8] = [
    "schema",
    "step",
    "in_conv",
    "base_clusters",
    "group_clusterings",
    "silhouettes",
    "smoother",
    "chosen_k",
];
/// The smoother's fields (an absent optional k is refused, not read as none).
const SMOOTHER_FIELDS: [&str; 3] = ["last_k", "last_k_count", "smoothed_k"];

/// The schema and step, read before anything else so that bytes of another
/// schema are refused as such, whatever their layout; then every field of
/// the step must be there (serde would read an absent optional value as
/// none, and a stored form never leaves one out).
fn probe(bytes: &[u8], expected: &'static str) -> Result<(), StateError> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|e| StateError::NotJson(e.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| StateError::NotJson("not an object".to_owned()))?;
    let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
    let schema = text("schema");
    if schema.as_deref() != Some(SCHEMA) {
        return Err(StateError::Schema(
            schema.or_else(|| object.get("schema").map(Value::to_string)),
        ));
    }
    let step = text("step");
    if step.as_deref() != Some(expected) {
        return Err(StateError::Step {
            expected,
            found: step,
        });
    }
    let fields: &[&str] = if expected == STEP_PCA {
        &PCA_FIELDS
    } else if expected == STEP_KMEANS {
        &KMEANS_FIELDS
    } else {
        &repness::FIELDS
    };
    if let Some(missing) = fields.iter().find(|f| !object.contains_key(**f)) {
        return Err(malformed(format!("the field {missing:?} is missing")));
    }
    if expected == STEP_KMEANS {
        let smoother = object.get("smoother").and_then(Value::as_object);
        if let Some(missing) = SMOOTHER_FIELDS
            .iter()
            .find(|f| !smoother.is_some_and(|s| s.contains_key(**f)))
        {
            return Err(malformed(format!("the smoother's {missing:?} is missing")));
        }
    }
    Ok(())
}

fn to_bytes<T: Serialize>(wire: &T) -> Result<Vec<u8>, StateError> {
    serde_json::to_vec(wire).map_err(|e| malformed(e.to_string()))
}

fn bits(values: &[f64]) -> Vec<u64> {
    values.iter().map(|x| x.to_bits()).collect()
}

fn unbits(values: &[u64]) -> Vec<f64> {
    values.iter().copied().map(f64::from_bits).collect()
}

fn ascending<T: Ord + fmt::Debug>(
    values: impl IntoIterator<Item = T>,
    what: &str,
) -> Result<(), StateError> {
    let mut last: Option<T> = None;
    for v in values {
        if let Some(previous) = &last
            && *previous >= v
        {
            return Err(malformed(format!(
                "{what} must be strictly ascending ({previous:?} then {v:?})"
            )));
        }
        last = Some(v);
    }
    Ok(())
}

fn unique<T: Ord + Copy + fmt::Debug>(values: &[T], what: &str) -> Result<(), StateError> {
    let mut seen = BTreeSet::new();
    for v in values {
        if !seen.insert(*v) {
            return Err(malformed(format!("{what} names {v:?} twice")));
        }
    }
    Ok(())
}

/// The rules a PCA output keeps, checked on writing and on reading.
fn check_pca(out: &PcaOutput) -> Result<(), StateError> {
    unique(&out.order.rows, "the row order")?;
    unique(&out.order.cols, "the column order")?;
    let (center, comps) = (&out.pca.center, &out.pca.comps);
    if comps.len() > N_COMPS {
        return Err(malformed(format!(
            "{} components; at most {N_COMPS}",
            comps.len()
        )));
    }
    if let Some(c) = comps.iter().find(|c| c.len() != center.len()) {
        return Err(malformed(format!(
            "a component of {} values for a centre of {}",
            c.len(),
            center.len()
        )));
    }
    // The centre has one value per column; an empty matrix's PCA gives one
    // value (the engine's `max(columns, 1)`); nothing computed gives none.
    let cols = out.order.cols.len();
    let fits = center.len() == cols
        || (cols == 0 && center.len() <= 1)
        || (center.is_empty() && comps.is_empty());
    if !fits {
        return Err(malformed(format!(
            "a centre of {} values for {cols} columns",
            center.len()
        )));
    }
    Ok(())
}

/// The rules a k-means output keeps, checked on writing and on reading.
fn check_kmeans(out: &KmeansOutput) -> Result<(), StateError> {
    let state = &out.state;
    ascending(
        state.base_clusters.iter().map(|c| c.id),
        "the base cluster ids",
    )?;
    let members: Vec<Pid> = state
        .base_clusters
        .iter()
        .flat_map(|c| c.members.iter().copied())
        .collect();
    unique(&members, "the base clusters")?;
    for (k, clusters) in &state.group_clusterings {
        ascending(
            clusters.iter().map(|c| c.id),
            &format!("the group ids for k {k}"),
        )?;
        let members: Vec<ClusterId> = clusters
            .iter()
            .flat_map(|c| c.members.iter().copied())
            .collect();
        unique(&members, &format!("the groups for k {k}"))?;
    }
    if let Some(k) = out.chosen_k
        && !state.group_clusterings.contains_key(&k)
    {
        return Err(malformed(format!("the chosen k {k} has no grouping")));
    }
    let chosen = chosen_groups(&state.group_clusterings, out.chosen_k);
    if out.group_clusters != chosen {
        return Err(malformed(
            "the chosen groups are not the grouping for the chosen k",
        ));
    }
    // `kmeans_update` chooses the smoother's k; with nothing chosen (no
    // projections) the smoother is carried and this does not apply.
    if let Some(k) = out.chosen_k
        && state.smoother.smoothed_k != Some(k)
    {
        return Err(malformed(format!(
            "the chosen k {k} is not the smoother's k {:?}",
            state.smoother.smoothed_k
        )));
    }
    // A silhouette is computed only for a k that was grouped.
    if let Some(k) = out
        .silhouettes
        .keys()
        .find(|k| !state.group_clusterings.contains_key(k))
    {
        return Err(malformed(format!(
            "a silhouette for k {k}, which has no grouping"
        )));
    }
    // The base clusters are computed only from the in-conversation set.
    if let Some(p) = members.iter().find(|p| !state.in_conv.contains(p)) {
        return Err(malformed(format!(
            "participant {} is in a base cluster and not in the conversation",
            p.0
        )));
    }
    Ok(())
}

/// The chosen groups as `kmeans_update` gives them: the grouping for the
/// chosen k, or none.
fn chosen_groups(
    group_clusterings: &BTreeMap<usize, Vec<GroupCluster>>,
    chosen_k: Option<usize>,
) -> Vec<GroupCluster> {
    chosen_k
        .and_then(|k| group_clusterings.get(&k).cloned())
        .unwrap_or_default()
}

/// The PCA output's stored bytes.
pub fn write_pca(out: &PcaOutput) -> Result<Vec<u8>, StateError> {
    check_pca(out)?;
    to_bytes(&PcaWire {
        schema: SCHEMA.to_owned(),
        step: STEP_PCA.to_owned(),
        rows: out.order.rows.iter().map(|p| p.0).collect(),
        cols: out.order.cols.iter().map(|t| t.0).collect(),
        center: bits(&out.pca.center),
        comps: out.pca.comps.iter().map(|c| bits(c)).collect(),
    })
}

/// A PCA output from its stored bytes, exactly as written.
pub fn read_pca(bytes: &[u8]) -> Result<PcaOutput, StateError> {
    probe(bytes, STEP_PCA)?;
    let wire: PcaWire = serde_json::from_slice(bytes).map_err(|e| malformed(e.to_string()))?;
    let out = PcaOutput {
        pca: Pca {
            center: unbits(&wire.center),
            comps: wire.comps.iter().map(|c| unbits(c)).collect(),
        },
        order: Order {
            rows: wire.rows.into_iter().map(Pid).collect(),
            cols: wire.cols.into_iter().map(Tid).collect(),
        },
    };
    check_pca(&out)?;
    Ok(out)
}

fn cluster_wire<N: Copy, M>(c: &Cluster<N>, member: impl Fn(N) -> M) -> ClusterWire<M> {
    ClusterWire {
        id: c.id,
        members: c.members.iter().copied().map(member).collect(),
        center: [c.center[0].to_bits(), c.center[1].to_bits()],
    }
}

fn cluster_from<N, M>(w: ClusterWire<M>, member: impl Fn(M) -> N) -> Cluster<N> {
    Cluster {
        id: w.id,
        members: w.members.into_iter().map(member).collect(),
        center: [f64::from_bits(w.center[0]), f64::from_bits(w.center[1])],
    }
}

/// The k-means output's stored bytes: the in-conversation set, the base
/// clusters, the grouping for each k tried, the silhouettes, the smoother's
/// state and the chosen k. The chosen groups are not stored twice: they
/// are the grouping for the chosen k, as `kmeans_update` gives them, and a
/// value where they are not is refused.
pub fn write_kmeans(out: &KmeansOutput) -> Result<Vec<u8>, StateError> {
    check_kmeans(out)?;
    kmeans_bytes(out)
}

/// The bytes of a k-means output, its rules not checked: `write_kmeans`
/// checks them first, and the tests make bytes that break them with it.
fn kmeans_bytes(out: &KmeansOutput) -> Result<Vec<u8>, StateError> {
    let state = &out.state;
    to_bytes(&KmeansWire {
        schema: SCHEMA.to_owned(),
        step: STEP_KMEANS.to_owned(),
        in_conv: state.in_conv.iter().map(|p| p.0).collect(),
        base_clusters: state
            .base_clusters
            .iter()
            .map(|c| cluster_wire(c, |p: Pid| p.0))
            .collect(),
        group_clusterings: state
            .group_clusterings
            .iter()
            .map(|(k, clusters)| GroupingWire {
                k: *k,
                clusters: clusters.iter().map(|c| cluster_wire(c, |m| m)).collect(),
            })
            .collect(),
        silhouettes: out
            .silhouettes
            .iter()
            .map(|(k, s)| SilhouetteWire {
                k: *k,
                score: s.to_bits(),
            })
            .collect(),
        smoother: SmootherWire {
            last_k: state.smoother.last_k,
            last_k_count: state.smoother.last_k_count,
            smoothed_k: state.smoother.smoothed_k,
        },
        chosen_k: out.chosen_k,
    })
}

/// A k-means output from its stored bytes, exactly as written.
pub fn read_kmeans(bytes: &[u8]) -> Result<KmeansOutput, StateError> {
    probe(bytes, STEP_KMEANS)?;
    let wire: KmeansWire = serde_json::from_slice(bytes).map_err(|e| malformed(e.to_string()))?;
    ascending(wire.in_conv.iter(), "the in-conversation set")?;
    ascending(
        wire.group_clusterings.iter().map(|g| g.k),
        "the k of the groupings",
    )?;
    ascending(
        wire.silhouettes.iter().map(|s| s.k),
        "the k of the silhouettes",
    )?;
    let base_clusters: Vec<BaseCluster> = wire
        .base_clusters
        .into_iter()
        .map(|c| cluster_from(c, Pid))
        .collect();
    let group_clusterings: BTreeMap<usize, Vec<GroupCluster>> = wire
        .group_clusterings
        .into_iter()
        .map(|g| {
            (
                g.k,
                g.clusters
                    .into_iter()
                    .map(|c| cluster_from(c, |m| m))
                    .collect(),
            )
        })
        .collect();
    let silhouettes: BTreeMap<usize, f64> = wire
        .silhouettes
        .iter()
        .map(|s| (s.k, f64::from_bits(s.score)))
        .collect();
    let group_clusters = chosen_groups(&group_clusterings, wire.chosen_k);
    let out = KmeansOutput {
        state: KmeansState {
            in_conv: wire.in_conv.into_iter().map(Pid).collect(),
            base_clusters,
            group_clusterings,
            smoother: SmootherState {
                last_k: wire.smoother.last_k,
                last_k_count: wire.smoother.last_k_count,
                smoothed_k: wire.smoother.smoothed_k,
            },
        },
        silhouettes,
        chosen_k: wire.chosen_k,
        group_clusters,
    };
    check_kmeans(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests;
