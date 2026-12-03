//! One update of the three math steps compared with the Python engine's own
//! document of the same update: which values are equal, how far apart the
//! floats are, and whether a named reason explains a difference. A pure
//! function of the stored outputs and the stored capture: no database, no
//! clock, nothing kept. The worker's reads and its log line are in
//! `jobs::math::observe`.
//!
//! **What is compared** ([`Field`]). Discrete values exactly: the comments
//! (as a set) and their column order, the row order restricted to Python's
//! `in-conv` list, the in-conversation set, the base clusters and the chosen
//! groups (each as a set of sets of participants, the groups unfolded through
//! the base clusters; never by cluster id), the chosen k as a document shows
//! it (the larger of the number of groups and the highest group id plus one,
//! read the same way on both sides, because an emptied group is dropped), and
//! the comments chosen for representativeness and for consensus with their
//! order, their direction and their counts. Floats within the tolerance: the
//! PCA's centre and components (matched by comment, never by position), the
//! base cluster and group centres (of the clusters whose participants are the
//! same), and the representativeness and consensus statistics.
//!
//! **The tolerance** is the one the Clojure engine's retirement used:
//! `|rust - python| <= 1e-6 + 0.01 * |python|`, the defaults of
//! `StepComparer` (`delphi/polismath/replay/stepcompare.py`,
//! `abs_tolerance` 1e-6 and `rel_tolerance` 0.01, applied by
//! `numpy.allclose`), with neither of that comparer's two allowances: a
//! component of the opposite sign is a difference here (both engines start
//! from the same stored components, so a flip would be a real one), and no
//! share of outliers is let through. The crate's recorded tests hold
//! projections to a tighter `1e-6 + 1e-4 * max`; that bound is for a chain
//! replayed beside its own recording and is not used here. The line carries
//! the largest difference itself, so a tighter reading needs no new code.
//!
//! **By value, never by bits**: the document went through `jsonb`, which keeps
//! no negative zero. **The axis**: the document's centres are read back to the
//! engine's axis by the library's one function
//! (`polis_pca_kmeans::axis::restore_axis`, through `seed_from_document`, the
//! same reading that seeds a chain); no sign is stated here.
//!
//! **The reasons** ([`Reason`]) and the fields each can change by itself
//! ([`Reason::covers`]). "Window" is the update and the four before it, of
//! the chain's own updates (`smoother::GROUP_K_BUFFER`).
//!
//! | reason | holds when | covers |
//! |---|---|---|
//! | `seeded` | a PCA or k-means chain started in the window from Python's document (no class) | PCA components, base clusters and centres, k, groups and centres |
//! | `reseeded_rebuilt`, `reseeded_parted` | the same, seeded again, by its class | the same |
//! | `row_order` | the PCA result's `row_order` fact is `differs` in the window | row order, base clusters, k, groups |
//! | `skipped_updates` | a chain passed over Python updates in the window, a new PCA chain's `pca_start` older than the update before its own included | the in-conversation set, the column and row orders, PCA components, base clusters and centres, k, groups and centres |
//! | `skipped_since_seed` | a chain passed over an update at any time since its seed | the in-conversation set, the column order |
//! | `restart_small_conversation` | seeded again as rebuilt in the window, and the new k-means chain's first in-conversation set had at most 15 participants | the in-conversation set, base clusters |
//! | `consensus_tie` | the consensus lists differ only among entries of exactly equal rank | consensus |
//!
//! Why each:
//! - A seed re-runs its own update from Python's result of that update, so the
//!   power iteration and both k-means levels take steps Python did not take;
//!   the smoother's count and the groupings of the k not chosen are not in a
//!   document (`polis_pca_kmeans::seed`). It does give the rows, the columns
//!   and the in-conversation set, so it explains no difference in them.
//! - Row order decides how the k-means starts. It moves the PCA's sums only
//!   within the tolerance.
//! - An update passed over: Python stepped and the chain did not. Two of its
//!   effects do not fade: Python's column order is the order of its separate
//!   updates, and its in-conversation set keeps whoever an update admitted
//!   (the vote threshold is lower while there are fewer than seven comments,
//!   and the floor of 15 fills with the top voters of that update). They stay
//!   until the chain is seeded again, hence `skipped_since_seed`.
//! - After a restart Python has no in-conversation set and rebuilds it from
//!   the threshold and the floor of 15. The floor acts only when fewer than 15
//!   are over the threshold, and then the rebuilt set has at most 15.
//! - The consensus rank is `p-success * p-test`; the engine's sort gives
//!   exactly equal ranks in an order that depends on the machine
//!   (`polis_pca_kmeans::repness`, "Failure" and "No floating-point sum").
//!
//! A difference is explained when a reason that holds covers its field, or
//! when a field it is computed from ([`Field::computed_from`]) differs and is
//! explained. So the representativeness is never excused by itself: from the
//! same groups and the same column order it is integer counts, and it must be
//! equal from the first update on. The comments, the PCA's centre (a mean of
//! votes) and the consensus statistics depend on no earlier update and nothing
//! excuses them.
//!
//! **What this cannot tell.**
//! - A Python restart that loses no in-conversation participant and leaves the
//!   row order is invisible (no marker in the document): Python's smoother and
//!   its groupings of the k not chosen start cold while the chain's stay warm.
//!   A lone `differs` in k and groups, with everything before them equal, is
//!   read with that in mind.
//! - A grouping of a k not chosen that started cold at a seed while Python's
//!   was warm can still differ when that k is chosen after the window.
//! - A vote that commits late, with `created` at or below the update's T, can
//!   be in the votes the steps read and not in Python's update. The comments,
//!   the centre or the counts then differ at that update, and nothing stored
//!   says why.
//! - A chain's updates passed over since its seed are the ticks it has no
//!   result for. Nothing deletes results today; once something does, a deleted
//!   result counts as an update passed over.

use crate::math::capture::{Capture, FIELDS};
use polis_pca_kmeans::kmeans::{BaseCluster, GroupCluster, KmeansOutput, Point};
use polis_pca_kmeans::repness::{
    Consensus, ConsensusEntry, Group, GroupId, Repness, ServedEntry, Side, unfold_groups,
};
use polis_pca_kmeans::{PcaOutput, Pid, Seed, Tid, row_order_agrees, seed_from_document};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// `StepComparer`'s `abs_tolerance`.
pub const ABS_TOLERANCE: f64 = 1e-6;
/// `StepComparer`'s `rel_tolerance`, of the Python value.
pub const REL_TOLERANCE: f64 = 0.01;

/// One thing compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Comments,
    ColumnOrder,
    RowOrder,
    InConv,
    PcaCenter,
    PcaComps,
    BaseClusters,
    BaseCenters,
    K,
    Groups,
    GroupCenters,
    Repness,
    RepnessStats,
    Consensus,
    ConsensusStats,
}

impl Field {
    pub const ALL: [Field; 15] = [
        Self::Comments,
        Self::ColumnOrder,
        Self::RowOrder,
        Self::InConv,
        Self::PcaCenter,
        Self::PcaComps,
        Self::BaseClusters,
        Self::BaseCenters,
        Self::K,
        Self::Groups,
        Self::GroupCenters,
        Self::Repness,
        Self::RepnessStats,
        Self::Consensus,
        Self::ConsensusStats,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Comments => "comments",
            Self::ColumnOrder => "column_order",
            Self::RowOrder => "row_order",
            Self::InConv => "in_conv",
            Self::PcaCenter => "pca_center",
            Self::PcaComps => "pca_comps",
            Self::BaseClusters => "base_clusters",
            Self::BaseCenters => "base_centers",
            Self::K => "k",
            Self::Groups => "groups",
            Self::GroupCenters => "group_centers",
            Self::Repness => "repness",
            Self::RepnessStats => "repness_stats",
            Self::Consensus => "consensus",
            Self::ConsensusStats => "consensus_stats",
        }
    }

    /// Compared within the tolerance (the line then carries its largest
    /// difference too); exactly otherwise.
    pub fn is_float(self) -> bool {
        matches!(
            self,
            Self::PcaCenter
                | Self::PcaComps
                | Self::BaseCenters
                | Self::GroupCenters
                | Self::RepnessStats
                | Self::ConsensusStats
        )
    }

    /// The compared fields this one is computed from: a difference in one of
    /// them that is explained explains this one too.
    pub fn computed_from(self) -> &'static [Field] {
        match self {
            Self::BaseClusters => &[Self::InConv, Self::RowOrder, Self::PcaComps],
            Self::BaseCenters | Self::GroupCenters => &[Self::PcaComps],
            Self::K => &[Self::BaseClusters],
            Self::Groups => &[Self::K, Self::BaseClusters],
            Self::Repness => &[Self::Groups, Self::ColumnOrder],
            // The counts of a group whose participants are the same still
            // depend on who else is clustered.
            Self::RepnessStats => &[Self::InConv],
            Self::Comments
            | Self::ColumnOrder
            | Self::RowOrder
            | Self::InConv
            | Self::PcaCenter
            | Self::PcaComps
            | Self::Consensus
            | Self::ConsensusStats => &[],
        }
    }
}

/// A named reason a difference is expected at an update (see the module's
/// table).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    Seeded,
    ReseededRebuilt,
    ReseededParted,
    RowOrder,
    SkippedUpdates,
    SkippedSinceSeed,
    RestartSmallConversation,
    ConsensusTie,
}

impl Reason {
    pub const ALL: [Reason; 8] = [
        Self::Seeded,
        Self::ReseededRebuilt,
        Self::ReseededParted,
        Self::RowOrder,
        Self::SkippedUpdates,
        Self::SkippedSinceSeed,
        Self::RestartSmallConversation,
        Self::ConsensusTie,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Seeded => "seeded",
            Self::ReseededRebuilt => "reseeded_rebuilt",
            Self::ReseededParted => "reseeded_parted",
            Self::RowOrder => "row_order",
            Self::SkippedUpdates => "skipped_updates",
            Self::SkippedSinceSeed => "skipped_since_seed",
            Self::RestartSmallConversation => "restart_small_conversation",
            Self::ConsensusTie => "consensus_tie",
        }
    }

    /// The fields the reason can change by itself.
    pub fn covers(self) -> &'static [Field] {
        match self {
            Self::Seeded | Self::ReseededRebuilt | Self::ReseededParted => &[
                Field::PcaComps,
                Field::BaseClusters,
                Field::BaseCenters,
                Field::K,
                Field::Groups,
                Field::GroupCenters,
            ],
            Self::RowOrder => &[
                Field::RowOrder,
                Field::BaseClusters,
                Field::K,
                Field::Groups,
            ],
            Self::SkippedUpdates => &[
                Field::InConv,
                Field::ColumnOrder,
                Field::RowOrder,
                Field::PcaComps,
                Field::BaseClusters,
                Field::BaseCenters,
                Field::K,
                Field::Groups,
                Field::GroupCenters,
            ],
            Self::SkippedSinceSeed => &[Field::InConv, Field::ColumnOrder],
            Self::RestartSmallConversation => &[Field::InConv, Field::BaseClusters],
            Self::ConsensusTie => &[Field::Consensus],
        }
    }
}

/// The differing fields no reason explains: none, and every difference is
/// expected; any, and the update differs.
pub fn unexplained(differing: &BTreeSet<Field>, reasons: &BTreeSet<Reason>) -> BTreeSet<Field> {
    fn explained(f: Field, differing: &BTreeSet<Field>, reasons: &BTreeSet<Reason>) -> bool {
        reasons.iter().any(|r| r.covers().contains(&f))
            || f.computed_from()
                .iter()
                .any(|i| differing.contains(i) && explained(*i, differing, reasons))
    }
    differing
        .iter()
        .copied()
        .filter(|f| !explained(*f, differing, reasons))
        .collect()
}

/// A stored form that is not what its schema says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// The three steps' outputs of one update.
pub struct RustUpdate {
    pub pca: PcaOutput,
    pub kmeans: KmeansOutput,
    pub repness: Repness,
    /// The chosen groups as participants.
    groups: Vec<Group>,
}

impl RustUpdate {
    pub fn new(pca: PcaOutput, kmeans: KmeansOutput, repness: Repness) -> Result<Self, Unreadable> {
        let groups = unfold_groups(&kmeans.group_clusters, &kmeans.state.base_clusters)
            .map_err(|_| Unreadable)?;
        Ok(Self {
            pca,
            kmeans,
            repness,
            groups,
        })
    }
}

/// The Python engine's document of the update, as its capture holds it, the
/// centres on the engine's axis.
pub struct PythonUpdate {
    /// The document's PCA, orders and clusters, as they would seed a chain.
    seed: Seed,
    groups: Vec<Group>,
    repness: Vec<(GroupId, Vec<ServedEntry>)>,
    consensus: Consensus,
}

fn float(entry: &Value, key: &str) -> Result<f64, Unreadable> {
    entry.get(key).and_then(Value::as_f64).ok_or(Unreadable)
}

fn count(entry: &Value, key: &str) -> Result<u64, Unreadable> {
    entry.get(key).and_then(Value::as_u64).ok_or(Unreadable)
}

fn comment(entry: &Value) -> Result<Tid, Unreadable> {
    entry
        .get("tid")
        .and_then(Value::as_i64)
        .and_then(|n| i32::try_from(n).ok())
        .map(Tid)
        .ok_or(Unreadable)
}

/// One entry of the document's `repness` lists (`_legacy_repness_entry`).
fn repness_entry(entry: &Value) -> Result<ServedEntry, Unreadable> {
    let best = entry.get("best-agree").and_then(Value::as_bool) == Some(true);
    Ok(ServedEntry {
        tid: comment(entry)?,
        n_success: count(entry, "n-success")?,
        n_trials: count(entry, "n-trials")?,
        p_success: float(entry, "p-success")?,
        p_test: float(entry, "p-test")?,
        repness: float(entry, "repness")?,
        repness_test: float(entry, "repness-test")?,
        repful_for: match entry.get("repful-for").and_then(Value::as_str) {
            Some("agree") => Side::Agree,
            Some("disagree") => Side::Disagree,
            _ => return Err(Unreadable),
        },
        n_agree: best.then(|| count(entry, "n-agree")).transpose()?,
    })
}

fn consensus_list(consensus: &Value, side: &str) -> Result<Vec<ConsensusEntry>, Unreadable> {
    match consensus.get(side) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(list)) => list
            .iter()
            .map(|e| {
                Ok(ConsensusEntry {
                    tid: comment(e)?,
                    n_success: count(e, "n-success")?,
                    n_trials: count(e, "n-trials")?,
                    p_success: float(e, "p-success")?,
                    p_test: float(e, "p-test")?,
                })
            })
            .collect(),
        Some(_) => Err(Unreadable),
    }
}

impl PythonUpdate {
    /// From the update's capture. A document with no representativeness yet
    /// (null) has no lists, and one with no consensus has two empty ones.
    pub fn of(capture: &Capture) -> Result<Self, Unreadable> {
        let document: Map<String, Value> = FIELDS
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), capture.field(name)?.clone())))
            .collect();
        let seed = seed_from_document(&Value::Object(document)).map_err(|_| Unreadable)?;
        let groups = unfold_groups(
            &seed.kmeans.group_clusters,
            &seed.kmeans.state.base_clusters,
        )
        .map_err(|_| Unreadable)?;
        let repness = match capture.field("repness") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(by_group)) => by_group
                .iter()
                .map(|(gid, entries)| {
                    let gid: GroupId = gid.parse().map_err(|_| Unreadable)?;
                    let entries = entries.as_array().ok_or(Unreadable)?;
                    Ok((
                        gid,
                        entries
                            .iter()
                            .map(repness_entry)
                            .collect::<Result<_, _>>()?,
                    ))
                })
                .collect::<Result<_, Unreadable>>()?,
            Some(_) => return Err(Unreadable),
        };
        let consensus = match capture.field("consensus") {
            None | Some(Value::Null) => Consensus::default(),
            Some(c @ Value::Object(_)) => Consensus {
                agree: consensus_list(c, "agree")?,
                disagree: consensus_list(c, "disagree")?,
            },
            Some(_) => return Err(Unreadable),
        };
        Ok(Self {
            seed,
            groups,
            repness,
            consensus,
        })
    }
}

/// How one field came out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outcome {
    pub equal: bool,
    /// A float field's largest absolute difference; none when nothing was
    /// comparable, and for a field compared exactly.
    pub max_diff: Option<f64>,
}

/// One update compared.
#[derive(Clone, Debug, PartialEq)]
pub struct Compared {
    /// Every field of [`Field::ALL`].
    pub outcomes: BTreeMap<Field, Outcome>,
    pub k_rust: Option<usize>,
    pub k_python: Option<usize>,
    /// Participants whose group is not the one that matches theirs in the
    /// other engine (see `placed_differently`).
    pub in_another_group: usize,
    /// The same for the base clusters.
    pub in_another_base_cluster: usize,
    /// Participants in one engine's in-conversation set only.
    pub in_one_in_conv_only: usize,
    /// The consensus lists differ, and only among entries of equal rank.
    pub consensus_tie: bool,
}

impl Compared {
    pub fn differing(&self) -> BTreeSet<Field> {
        self.outcomes
            .iter()
            .filter(|(_, o)| !o.equal)
            .map(|(f, _)| *f)
            .collect()
    }
}

/// Floats compared so far.
struct Floats(Outcome);

impl Floats {
    fn new() -> Self {
        Self(Outcome {
            equal: true,
            max_diff: None,
        })
    }

    fn take(&mut self, rust: f64, python: f64) {
        let diff = (rust - python).abs();
        if !diff.is_finite() {
            self.0.equal = false;
            return;
        }
        self.0.max_diff = Some(self.0.max_diff.map_or(diff, |m| m.max(diff)));
        if diff > ABS_TOLERANCE + REL_TOLERANCE * python.abs() {
            self.0.equal = false;
        }
    }

    /// One side has a value the other lacks.
    fn missing(&mut self) {
        self.0.equal = false;
    }

    fn take_points(&mut self, rust: &Clusters, python: &Clusters) {
        for (members, r) in rust {
            if let Some(p) = python.get(members) {
                self.take(r[0], p[0]);
                self.take(r[1], p[1]);
            }
        }
    }
}

/// Clusters as sets of participants, each with its centre; an empty one is
/// not there.
type Clusters = BTreeMap<BTreeSet<Pid>, Point>;

fn base_clusters(clusters: &[BaseCluster]) -> Clusters {
    clusters
        .iter()
        .filter(|c| !c.members.is_empty())
        .map(|c| (c.members.iter().copied().collect(), c.center))
        .collect()
}

fn group_clusters(clusters: &[GroupCluster], unfolded: &[Group]) -> Clusters {
    clusters
        .iter()
        .zip(unfolded)
        .filter(|(_, g)| !g.members.is_empty())
        .map(|(c, g)| (g.members.iter().copied().collect(), c.center))
        .collect()
}

/// How many participants are placed differently by two clusterings: the
/// clusters are paired, each with at most one of the other engine's, the
/// largest overlap first; a participant counts unless both engines put them
/// in the two clusters of one pair. One that only one engine clustered counts.
fn placed_differently(rust: &Clusters, python: &Clusters) -> usize {
    let at: BTreeMap<Pid, usize> = python
        .keys()
        .enumerate()
        .flat_map(|(j, members)| members.iter().map(move |p| (*p, j)))
        .collect();
    let mut overlaps: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut all: BTreeSet<Pid> = at.keys().copied().collect();
    for (i, members) in rust.keys().enumerate() {
        for p in members {
            all.insert(*p);
            if let Some(j) = at.get(p) {
                *overlaps.entry((i, *j)).or_insert(0) += 1;
            }
        }
    }
    let mut pairs: Vec<((usize, usize), usize)> = overlaps.into_iter().collect();
    // Stable: equal overlaps keep the order of the clusters.
    pairs.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    let (mut used_rust, mut used_python) = (BTreeSet::new(), BTreeSet::new());
    let mut together = 0;
    for ((i, j), n) in pairs {
        if !used_rust.contains(&i) && !used_python.contains(&j) {
            used_rust.insert(i);
            used_python.insert(j);
            together += n;
        }
    }
    all.len() - together
}

/// The k a document with these groups shows (`polis_pca_kmeans::seed`, "The
/// chosen k"): the larger of the number of groups and the highest id plus one.
fn document_k(groups: &[GroupCluster]) -> Option<usize> {
    groups
        .iter()
        .filter_map(|g| usize::try_from(g.id).ok())
        .map(|id| id + 1)
        .max()
        .map(|k| k.max(groups.len()))
}

/// The discrete part of a representativeness entry.
fn chosen(e: &ServedEntry) -> (Tid, &'static str, u64, u64, Option<u64>) {
    (
        e.tid,
        e.repful_for.as_str(),
        e.n_success,
        e.n_trials,
        e.n_agree,
    )
}

fn compare_pca(rust: &PcaOutput, python: &PcaOutput) -> (Outcome, Outcome) {
    let (mut center, mut comps) = (Floats::new(), Floats::new());
    let at: BTreeMap<Tid, usize> = python
        .order
        .cols
        .iter()
        .enumerate()
        .map(|(j, t)| (*t, j))
        .collect();
    let pairs: Vec<(usize, usize)> = rust
        .order
        .cols
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, *at.get(t)?)))
        .collect();
    let side = |f: &mut Floats, r: &[f64], p: &[f64]| {
        for (i, j) in &pairs {
            match (r.get(*i), p.get(*j)) {
                (Some(r), Some(p)) => f.take(*r, *p),
                (None, None) => {}
                _ => f.missing(),
            }
        }
    };
    side(&mut center, &rust.pca.center, &python.pca.center);
    if !pairs.is_empty() && rust.pca.comps.len() != python.pca.comps.len() {
        comps.missing();
    }
    for (r, p) in rust.pca.comps.iter().zip(&python.pca.comps) {
        side(&mut comps, r, p);
    }
    (center.0, comps.0)
}

/// The order of the comments both engines have.
fn common_order(cols: &[Tid], other: &BTreeSet<Tid>) -> Vec<Tid> {
    cols.iter().copied().filter(|t| other.contains(t)).collect()
}

fn compare_repness(rust: &RustUpdate, python: &PythonUpdate) -> (bool, Outcome) {
    let members = |groups: &[Group]| -> BTreeMap<GroupId, BTreeSet<Pid>> {
        groups
            .iter()
            .map(|g| (g.id, g.members.iter().copied().collect()))
            .collect()
    };
    let (of_rust, of_python) = (members(&rust.groups), members(&python.groups));
    // The lists by the group's participants, never by its id. A list whose
    // group is not among the groups has no counterpart.
    let by_members: BTreeMap<&BTreeSet<Pid>, &Vec<ServedEntry>> = python
        .repness
        .iter()
        .filter_map(|(gid, list)| Some((of_python.get(gid)?, list)))
        .collect();
    let served = rust.repness.served_repness();
    let mut equal = served.len() == python.repness.len();
    let mut stats = Floats::new();
    for (gid, mine) in &served {
        let Some(theirs) = of_rust.get(gid).and_then(|m| by_members.get(m)) else {
            equal = false;
            continue;
        };
        equal &= mine.iter().map(chosen).eq(theirs.iter().map(chosen));
        for r in mine {
            for p in theirs
                .iter()
                .filter(|p| p.tid == r.tid && p.repful_for == r.repful_for)
            {
                stats.take(r.p_success, p.p_success);
                stats.take(r.p_test, p.p_test);
                stats.take(r.repness, p.repness);
                stats.take(r.repness_test, p.repness_test);
            }
        }
    }
    (equal, stats.0)
}

/// The consensus lists: whether they are equal, whether they differ only
/// among entries of equal rank, and their statistics.
fn compare_consensus(rust: &Consensus, python: &Consensus) -> (bool, bool, Outcome) {
    let (mut equal, mut tie) = (true, true);
    let mut stats = Floats::new();
    let discrete = |e: &ConsensusEntry| (e.tid, e.n_success, e.n_trials);
    let rank = |e: &ConsensusEntry| e.p_success * e.p_test;
    for (mine, theirs) in [
        (&rust.agree, &python.agree),
        (&rust.disagree, &python.disagree),
    ] {
        if !mine.iter().map(discrete).eq(theirs.iter().map(discrete)) {
            equal = false;
            // The same ranks in the same places, held by other comments.
            tie &= mine.iter().map(rank).eq(theirs.iter().map(rank));
        }
        for r in mine {
            for p in theirs.iter().filter(|p| p.tid == r.tid) {
                stats.take(r.p_success, p.p_success);
                stats.take(r.p_test, p.p_test);
            }
        }
    }
    (equal, !equal && tie, stats.0)
}

/// One update of the three steps against Python's document of it.
pub fn compare(rust: &RustUpdate, python: &PythonUpdate) -> Compared {
    let mut outcomes = BTreeMap::new();
    let mut exact = |field, equal| {
        outcomes.insert(
            field,
            Outcome {
                equal,
                max_diff: None,
            },
        );
    };
    let (mine, theirs) = (&rust.pca.order.cols, &python.seed.pca.order.cols);
    let comments: BTreeSet<Tid> = mine.iter().copied().collect();
    let their_comments: BTreeSet<Tid> = theirs.iter().copied().collect();
    exact(Field::Comments, comments == their_comments);
    exact(
        Field::ColumnOrder,
        common_order(mine, &their_comments) == common_order(theirs, &comments),
    );
    exact(
        Field::RowOrder,
        row_order_agrees(&rust.pca.order.rows, &python.seed.pca.order.rows),
    );
    let (km, their_km) = (&rust.kmeans, &python.seed.kmeans);
    let in_one_in_conv_only = km
        .state
        .in_conv
        .symmetric_difference(&their_km.state.in_conv)
        .count();
    exact(Field::InConv, in_one_in_conv_only == 0);

    let base = base_clusters(&km.state.base_clusters);
    let their_base = base_clusters(&their_km.state.base_clusters);
    exact(Field::BaseClusters, base.keys().eq(their_base.keys()));
    let groups = group_clusters(&km.group_clusters, &rust.groups);
    let their_groups = group_clusters(&their_km.group_clusters, &python.groups);
    exact(Field::Groups, groups.keys().eq(their_groups.keys()));
    let (k_rust, k_python) = (
        document_k(&km.group_clusters),
        document_k(&their_km.group_clusters),
    );
    exact(Field::K, k_rust == k_python);
    let (repness, repness_stats) = compare_repness(rust, python);
    exact(Field::Repness, repness);
    let (consensus, consensus_tie, consensus_stats) =
        compare_consensus(&rust.repness.consensus, &python.consensus);
    exact(Field::Consensus, consensus);

    let (center, comps) = compare_pca(&rust.pca, &python.seed.pca);
    let (mut base_centers, mut group_centers) = (Floats::new(), Floats::new());
    base_centers.take_points(&base, &their_base);
    group_centers.take_points(&groups, &their_groups);
    outcomes.extend([
        (Field::PcaCenter, center),
        (Field::PcaComps, comps),
        (Field::BaseCenters, base_centers.0),
        (Field::GroupCenters, group_centers.0),
        (Field::RepnessStats, repness_stats),
        (Field::ConsensusStats, consensus_stats),
    ]);
    Compared {
        outcomes,
        k_rust,
        k_python,
        in_another_group: placed_differently(&groups, &their_groups),
        in_another_base_cluster: placed_differently(&base, &their_base),
        in_one_in_conv_only,
        consensus_tie,
    }
}

#[cfg(test)]
pub(crate) mod tests;
