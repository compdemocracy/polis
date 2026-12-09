//! A chain's starting state (the seed): the Python engine's stored result,
//! put back on the engine's axis, as the previous outputs of the PCA and
//! k-means steps.
//!
//! Each step starts from its own previous result; a chain's first step has
//! none, so it starts from what the Python engine stored for the
//! conversation (its `math_main` document, the served shape). This module
//! reads the parts of that document the steps carry and nothing else:
//!
//! - `tids`: the column order. The document writes the comments in the
//!   engine's column order (first vote first), and its `pca` arrays are in
//!   the same order.
//! - `pca.center` and `pca.comps`. The centre is written on the served
//!   axis and comes back through [`crate::axis::restore_axis`]; the
//!   components are written as computed and are taken as stored, never
//!   flipped (they are the next PCA's start vectors).
//! - `in-conv`: the in-conversation set, and the row order. The Python
//!   engine writes this list in its matrix's row order (`to_dict` builds
//!   it from `user-vote-counts`, which runs over the rating matrix's rows),
//!   and the k-means takes its participants in that order (`_compute_clusters`:
//!   the projections' order, which is the matrix's, restricted to in-conv), so
//!   it is the order that decides how the k-means starts.
//! - `base-clusters`: the folded form (`id`, `members`, `x`, `y`,
//!   `count`), each centre `[x, y]` back through the same function.
//! - `group-clusters`: the chosen groups, members as base cluster ids
//!   (the served form), each centre back through the same function.
//!
//! This is the Python engine's own reading (`Conversation.from_dict`:
//! `restore_axis` on the centre and on the base clusters), and one step
//! more: it also restores the group centres, which `from_dict` leaves as
//! served when the document has only the served spelling of the groups (its
//! own comment calls that an open question). The group centres here are the
//! next update's start, so they go on the axis they are computed on.
//!
//! **The row order.** The seed's rows are the `in-conv` list, in the
//! order the document wrote it: the Python engine's row order restricted to
//! the participants the k-means sees, so the chain's k-means starts as the
//! engine's does. The participants outside `in-conv` are not in the
//! document in any order. The first fold takes its rows from
//! [`first_fold_rows`]: when the list is the order the votes are read in
//! (restricted to it), the engine's rows are taken to be that read order
//! whole, which is exactly what it rebuilds after a restart (every
//! participant in first appearance in the whole history read in (tid, pid,
//! created) order); otherwise the listed participants come first and the
//! fold appends the others after them, in the order the votes are read. An
//! unlisted participant's place moves only the order of the PCA's sums
//! (within the tolerance) until it joins `in-conv`; if the guess was wrong,
//! the engine's order and the chain's then disagree, which
//! [`carried_order_agrees`] sees at the next admission (the chain is then
//! seeded again).
//!
//! **When the chain is seeded again, and what it cannot see.** The math
//! worker's PCA admission starts a new chain from an update's document when
//! the engine's state is no longer one the chain can reach by folding:
//! - the engine's `in-conv` list lost a participant the previous update's
//!   list named ([`in_conv_lost`]). While the engine runs, its
//!   in-conversation set only grows (it keeps every member that still has a
//!   row, and it keeps every row), so a loss means the engine rebuilt its
//!   state: a restart restores no in-conversation set. (A participant
//!   moderated out also leaves it; participant moderation is obsolete, and
//!   such an update is seeded again like a rebuild.)
//! - its list no longer follows the chain's carried rows
//!   ([`carried_order_agrees`]).
//!
//! The admission names the class of each new seed. "rebuilt": the engine
//! rebuilt its state (its list lost a participant, or it is exactly the
//! order a rebuild from the whole history gives, the read order restricted
//! to it). Its smoother, its groupings of the k not chosen and its
//! in-conversation set then start cold too, so the seed is exact from that
//! update: [`Seed::after_rebuild`] takes the smoother's count as the cold
//! smoother's (0 before the update's own step). "parted": the orders parted
//! with no rebuild (polls folded together, an update the chain passed over,
//! a vote committed late, a wrong guess of the unlisted participants'
//! places). The engine's warm state was not reset, and a switch of k it had
//! pending is not in the document, so it is lost: the seed takes the stored
//! choice, seen once, and the chosen k is not certifiable for
//! [`crate::smoother::GROUP_K_BUFFER`] updates after it.
//!
//! A restart that loses no in-conversation participant and leaves the order
//! the chain carries is not seen at all: the engine's smoother and its
//! groupings of the k not chosen start cold while the chain's stay warm, and
//! nothing in the document shows it. Only a reload marker written by the
//! engine would; that is a change to the engine's writer, not made here.
//!
//! **What the document does not hold, and what the seed takes instead.**
//! The groupings for the k not
//! chosen: absent, so those k start cold. The smoother's counter and its
//! last best k: the seed takes the chosen k as both the last best and the
//! choice, seen once (`last_k` and `smoothed_k` the chosen k,
//! `last_k_count` 1), so the next update keeps the stored choice unless
//! the smoother's own rule moves it; the Python engine's choice at the next
//! update is the same unless it was part of the way through a switch, which
//! the document cannot show. The silhouettes: none.
//!
//! **The chosen k.** The document records no k: it holds the chosen
//! grouping's groups, and the engine drops a group that ends an update with
//! no members (`kmeans.rs`, `cluster_step`, as the Python engine does), so
//! a grouping can hold fewer groups than its k. Group ids are lineage ids
//! that climb as `max(ids) + 1` whenever a vanished or merged group is
//! replaced (`kmeans.rs`, `clean_start_clusters` and
//! `safe_recenter_clusters`), so an id does not bound k; the seed takes k as
//! the count of distinct groups in `group-clusters`. A dropped empty group
//! cannot be seen from the document. A document written at the update in
//! which a group emptied therefore seeds a k smaller than the Python
//! engine's (groups 0 and 2 left from a k of 3 seed k = 2). So the chosen k,
//! and with it the chosen groups, is not certifiable for
//! [`crate::smoother::GROUP_K_BUFFER`] (4) updates after a seed; the same
//! holds after the Python engine restarts (its `from_dict` restores no
//! smoother, no groupings and no in-conversation set), and a comparison
//! treats the updates after either alike. With no in-conversation set
//! carried, a restarted Python rebuilds it from the vote threshold and the
//! greedy floor alone, so for a conversation with fewer than 15
//! participants over the threshold its in-conversation set and base
//! clusters can also differ from a chain that kept going.
//!
//! The document is read as Postgres gives back `math_main.data` (jsonb):
//! numbers come back as decimal text that reads back to the float the
//! Python engine wrote (jsonb may write `1e-05` as `0.00001` and reorders
//! the keys; neither changes a value read here), so every value is exact,
//! except that jsonb keeps no negative zero (a served -0.0 comes back as 0,
//! so a value of exactly zero can come back with the other sign of zero).
//! That changes no later arithmetic (the test
//! `a_document_as_jsonb_returns_it_gives_the_same_next_update`), but it
//! means a comparison of a document's floats compares them by value, never
//! by their bits: only a comparison of bits sees the sign of zero.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Map, Value};

use crate::axis::{restore_axis, restore_point};
use crate::kmeans::{BaseCluster, Cluster, ClusterId, GroupCluster, KmeansOutput, KmeansState};
use crate::smoother::SmootherState;
use crate::state::{
    PcaOutput, StateError, cold_kmeans, read_kmeans, read_pca, write_kmeans, write_pca,
};
use crate::{Order, Pca, Pid, Tid, Vote};

/// A chain's starting state: what the PCA chain's first step and the
/// k-means chain's first step read as their previous output.
#[derive(Clone, Debug, PartialEq)]
pub struct Seed {
    pub pca: PcaOutput,
    pub kmeans: KmeansOutput,
}

impl Seed {
    /// The seed's two stored forms ([`crate::state`]): the PCA output's
    /// bytes and the k-means output's, which a job keeps and binds.
    pub fn to_bytes(&self) -> Result<(Vec<u8>, Vec<u8>), StateError> {
        Ok((write_pca(&self.pca)?, write_kmeans(&self.kmeans)?))
    }

    /// The seed of a chain started again at an update where the engine had
    /// rebuilt its state ("rebuilt", see the module's notes): the smoother's
    /// count as the engine's cold smoother leaves it before the update's own
    /// step (`last_k_count` 0, the engine's `:or {last-k-count 0}`), so
    /// the update's own step gives the engine's count, 1, exactly. A seed
    /// with no chosen k is unchanged.
    pub fn after_rebuild(mut self) -> Self {
        if self.kmeans.state.smoother.last_k.is_some() {
            self.kmeans.state.smoother.last_k_count = 0;
        }
        self
    }

    /// A seed from its two stored forms.
    pub fn from_bytes(pca: &[u8], kmeans: &[u8]) -> Result<Self, StateError> {
        Ok(Self {
            pca: read_pca(pca)?,
            kmeans: read_kmeans(kmeans)?,
        })
    }
}

/// Why a stored document could not be a seed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedError(pub String);

impl fmt::Display for SeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the stored document cannot seed a chain: {}", self.0)
    }
}

impl std::error::Error for SeedError {}

type Seeded<T> = Result<T, SeedError>;

fn refuse<T>(what: impl Into<String>) -> Seeded<T> {
    Err(SeedError(what.into()))
}

fn number(v: &Value, what: &str) -> Seeded<f64> {
    match v.as_f64() {
        Some(x) => Ok(x),
        None => refuse(format!("{what}: {v} is not a number")),
    }
}

fn numbers(v: &Value, what: &str) -> Seeded<Vec<f64>> {
    list(v, what)?.iter().map(|x| number(x, what)).collect()
}

fn int32(v: &Value, what: &str) -> Seeded<i32> {
    match v.as_i64().and_then(|n| i32::try_from(n).ok()) {
        Some(n) => Ok(n),
        None => refuse(format!("{what}: {v} is not a 32-bit integer")),
    }
}

fn int64(v: &Value, what: &str) -> Seeded<i64> {
    match v.as_i64() {
        Some(n) => Ok(n),
        None => refuse(format!("{what}: {v} is not an integer")),
    }
}

fn list<'a>(v: &'a Value, what: &str) -> Seeded<&'a Vec<Value>> {
    match v.as_array() {
        Some(a) => Ok(a),
        None => refuse(format!("{what} is not a list")),
    }
}

/// A field that may be absent or null (nothing computed yet).
fn optional<'a>(doc: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    doc.get(key).filter(|v| !v.is_null())
}

fn required<'a>(doc: &'a Map<String, Value>, key: &str) -> Seeded<&'a Value> {
    match optional(doc, key) {
        Some(v) => Ok(v),
        None => refuse(format!("{key:?} is missing")),
    }
}

fn strictly_ascending(ids: &[ClusterId], what: &str) -> Seeded<()> {
    if ids.windows(2).all(|w| w[0] < w[1]) {
        Ok(())
    } else {
        refuse(format!("{what} ids are not in ascending order: {ids:?}"))
    }
}

/// The seed from the Python engine's stored document (`math_main.data`,
/// the served shape): its PCA, base clusters and group clusters put back on
/// the engine's axis through [`crate::axis::restore_axis`], the components
/// as stored. See the module's notes for what the document does not hold.
///
/// A `pca` that is absent or null, or whose `center` and `comps` are both
/// absent or null (the capture's form of a document with no PCA yet), is
/// nothing computed yet: the PCA starts cold, from the engine's cold start.
///
/// Refused, never guessed: a document that is not an object; `tids` or
/// `in-conv` missing; only one of `pca.center` and `pca.comps` null; a centre or component whose length is not the number
/// of comments; a base cluster whose `count` is not its number of members,
/// or a participant in two; cluster ids out of order; a group member that
/// is not a base cluster id.
pub fn seed_from_document(doc: &Value) -> Seeded<Seed> {
    let Some(doc) = doc.as_object() else {
        return refuse("it is not a JSON object");
    };
    let tids: Vec<Tid> = list(required(doc, "tids")?, "tids")?
        .iter()
        .map(|v| int32(v, "tids").map(Tid))
        .collect::<Seeded<_>>()?;

    // The capture keeps `pca` as its two parts only, so a document with no
    // PCA comes back as {"center": null, "comps": null}: read like no `pca`.
    let blank = |v: Option<&Value>| matches!(v, None | Some(Value::Null));
    let computed =
        optional(doc, "pca").filter(|p| !(blank(p.get("center")) && blank(p.get("comps"))));
    let pca = match computed {
        None => Pca {
            center: Vec::new(),
            comps: Vec::new(),
        },
        Some(p) => {
            let center: Vec<f64> = numbers(p.get("center").unwrap_or(&Value::Null), "pca.center")?
                .into_iter()
                .map(restore_axis)
                .collect();
            let comps: Vec<Vec<f64>> = list(p.get("comps").unwrap_or(&Value::Null), "pca.comps")?
                .iter()
                .map(|c| numbers(c, "pca.comps"))
                .collect::<Seeded<_>>()?;
            if !tids.is_empty() && center.len() != tids.len() {
                return refuse(format!(
                    "pca.center has {} values for {} comments",
                    center.len(),
                    tids.len()
                ));
            }
            Pca { center, comps }
        }
    };

    let in_conv_rows: Vec<Pid> = list(required(doc, "in-conv")?, "in-conv")?
        .iter()
        .map(|v| int32(v, "in-conv").map(Pid))
        .collect::<Seeded<_>>()?;
    let in_conv: BTreeSet<Pid> = in_conv_rows.iter().copied().collect();
    if in_conv.len() != in_conv_rows.len() {
        return refuse("in-conv names a participant twice");
    }

    let base_clusters = base_clusters(optional(doc, "base-clusters"))?;
    let base_ids: BTreeSet<ClusterId> = base_clusters.iter().map(|c| c.id).collect();
    let groups = group_clusters(optional(doc, "group-clusters"), &base_ids)?;

    let mut kmeans = cold_kmeans();
    kmeans.state = KmeansState {
        in_conv,
        base_clusters,
        group_clusterings: BTreeMap::new(),
        smoother: SmootherState::default(),
    };
    if !groups.is_empty() {
        let k = groups.iter().map(|g| g.id).collect::<BTreeSet<_>>().len();
        kmeans.state.group_clusterings.insert(k, groups.clone());
        kmeans.state.smoother = SmootherState {
            last_k: Some(k),
            last_k_count: 1,
            smoothed_k: Some(k),
        };
        kmeans.chosen_k = Some(k);
        kmeans.group_clusters = groups;
    }
    let seed = Seed {
        pca: PcaOutput {
            pca,
            order: Order {
                rows: in_conv_rows,
                cols: tids,
            },
        },
        kmeans,
    };
    // The seed keeps every rule of the stored form, so a job can store it.
    seed.to_bytes().map_err(|e| SeedError(e.to_string()))?;
    Ok(seed)
}

/// The first participant of the engine's previous `in-conv` list that its
/// next list no longer names, if any (see the module's notes: while the
/// engine runs, its in-conversation set only grows).
pub fn in_conv_lost(previous: &[Pid], next: &[Pid]) -> Option<Pid> {
    let next: BTreeSet<Pid> = next.iter().copied().collect();
    previous.iter().copied().find(|p| !next.contains(p))
}

/// Whether a chain's carried row order can still be the Python engine's,
/// given the `in-conv` list of the engine's next document (its row order
/// restricted to in-conv; see the module's notes).
///
/// While the engine runs, an update keeps its rows and appends the new
/// participants after them; so its list, read against the chain's carried
/// rows, must name the participants the chain already holds in the chain's
/// order, and every one of them before any participant the chain does not
/// hold yet. A list that breaks either rule is an order the chain cannot
/// reach by folding: the engine rebuilt its rows (a restart rebuilds them
/// from the whole history, `delphi/polismath/poller/service.py`, load-or-
/// init), or it folded two polls at once, or the chain passed over an
/// update. The error says where the two first part.
pub fn carried_order_agrees(carried: &[Pid], python_in_conv: &[Pid]) -> Result<(), String> {
    let at: BTreeMap<Pid, usize> = carried.iter().enumerate().map(|(i, p)| (*p, i)).collect();
    let mut last: Option<(Pid, usize)> = None;
    let mut first_new: Option<Pid> = None;
    for &p in python_in_conv {
        match at.get(&p) {
            None => {
                first_new.get_or_insert(p);
            }
            Some(&i) => {
                if let Some(n) = first_new {
                    return Err(format!(
                        "participant {} follows {}, whom the chain does not hold yet",
                        p.0, n.0
                    ));
                }
                if let Some((q, j)) = last
                    && j > i
                {
                    return Err(format!(
                        "participant {} comes after {} in python's list and before it in the chain's rows",
                        p.0, q.0
                    ));
                }
                last = Some((p, i));
            }
        }
    }
    Ok(())
}

/// The rows a chain's first fold starts from, given the seed's rows (the
/// document's `in-conv` list) and the update's votes in the order they are
/// read: none (the fold then takes every participant in the read order)
/// when the list is that read order restricted to it, as after the
/// engine rebuilt its rows; else the list itself. See the module's notes.
pub fn first_fold_rows(listed: &[Pid], votes: &[Vote]) -> Vec<Pid> {
    let mut seen = BTreeSet::new();
    let read: Vec<Pid> = votes
        .iter()
        .filter(|v| seen.insert(v.pid))
        .map(|v| v.pid)
        .collect();
    if row_order_agrees(&read, listed) {
        Vec::new()
    } else {
        listed.to_vec()
    }
}

/// Whether a fold's rows, restricted to the participants of the engine's
/// `in-conv` list for the same update, are that list exactly: the k-means
/// then takes its participants in the engine's order.
pub fn row_order_agrees(rows: &[Pid], python_in_conv: &[Pid]) -> bool {
    let listed: BTreeSet<Pid> = python_in_conv.iter().copied().collect();
    rows.iter()
        .filter(|p| listed.contains(p))
        .eq(python_in_conv.iter())
}

/// The folded base clusters (`id`, `members`, `x`, `y`, `count`, one
/// entry per cluster in each), unfolded, each centre back on the engine's
/// axis. Absent, null or an empty object: none.
fn base_clusters(folded: Option<&Value>) -> Seeded<Vec<BaseCluster>> {
    let Some(folded) = folded else {
        return Ok(Vec::new());
    };
    let Some(folded) = folded.as_object() else {
        return refuse("base-clusters is not an object");
    };
    if folded.is_empty() {
        return Ok(Vec::new());
    }
    let column = |key: &str| -> Seeded<&Vec<Value>> {
        list(
            folded.get(key).unwrap_or(&Value::Null),
            &format!("base-clusters.{key}"),
        )
    };
    let (ids, members, xs, ys, counts) = (
        column("id")?,
        column("members")?,
        column("x")?,
        column("y")?,
        column("count")?,
    );
    let n = ids.len();
    if [members.len(), xs.len(), ys.len(), counts.len()]
        .iter()
        .any(|len| *len != n)
    {
        return refuse("base-clusters' columns differ in length");
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let id = int64(&ids[i], "base-clusters.id")?;
        let these: Vec<Pid> = list(&members[i], "base-clusters.members")?
            .iter()
            .map(|v| int32(v, "base-clusters.members").map(Pid))
            .collect::<Seeded<_>>()?;
        let count = int64(&counts[i], "base-clusters.count")?;
        if usize::try_from(count).ok() != Some(these.len()) {
            return refuse(format!(
                "base cluster {id} counts {count} members and lists {}",
                these.len()
            ));
        }
        let served = [
            number(&xs[i], "base-clusters.x")?,
            number(&ys[i], "base-clusters.y")?,
        ];
        out.push(Cluster {
            id,
            members: these,
            center: restore_point(served),
        });
    }
    strictly_ascending(
        &out.iter().map(|c| c.id).collect::<Vec<_>>(),
        "base cluster",
    )?;
    Ok(out)
}

/// The chosen groups (`[{id, members, center}]`, members as base cluster
/// ids), each centre back on the engine's axis. Absent or null: none.
fn group_clusters(
    groups: Option<&Value>,
    base_ids: &BTreeSet<ClusterId>,
) -> Seeded<Vec<GroupCluster>> {
    let Some(groups) = groups else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for g in list(groups, "group-clusters")? {
        let id = int64(g.get("id").unwrap_or(&Value::Null), "group-clusters.id")?;
        let members: Vec<ClusterId> = list(
            g.get("members").unwrap_or(&Value::Null),
            "group-clusters.members",
        )?
        .iter()
        .map(|v| int64(v, "group-clusters.members"))
        .collect::<Seeded<_>>()?;
        if let Some(m) = members.iter().find(|m| !base_ids.contains(m)) {
            return refuse(format!(
                "group {id} names {m}, which is not a base cluster id (the served groups list base clusters)"
            ));
        }
        let center = numbers(
            g.get("center").unwrap_or(&Value::Null),
            "group-clusters.center",
        )?;
        let [x, y] = center[..] else {
            return refuse(format!("group {id}'s centre is not two numbers"));
        };
        out.push(Cluster {
            id,
            members,
            center: restore_point([x, y]),
        });
    }
    strictly_ascending(&out.iter().map(|c| c.id).collect::<Vec<_>>(), "group")?;
    Ok(out)
}

#[cfg(test)]
mod tests;
